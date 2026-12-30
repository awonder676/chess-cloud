use anyhow::{anyhow, Context, Result};
use chess_cloud_core::{BridgeEvent, ContemptProfile, EngineId, EngineInfo, EngineState};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{broadcast, Mutex};
use tracing::{error, info, warn};

/// Configuration for launching a UCI engine child process.
#[derive(Debug, Clone)]
pub struct EngineLaunchConfig {
    pub id: EngineId,
    pub binary: String,
    pub args: Vec<String>,
    pub init_options: Vec<(String, String)>,
}

struct RunningEngine {
    _child: Child,
    stdin: ChildStdin,
    name: String,
    running: bool,
    multipv: u32,
}

/// Thread-safe handle to a single UCI engine process (Stockfish or Lc0).
pub struct UciEngine {
    id: EngineId,
    cfg: EngineLaunchConfig,
    events: broadcast::Sender<BridgeEvent>,
    inner: Arc<Mutex<Option<RunningEngine>>>,
    last_error: Arc<Mutex<Option<String>>>,
    /// Remembered Lc0 contempt profile so lazy-spawned or unloaded/restarted engines always inherit it.
    pending_contempt: Arc<Mutex<Option<ContemptProfile>>>,
}

impl UciEngine {
    /// Create a lazy engine handle that uses 0 MB RAM until the first `start_analysis` or `set_options` call.
    pub fn new_lazy(
        cfg: EngineLaunchConfig,
        events: broadcast::Sender<BridgeEvent>,
    ) -> Self {
        let id = cfg.id;
        let last_error = if cfg.binary.trim().is_empty() {
            Some("not configured".to_string())
        } else {
            None
        };
        Self {
            id,
            cfg,
            events,
            inner: Arc::new(Mutex::new(None)),
            last_error: Arc::new(Mutex::new(last_error)),
            pending_contempt: Arc::new(Mutex::new(None)),
        }
    }

    pub async fn spawn(
        cfg: EngineLaunchConfig,
        events: broadcast::Sender<BridgeEvent>,
    ) -> Self {
        let eng = Self::new_lazy(cfg, events);
        let _ = eng.ensure_started().await;
        eng
    }

    async fn ensure_started(&self) -> Result<()> {
        {
            if self.inner.lock().await.is_some() {
                return Ok(());
            }
        }
        if self.cfg.binary.trim().is_empty() {
            return Err(anyhow!("{} engine binary not configured", self.id));
        }
        match Self::start_process(&self.cfg, self.events.clone(), self.inner.clone()).await {
            Ok(mut engine) => {
                // Re-apply any remembered Lc0 contempt preset selected before lazy spawn or after unload.
                if let Some(profile) = self.pending_contempt.lock().await.clone() {
                    for cmd in profile.to_uci_commands() {
                        let _ = engine.stdin.write_all(format!("{cmd}\n").as_bytes()).await;
                    }
                    let _ = engine.stdin.write_all(b"isready\n").await;
                    let _ = engine.stdin.flush().await;
                }
                info!(id = %self.id, name = %engine.name, "UCI engine initialized");
                *self.inner.lock().await = Some(engine);
                *self.last_error.lock().await = None;
                Ok(())
            }
            Err(err) => {
                warn!(id = %self.id, binary = %self.cfg.binary, error = %err, "UCI engine unavailable");
                *self.last_error.lock().await = Some(err.to_string());
                Err(err)
            }
        }
    }

    async fn start_process(
        cfg: &EngineLaunchConfig,
        events: broadcast::Sender<BridgeEvent>,
        state_ref: Arc<Mutex<Option<RunningEngine>>>,
    ) -> Result<RunningEngine> {
        let mut cmd = Command::new(&cfg.binary);
        cmd.args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        // Prevent OpenBLAS/OpenMP inside CPU Lc0 from spawning nproc threads per worker
        // and choking Stockfish or other processes sharing the same box.
        if cfg.id == EngineId::Lc0 {
            cmd.env("OPENBLAS_NUM_THREADS", "1")
                .env("OMP_NUM_THREADS", "1");
        }

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn {} ({})", cfg.id, cfg.binary))?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("failed to open stdin for {}", cfg.id))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("failed to open stdout for {}", cfg.id))?;

        let mut reader = BufReader::new(stdout).lines();

        // Handshake: uci -> uciok
        stdin.write_all(b"uci\n").await?;
        stdin.flush().await?;

        let mut engine_name = cfg.id.to_string();
        while let Some(line) = reader.next_line().await? {
            if let Some(rest) = line.strip_prefix("id name ") {
                engine_name = rest.trim().to_string();
            } else if line.trim() == "uciok" {
                break;
            }
        }

        // Apply initial UCI options
        for (name, value) in &cfg.init_options {
            let cmd_line = format!("setoption name {name} value {value}\n");
            stdin.write_all(cmd_line.as_bytes()).await?;
        }
        stdin.write_all(b"isready\n").await?;
        stdin.flush().await?;

        while let Some(line) = reader.next_line().await? {
            if line.trim() == "readyok" {
                break;
            }
        }

        // Background stdout reader task that broadcasts structured UCI events.
        let engine_id = cfg.id;
        tokio::spawn(async move {
            while let Ok(Some(line)) = reader.next_line().await {
                if let Some(info) = EngineInfo::parse_uci_info(&line) {
                    let _ = events.send(BridgeEvent::EngineInfo {
                        engine: engine_id,
                        info,
                    });
                } else if let Some(rest) = line.strip_prefix("bestmove ") {
                    let mut parts = rest.split_whitespace();
                    let bestmove = parts.next().unwrap_or("(none)").to_string();
                    let ponder = match (parts.next(), parts.next()) {
                        (Some("ponder"), Some(p)) => Some(p.to_string()),
                        _ => None,
                    };
                    if let Some(ref mut guard) = *state_ref.lock().await {
                        guard.running = false;
                    }
                    let _ = events.send(BridgeEvent::BestMove {
                        engine: engine_id,
                        bestmove,
                        ponder,
                    });
                }
            }
            warn!(%engine_id, "UCI engine stdout closed");
        });

        Ok(RunningEngine {
            _child: child,
            stdin,
            name: engine_name,
            running: false,
            multipv: 3,
        })
    }

    pub async fn state(&self) -> EngineState {
        let guard = self.inner.lock().await;
        let err = self.last_error.lock().await.clone();
        match guard.as_ref() {
            Some(eng) => EngineState {
                id: self.id,
                name: eng.name.clone(),
                available: true,
                running: eng.running,
                multipv: eng.multipv,
                last_error: err,
            },
            None => {
                let configured = !self.cfg.binary.trim().is_empty();
                EngineState {
                    id: self.id,
                    name: if configured {
                        format!("{} (idle)", self.id)
                    } else {
                        self.id.to_string()
                    },
                    available: configured && err.is_none(),
                    running: false,
                    multipv: 3,
                    last_error: err,
                }
            }
        }
    }

    pub async fn set_options(&self, options: &[(String, String)], multipv: Option<u32>) -> Result<()> {
        self.ensure_started().await?;
        let mut guard = self.inner.lock().await;
        let Some(eng) = guard.as_mut() else {
            return Err(anyhow!("{} engine is not available", self.id));
        };
        // Always send `stop` before changing UCI options (no-op if idle; avoids race with async `bestmove`).
        eng.stdin.write_all(b"stop\n").await?;
        eng.running = false;
        for (name, value) in options {
            let line = format!("setoption name {name} value {value}\n");
            eng.stdin.write_all(line.as_bytes()).await?;
        }
        if let Some(mpv) = multipv {
            let clamped = mpv.clamp(1, 10);
            let line = format!("setoption name MultiPV value {clamped}\n");
            eng.stdin.write_all(line.as_bytes()).await?;
            eng.multipv = clamped;
        }
        eng.stdin.flush().await?;
        Ok(())
    }

    pub async fn is_running(&self) -> bool {
        self.inner
            .lock()
            .await
            .as_ref()
            .map(|e| e.running)
            .unwrap_or(false)
    }

    pub async fn start_analysis(
        &self,
        fen: Option<&str>,
        moves: &[String],
        multipv: u32,
        depth: Option<u32>,
        movetime_ms: Option<u64>,
    ) -> Result<()> {
        if self.ensure_started().await.is_err() {
            return Ok(());
        }
        let mut guard = self.inner.lock().await;
        let Some(eng) = guard.as_mut() else {
            return Ok(());
        };

        // Always send `stop` before a new position/go so Stockfish never ignores `position` if `bestmove` cleared `running`.
        eng.stdin.write_all(b"stop\n").await?;

        if eng.multipv != multipv {
            eng.multipv = multipv;
            eng.stdin
                .write_all(format!("setoption name MultiPV value {multipv}\n").as_bytes())
                .await?;
        }

        let pos_cmd = match fen {
            None | Some("startpos") | Some("") => {
                if moves.is_empty() {
                    "position startpos\n".to_string()
                } else {
                    format!("position startpos moves {}\n", moves.join(" "))
                }
            }
            Some(f) => {
                if moves.is_empty() {
                    format!("position fen {f}\n")
                } else {
                    format!("position fen {f} moves {}\n", moves.join(" "))
                }
            }
        };

        let go_cmd = if let Some(d) = depth {
            format!("go depth {d}\n")
        } else if let Some(ms) = movetime_ms {
            format!("go movetime {ms}\n")
        } else {
            "go infinite\n".to_string()
        };

        eng.stdin.write_all(pos_cmd.as_bytes()).await?;
        eng.stdin.write_all(go_cmd.as_bytes()).await?;
        eng.stdin.flush().await?;
        eng.running = true;
        Ok(())
    }

    pub async fn stop(&self) -> Result<()> {
        let mut guard = self.inner.lock().await;
        if let Some(eng) = guard.as_mut() {
            eng.stdin.write_all(b"stop\n").await?;
            eng.stdin.flush().await?;
            eng.running = false;
        }
        Ok(())
    }

    /// Apply an Lc0 ContemptProfile via UCI `setoption` commands (and persist across lazy spawns/restarts).
    pub async fn apply_contempt(&self, profile: &ContemptProfile) -> Result<()> {
        *self.pending_contempt.lock().await = Some(profile.clone());
        let mut guard = self.inner.lock().await;
        let Some(eng) = guard.as_mut() else {
            return Ok(());
        };

        eng.stdin.write_all(b"stop\n").await?;
        eng.running = false;
        for cmd in profile.to_uci_commands() {
            eng.stdin.write_all(format!("{cmd}\n").as_bytes()).await?;
        }
        // Clear Lc0's search tree so old objective nodes don't linger after switching contempt presets.
        eng.stdin.write_all(b"ucinewgame\n").await?;
        eng.stdin.write_all(b"isready\n").await?;
        eng.stdin.flush().await?;
        Ok(())
    }

    pub async fn quit(&self) {
        let mut guard = self.inner.lock().await;
        if let Some(eng) = guard.as_mut() {
            if let Err(e) = eng.stdin.write_all(b"quit\n").await {
                error!(id = %self.id, error = %e, "failed to send quit");
            }
            let _ = eng.stdin.flush().await;
            eng.running = false;
        }
    }

    /// Terminate the UCI engine child process and drop its handle so RAM immediately returns to 0 MB.
    /// The next `start_analysis` call transparently re-spawns it on demand.
    pub async fn unload(&self) {
        let mut guard = self.inner.lock().await;
        if let Some(mut eng) = guard.take() {
            let _ = eng.stdin.write_all(b"stop\nquit\n").await;
            let _ = eng.stdin.flush().await;
            let _ = eng._child.kill().await;
            info!(id = %self.id, "UCI engine unloaded to free RAM");
        }
    }
}
