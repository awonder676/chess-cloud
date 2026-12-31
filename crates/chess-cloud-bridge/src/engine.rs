use anyhow::{anyhow, Context, Result};
use chess_cloud_core::{BridgeEvent, ContemptProfile, EngineId, EngineInfo, EngineState};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{broadcast, Mutex, Notify};
use tracing::{error, info, warn};

const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_STOP_WAIT_TIMEOUT: Duration = Duration::from_millis(1500);
const DEFAULT_QUIT_TIMEOUT: Duration = Duration::from_millis(500);

/// Configuration for launching a UCI engine child process.
#[derive(Debug, Clone)]
pub struct EngineLaunchConfig {
    pub id: EngineId,
    pub binary: String,
    pub args: Vec<String>,
    pub init_options: Vec<(String, String)>,
}

struct RunningEngine {
    process_seq: u64,
    child: Child,
    stdin: ChildStdin,
    name: String,
    multipv: u32,
}

/// Thread-safe handle to a single UCI engine process (Stockfish or Lc0).
///
/// Lock hierarchy (deadlock-free):
/// - `lifecycle_lock` -> serializes `ensure_started` / `unload` / `quit`
/// - `cmd_lock` -> serializes UCI command sequences (`start_analysis` / `stop` / `set_options`)
/// - `inner` -> short-held leaf lock around `Option<RunningEngine>` (never held across waits)
/// - `last_error` -> independent leaf lock
pub struct UciEngine {
    id: EngineId,
    cfg: Arc<Mutex<EngineLaunchConfig>>,
    events: broadcast::Sender<BridgeEvent>,
    inner: Arc<Mutex<Option<RunningEngine>>>,
    lifecycle_lock: Arc<Mutex<()>>,
    cmd_lock: Arc<Mutex<()>>,
    last_error: Arc<Mutex<Option<String>>>,
    /// Remembered Lc0 contempt profile so lazy-spawned or unloaded/restarted engines always inherit it.
    pending_contempt: Arc<Mutex<Option<ContemptProfile>>>,
    /// Monotonic epoch bumped by `unload()` / `quit()` to cancel in-flight startups.
    unload_epoch: Arc<AtomicU64>,
    /// Monotonic process sequence so a dying stdout task only clears its own process.
    process_seq: Arc<AtomicU64>,
    /// Latest requested search_id for coalescing superseded rapid-navigation searches.
    latest_requested_id: Arc<AtomicU64>,
    /// Auto-increment fallback when caller does not supply a search_id.
    auto_search_seq: Arc<AtomicU64>,
    /// Search ID of the currently active `go` command.
    active_search_id: Arc<AtomicU64>,
    /// True while a `go` command is actively running and awaiting its `bestmove`.
    search_running: Arc<AtomicBool>,
    /// Number of late `bestmove` responses from timed-out `stop`s to swallow silently.
    stale_bestmoves_expected: Arc<AtomicU64>,
    /// Signaled immediately when `bestmove` arrives or stdout closes.
    bestmove_notify: Arc<Notify>,
    /// Signaled immediately when `readyok` arrives (used for bounded UCI resync after missing `bestmove`).
    readyok_notify: Arc<Notify>,
    handshake_timeout: Duration,
    stop_wait_timeout: Duration,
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
            cfg: Arc::new(Mutex::new(cfg)),
            events,
            inner: Arc::new(Mutex::new(None)),
            lifecycle_lock: Arc::new(Mutex::new(())),
            cmd_lock: Arc::new(Mutex::new(())),
            last_error: Arc::new(Mutex::new(last_error)),
            pending_contempt: Arc::new(Mutex::new(None)),
            unload_epoch: Arc::new(AtomicU64::new(0)),
            process_seq: Arc::new(AtomicU64::new(0)),
            latest_requested_id: Arc::new(AtomicU64::new(0)),
            auto_search_seq: Arc::new(AtomicU64::new(1)),
            active_search_id: Arc::new(AtomicU64::new(0)),
            search_running: Arc::new(AtomicBool::new(false)),
            stale_bestmoves_expected: Arc::new(AtomicU64::new(0)),
            bestmove_notify: Arc::new(Notify::new()),
            readyok_notify: Arc::new(Notify::new()),
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            stop_wait_timeout: DEFAULT_STOP_WAIT_TIMEOUT,
        }
    }

    #[allow(dead_code)]
    pub fn with_timeouts(mut self, handshake: Duration, stop_wait: Duration) -> Self {
        self.handshake_timeout = handshake;
        self.stop_wait_timeout = stop_wait;
        self
    }

    pub async fn spawn(
        cfg: EngineLaunchConfig,
        events: broadcast::Sender<BridgeEvent>,
    ) -> Self {
        let eng = Self::new_lazy(cfg, events);
        let _ = eng.ensure_started().await;
        eng
    }

    /// Single-flight startup: concurrent callers share one initialization and never spawn duplicate processes.
    async fn ensure_started(&self) -> Result<()> {
        if self.inner.lock().await.is_some() {
            return Ok(());
        }
        let cfg_snapshot = self.cfg.lock().await.clone();
        if cfg_snapshot.binary.trim().is_empty() {
            return Err(anyhow!("{} engine binary not configured", self.id));
        }

        let _lifecycle = self.lifecycle_lock.lock().await;
        // Double-check after acquiring single-flight lifecycle lock.
        if self.inner.lock().await.is_some() {
            return Ok(());
        }
        let cfg_snapshot = self.cfg.lock().await.clone();
        if cfg_snapshot.binary.trim().is_empty() {
            return Err(anyhow!("{} engine binary not configured", self.id));
        }

        let start_epoch = self.unload_epoch.load(Ordering::SeqCst);
        let proc_seq = self.process_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let pending_contempt = self.pending_contempt.lock().await.clone();

        match Self::start_process(
            &cfg_snapshot,
            proc_seq,
            pending_contempt.as_ref(),
            self.handshake_timeout,
            self.events.clone(),
            self.inner.clone(),
            self.last_error.clone(),
            self.active_search_id.clone(),
            self.search_running.clone(),
            self.stale_bestmoves_expected.clone(),
            self.bestmove_notify.clone(),
            self.readyok_notify.clone(),
        )
        .await
        {
            Ok(mut engine) => {
                // If unload() or quit() happened while we were starting up, terminate immediately.
                if self.unload_epoch.load(Ordering::SeqCst) != start_epoch {
                    let _ = engine.stdin.write_all(b"quit\n").await;
                    let _ = engine.stdin.flush().await;
                    let _ = engine.child.kill().await;
                    let _ = engine.child.wait().await;
                    return Err(anyhow!("{} startup cancelled by unload", self.id));
                }
                info!(id = %self.id, name = %engine.name, "UCI engine initialized");
                self.search_running.store(false, Ordering::SeqCst);
                self.stale_bestmoves_expected.store(0, Ordering::SeqCst);
                *self.inner.lock().await = Some(engine);
                *self.last_error.lock().await = None;
                Ok(())
            }
            Err(err) => {
                warn!(id = %self.id, binary = %cfg_snapshot.binary, error = %err, "UCI engine unavailable");
                *self.last_error.lock().await = Some(err.to_string());
                Err(err)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_process(
        cfg: &EngineLaunchConfig,
        proc_seq: u64,
        pending_contempt: Option<&ContemptProfile>,
        handshake_timeout: Duration,
        events: broadcast::Sender<BridgeEvent>,
        state_ref: Arc<Mutex<Option<RunningEngine>>>,
        last_error_ref: Arc<Mutex<Option<String>>>,
        active_search_id: Arc<AtomicU64>,
        search_running: Arc<AtomicBool>,
        stale_bestmoves_expected: Arc<AtomicU64>,
        bestmove_notify: Arc<Notify>,
        readyok_notify: Arc<Notify>,
    ) -> Result<RunningEngine> {
        let mut cmd = Command::new(&cfg.binary);
        cmd.args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        // Below normal priority: other programs go first when the processor is busy.
        #[cfg(windows)]
        cmd.creation_flags(0x0000_4000);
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

        // Handshake 1: uci -> uciok (with strict timeout & EOF detection)
        let uci_res = tokio::time::timeout(handshake_timeout, async {
            stdin.write_all(b"uci\n").await?;
            stdin.flush().await?;
            let mut engine_name = cfg.id.to_string();
            let mut saw_uciok = false;
            while let Some(line) = reader.next_line().await? {
                if let Some(rest) = line.strip_prefix("id name ") {
                    engine_name = rest.trim().to_string();
                } else if line.trim() == "uciok" {
                    saw_uciok = true;
                    break;
                }
            }
            if !saw_uciok {
                return Err(anyhow!(
                    "{} exited unexpectedly before sending uciok",
                    cfg.id
                ));
            }
            Ok::<String, anyhow::Error>(engine_name)
        })
        .await;

        let engine_name = match uci_res {
            Ok(Ok(name)) => name,
            Ok(Err(err)) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(err);
            }
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(anyhow!(
                    "{} timed out waiting for uciok ({}ms)",
                    cfg.id,
                    handshake_timeout.as_millis()
                ));
            }
        };

        // Handshake 2: initial UCI options + remembered contempt + isready -> readyok
        let ready_res = tokio::time::timeout(handshake_timeout, async {
            for (name, value) in &cfg.init_options {
                let cmd_line = format!("setoption name {name} value {value}\n");
                stdin.write_all(cmd_line.as_bytes()).await?;
            }
            if let Some(profile) = pending_contempt {
                for cmd_line in profile.to_uci_commands() {
                    stdin.write_all(format!("{cmd_line}\n").as_bytes()).await?;
                }
            }
            stdin.write_all(b"isready\n").await?;
            stdin.flush().await?;

            let mut saw_readyok = false;
            while let Some(line) = reader.next_line().await? {
                if line.trim() == "readyok" {
                    saw_readyok = true;
                    break;
                }
            }
            if !saw_readyok {
                return Err(anyhow!(
                    "{} exited unexpectedly before sending readyok",
                    cfg.id
                ));
            }
            Ok::<(), anyhow::Error>(())
        })
        .await;

        match ready_res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(err);
            }
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(anyhow!(
                    "{} timed out waiting for readyok ({}ms)",
                    cfg.id,
                    handshake_timeout.as_millis()
                ));
            }
        }

        // Background stdout reader task that broadcasts generation-stamped UCI events.
        let engine_id = cfg.id;
        tokio::spawn(async move {
            while let Ok(Some(line)) = reader.next_line().await {
                if let Some(info) = EngineInfo::parse_uci_info(&line) {
                    // Only emit info lines for an actively running search (never during stop drain).
                    if search_running.load(Ordering::SeqCst)
                        && stale_bestmoves_expected.load(Ordering::SeqCst) == 0
                    {
                        let sid = active_search_id.load(Ordering::SeqCst);
                        let _ = events.send(BridgeEvent::EngineInfo {
                            engine: engine_id,
                            info,
                            search_id: (sid > 0).then_some(sid),
                        });
                    }
                } else if let Some(rest) = line.strip_prefix("bestmove ") {
                    // Consume any late bestmove from a previously timed-out stop without touching the new search.
                    let mut consumed_stale = false;
                    loop {
                        let cur_stale = stale_bestmoves_expected.load(Ordering::SeqCst);
                        if cur_stale == 0 {
                            break;
                        }
                        if stale_bestmoves_expected
                            .compare_exchange(
                                cur_stale,
                                cur_stale - 1,
                                Ordering::SeqCst,
                                Ordering::SeqCst,
                            )
                            .is_ok()
                        {
                            consumed_stale = true;
                            break;
                        }
                    }
                    if consumed_stale {
                        bestmove_notify.notify_waiters();
                        continue;
                    }

                    let mut parts = rest.split_whitespace();
                    let bestmove = parts.next().unwrap_or("(none)").to_string();
                    let ponder = match (parts.next(), parts.next()) {
                        (Some("ponder"), Some(p)) => Some(p.to_string()),
                        _ => None,
                    };
                    let was_running = search_running.swap(false, Ordering::SeqCst);
                    let sid = active_search_id.load(Ordering::SeqCst);
                    bestmove_notify.notify_waiters();
                    if was_running {
                        let _ = events.send(BridgeEvent::BestMove {
                            engine: engine_id,
                            bestmove,
                            ponder,
                            search_id: (sid > 0).then_some(sid),
                        });
                    }
                } else if line.trim() == "readyok" {
                    readyok_notify.notify_waiters();
                }
            }

            // Stdout reached EOF: if this exact process is still the active handle, it crashed unexpectedly.
            search_running.store(false, Ordering::SeqCst);
            bestmove_notify.notify_waiters();
            readyok_notify.notify_waiters();
            let crashed = {
                let mut guard = state_ref.lock().await;
                if guard.as_ref().map(|e| e.process_seq) == Some(proc_seq) {
                    guard.take();
                    true
                } else {
                    false
                }
            };
            if crashed {
                let msg = format!("{engine_id} process exited unexpectedly");
                warn!(%engine_id, "UCI engine stdout closed unexpectedly; handle cleared for restart");
                *last_error_ref.lock().await = Some(msg.clone());
                let _ = events.send(BridgeEvent::Error {
                    engine: Some(engine_id),
                    message: msg,
                });
            }
        });

        Ok(RunningEngine {
            process_seq: proc_seq,
            child,
            stdin,
            name: engine_name,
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
                running: self.search_running.load(Ordering::SeqCst),
                multipv: eng.multipv,
                last_error: err,
            },
            None => {
                let configured = !self.cfg.lock().await.binary.trim().is_empty();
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

    /// Send `stop` and wait (without holding `inner`) for the engine's `bestmove` acknowledgment.
    /// Wakes immediately (<1ms) when the engine emits `bestmove`, with a bounded fallback timeout.
    async fn stop_and_wait_locked(&self) -> Result<()> {
        if !self.search_running.load(Ordering::SeqCst) {
            return Ok(());
        }
        let notified = self.bestmove_notify.notified();
        {
            let mut guard = self.inner.lock().await;
            if let Some(eng) = guard.as_mut() {
                if let Err(err) = eng.stdin.write_all(b"stop\n").await {
                    let _ = err;
                    self.search_running.store(false, Ordering::SeqCst);
                    return Err(anyhow!("failed writing stop to {}", self.id));
                }
                let _ = eng.stdin.flush().await;
            } else {
                self.search_running.store(false, Ordering::SeqCst);
                return Ok(());
            }
        }
        // Wait for `bestmove` from the stdout reader task (lock-free, no arbitrary sleep).
        if self.search_running.load(Ordering::SeqCst) {
            let wait_res = tokio::time::timeout(self.stop_wait_timeout, notified).await;
            if wait_res.is_err() && self.search_running.swap(false, Ordering::SeqCst) {
                // Engine did not emit `bestmove` before timeout.
                // Probe with a UCI `isready` -> `readyok` synchronization barrier so that an engine
                // which permanently omits `bestmove` does NOT leave `stale_bestmoves_expected > 0`
                // suppressing all future analysis forever.
                self.stale_bestmoves_expected.fetch_add(1, Ordering::SeqCst);
                warn!(id = %self.id, "Timed out waiting for bestmove after stop; probing isready/readyok to resync");

                let ready_notified = self.readyok_notify.notified();
                let sent_isready = {
                    let mut guard = self.inner.lock().await;
                    if let Some(eng) = guard.as_mut() {
                        eng.stdin.write_all(b"isready\n").await.is_ok()
                            && eng.stdin.flush().await.is_ok()
                    } else {
                        false
                    }
                };
                if sent_isready {
                    let resync_res = tokio::time::timeout(self.stop_wait_timeout, ready_notified).await;
                    if resync_res.is_ok() {
                        // Engine responded `readyok`, proving it is synchronized and idle:
                        // clear stale counter so subsequent `EngineInfo` lines are never suppressed.
                        self.stale_bestmoves_expected.store(0, Ordering::SeqCst);
                        info!(id = %self.id, "Engine resynchronized via readyok after missing bestmove");
                    } else {
                        // Engine ignored both `stop` and `isready` — process is wedged; terminate it
                        // so the next analysis call cleanly spawns a fresh process.
                        warn!(id = %self.id, "Engine failed isready resync after missing bestmove; recycling wedged process");
                        self.stale_bestmoves_expected.store(0, Ordering::SeqCst);
                        if let Some(mut eng) = self.inner.lock().await.take() {
                            let _ = eng.child.kill().await;
                            let _ = eng.child.wait().await;
                        }
                        *self.last_error.lock().await =
                            Some(format!("{} became unresponsive and was restarted", self.id));
                    }
                }
            }
        }
        Ok(())
    }

    pub async fn set_options(&self, options: &[(String, String)], multipv: Option<u32>) -> Result<()> {
        self.ensure_started().await?;
        let _cmd = self.cmd_lock.lock().await;
        let _ = self.stop_and_wait_locked().await;

        let mut guard = self.inner.lock().await;
        let Some(eng) = guard.as_mut() else {
            return Err(anyhow!("{} engine is not available", self.id));
        };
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
        self.search_running.load(Ordering::SeqCst)
    }

    pub async fn start_analysis(
        &self,
        fen: Option<&str>,
        moves: &[String],
        multipv: u32,
        depth: Option<u32>,
        movetime_ms: Option<u64>,
        search_id: Option<u64>,
    ) -> Result<u64> {
        let sid = search_id.unwrap_or_else(|| self.auto_search_seq.fetch_add(1, Ordering::SeqCst));
        self.latest_requested_id.store(sid, Ordering::SeqCst);

        if self.ensure_started().await.is_err() {
            return Ok(sid);
        }
        // Coalesce superseded search if a newer one arrived while starting up.
        if self.latest_requested_id.load(Ordering::SeqCst) != sid {
            return Ok(sid);
        }

        let _cmd = self.cmd_lock.lock().await;
        if self.latest_requested_id.load(Ordering::SeqCst) != sid {
            return Ok(sid);
        }

        // Wait cleanly for any active search to emit `bestmove` before sending `position` + `go`.
        let _ = self.stop_and_wait_locked().await;
        if self.latest_requested_id.load(Ordering::SeqCst) != sid {
            return Ok(sid);
        }

        // If `stop_and_wait_locked` recycled a wedged engine process, transparently restart it.
        if self.inner.lock().await.is_none() {
            if self.ensure_started().await.is_err() {
                return Ok(sid);
            }
            if self.latest_requested_id.load(Ordering::SeqCst) != sid {
                return Ok(sid);
            }
        }

        let mut guard = self.inner.lock().await;
        let Some(eng) = guard.as_mut() else {
            return Ok(sid);
        };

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

        self.active_search_id.store(sid, Ordering::SeqCst);
        self.search_running.store(true, Ordering::SeqCst);
        if let Err(err) = async {
            eng.stdin.write_all(pos_cmd.as_bytes()).await?;
            eng.stdin.write_all(go_cmd.as_bytes()).await?;
            eng.stdin.flush().await
        }
        .await
        {
            self.search_running.store(false, Ordering::SeqCst);
            return Err(err.into());
        }
        Ok(sid)
    }

    pub async fn stop(&self) -> Result<()> {
        // Bump latest_requested_id so any queued start_analysis waiting on cmd_lock is cancelled.
        self.latest_requested_id.fetch_add(1, Ordering::SeqCst);
        let _cmd = self.cmd_lock.lock().await;
        self.stop_and_wait_locked().await
    }

    /// Apply an Lc0 ContemptProfile via UCI `setoption` commands (and persist across lazy spawns/restarts).
    pub async fn apply_contempt(&self, profile: &ContemptProfile) -> Result<()> {
        *self.pending_contempt.lock().await = Some(profile.clone());
        let _cmd = self.cmd_lock.lock().await;
        let _ = self.stop_and_wait_locked().await;

        let mut guard = self.inner.lock().await;
        let Some(eng) = guard.as_mut() else {
            return Ok(());
        };

        for cmd in profile.to_uci_commands() {
            eng.stdin.write_all(format!("{cmd}\n").as_bytes()).await?;
        }
        // Clear Lc0's search tree so old objective nodes don't linger after switching contempt presets.
        eng.stdin.write_all(b"ucinewgame\n").await?;
        eng.stdin.write_all(b"isready\n").await?;
        eng.stdin.flush().await?;
        Ok(())
    }

    async fn terminate_engine(&self, log_unload: bool) {
        self.unload_epoch.fetch_add(1, Ordering::SeqCst);
        self.latest_requested_id.fetch_add(1, Ordering::SeqCst);
        let _lifecycle = self.lifecycle_lock.lock().await;
        self.search_running.store(false, Ordering::SeqCst);
        self.stale_bestmoves_expected.store(0, Ordering::SeqCst);
        self.bestmove_notify.notify_waiters();

        let taken = self.inner.lock().await.take();
        if let Some(mut eng) = taken {
            if let Err(e) = eng.stdin.write_all(b"stop\nquit\n").await {
                error!(id = %self.id, error = %e, "failed to send quit");
            }
            let _ = eng.stdin.flush().await;
            drop(eng.stdin);
            if tokio::time::timeout(DEFAULT_QUIT_TIMEOUT, eng.child.wait())
                .await
                .is_err()
            {
                let _ = eng.child.kill().await;
                let _ = eng.child.wait().await;
            }
            if log_unload {
                info!(id = %self.id, "UCI engine unloaded to free RAM");
            }
        }
    }

    pub async fn quit(&self) {
        self.terminate_engine(false).await;
    }

    /// Terminate the UCI engine child process and drop its handle so RAM immediately returns to 0 MB.
    /// The next `start_analysis` call transparently re-spawns it on demand.
    pub async fn unload(&self) {
        self.terminate_engine(true).await;
    }

    /// Snapshot of the current launch configuration.
    pub async fn config_snapshot(&self) -> EngineLaunchConfig {
        self.cfg.lock().await.clone()
    }

    /// Hot-reconfigure this engine slot with a new binary and initial UCI options.
    /// Cleanly terminates any running process so the next `start_analysis` (or `ensure_started`)
    /// spawns the newly configured engine without restarting Talon.
    pub async fn reconfigure(&self, new_cfg: EngineLaunchConfig) {
        self.terminate_engine(true).await;
        let is_empty = new_cfg.binary.trim().is_empty();
        *self.cfg.lock().await = new_cfg;
        *self.last_error.lock().await = if is_empty {
            Some("not configured".to_string())
        } else {
            None
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn write_mock_uci_script(tag: &str, body: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "talon_mock_uci_{tag}_{}_{n}.ps1",
            std::process::id()
        ));
        std::fs::write(&p, body).unwrap();
        p
    }

    fn mock_cfg(script: &PathBuf) -> EngineLaunchConfig {
        EngineLaunchConfig {
            id: EngineId::Stockfish,
            binary: if cfg!(windows) { "powershell.exe" } else { "pwsh" }.to_string(),
            args: vec![
                "-NoProfile".to_string(),
                "-ExecutionPolicy".to_string(),
                "Bypass".to_string(),
                "-File".to_string(),
                script.to_string_lossy().into_owned(),
            ],
            init_options: vec![("Threads".to_string(), "1".to_string())],
        }
    }

    #[tokio::test]
    async fn single_flight_startup_spawns_only_one_process() {
        let log_file = std::env::temp_dir().join(format!(
            "talon_spawn_log_{}.txt",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&log_file);
        let log_escaped = log_file.to_string_lossy().replace('\'', "''");
        let script = write_mock_uci_script(
            "single_flight",
            &format!(
                r#"
Add-Content -Path '{log_escaped}' -Value "spawn"
Start-Sleep -Milliseconds 150
while ($null -ne ($line = [Console]::In.ReadLine())) {{
  $t = $line.Trim()
  if ($t -eq 'uci') {{ [Console]::Out.WriteLine('id name MockSF'); [Console]::Out.WriteLine('uciok'); [Console]::Out.Flush() }}
  elseif ($t -eq 'isready') {{ [Console]::Out.WriteLine('readyok'); [Console]::Out.Flush() }}
  elseif ($t -like 'go*') {{ [Console]::Out.WriteLine('info depth 10 multipv 1 score cp 25 pv e2e4'); [Console]::Out.Flush() }}
  elseif ($t -eq 'stop') {{ [Console]::Out.WriteLine('bestmove e2e4'); [Console]::Out.Flush() }}
  elseif ($t -eq 'quit') {{ break }}
}}
"#
            ),
        );

        let (tx, _) = broadcast::channel(64);
        let eng = Arc::new(UciEngine::new_lazy(mock_cfg(&script), tx));

        let mut futs = Vec::new();
        for i in 1..=6u64 {
            let e = eng.clone();
            futs.push(tokio::spawn(async move {
                e.start_analysis(Some("startpos"), &[], 1, None, None, Some(i))
                    .await
            }));
        }
        for f in futs {
            f.await.unwrap().unwrap();
        }

        let lines = std::fs::read_to_string(&log_file).unwrap_or_default();
        assert_eq!(lines.lines().count(), 1, "expected exactly 1 spawned process, got: {lines:?}");

        eng.unload().await;
        let _ = std::fs::remove_file(&script);
        let _ = std::fs::remove_file(&log_file);
    }

    #[tokio::test]
    async fn search_generation_and_stop_sync_prevent_stale_bestmove_corruption() {
        let script = write_mock_uci_script(
            "gen_sync",
            r#"
$cur = "e2e4"
while ($null -ne ($line = [Console]::In.ReadLine())) {
  $t = $line.Trim()
  if ($t -eq 'uci') { [Console]::Out.WriteLine('id name MockSF'); [Console]::Out.WriteLine('uciok'); [Console]::Out.Flush() }
  elseif ($t -eq 'isready') { [Console]::Out.WriteLine('readyok'); [Console]::Out.Flush() }
  elseif ($t -like 'position*d2d4*') { $cur = "d7d5" }
  elseif ($t -like 'position*') { $cur = "e2e4" }
  elseif ($t -like 'go*') {
    [Console]::Out.WriteLine("info depth 12 multipv 1 score cp 42 pv $cur")
    [Console]::Out.Flush()
  }
  elseif ($t -eq 'stop') {
    Start-Sleep -Milliseconds 30
    [Console]::Out.WriteLine("bestmove $cur")
    [Console]::Out.Flush()
  }
  elseif ($t -eq 'quit') { break }
}
"#,
        );

        let (tx, mut rx) = broadcast::channel(64);
        let eng = UciEngine::new_lazy(mock_cfg(&script), tx);

        eng.start_analysis(Some("startpos"), &[], 1, None, None, Some(101))
            .await
            .unwrap();

        // Wait for search 101 info
        let mut saw_101 = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(BridgeEvent::EngineInfo { search_id: Some(101), info, .. })) =
                tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
            {
                assert_eq!(info.pv.first().map(String::as_str), Some("e2e4"));
                saw_101 = true;
                break;
            }
        }
        assert!(saw_101, "did not receive search_id 101 EngineInfo");

        // Rapidly switch to search 102: stop_and_wait_locked drains 101's bestmove before 102 starts
        eng.start_analysis(
            Some("startpos"),
            &["d2d4".to_string()],
            1,
            None,
            None,
            Some(102),
        )
        .await
        .unwrap();

        // Search 102 must remain running (old bestmove from 101 must NOT mark 102 stopped!)
        assert!(eng.is_running().await, "search 102 was wrongly marked stopped by 101's bestmove");

        let mut saw_102 = false;
        let deadline2 = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline2 {
            if let Ok(Ok(BridgeEvent::EngineInfo { search_id: Some(102), info, .. })) =
                tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
            {
                assert_eq!(info.pv.first().map(String::as_str), Some("d7d5"));
                saw_102 = true;
                break;
            }
        }
        assert!(saw_102, "did not receive search_id 102 EngineInfo");
        assert!(eng.is_running().await);

        eng.unload().await;
        let _ = std::fs::remove_file(&script);
    }

    #[tokio::test]
    async fn startup_hang_times_out_cleanly() {
        let script = write_mock_uci_script(
            "hang",
            r#"
Start-Sleep -Seconds 10
"#,
        );
        let (tx, _) = broadcast::channel(16);
        let eng = UciEngine::new_lazy(mock_cfg(&script), tx)
            .with_timeouts(Duration::from_millis(400), Duration::from_millis(200));

        let err = eng.ensure_started().await.unwrap_err();
        assert!(
            err.to_string().contains("timed out waiting for uciok"),
            "unexpected error: {err}"
        );
        assert!(!eng.is_running().await);

        let _ = std::fs::remove_file(&script);
    }

    #[tokio::test]
    async fn crashed_engine_recovers_cleanly_on_next_analysis() {
        let marker = std::env::temp_dir().join(format!(
            "talon_crash_once_{}.txt",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&marker);
        let marker_escaped = marker.to_string_lossy().replace('\'', "''");
        let script = write_mock_uci_script(
            "crash_recover",
            &format!(
                r#"
$firstRun = -not (Test-Path '{marker_escaped}')
if ($firstRun) {{ Set-Content -Path '{marker_escaped}' -Value '1' }}
while ($null -ne ($line = [Console]::In.ReadLine())) {{
  $t = $line.Trim()
  if ($t -eq 'uci') {{ [Console]::Out.WriteLine('id name CrashableSF'); [Console]::Out.WriteLine('uciok'); [Console]::Out.Flush() }}
  elseif ($t -eq 'isready') {{ [Console]::Out.WriteLine('readyok'); [Console]::Out.Flush() }}
  elseif ($t -like 'go*') {{
    if ($firstRun) {{ exit 1 }}
    [Console]::Out.WriteLine('info depth 8 multipv 1 score cp 15 pv g1f3')
    [Console]::Out.Flush()
  }}
  elseif ($t -eq 'stop') {{ [Console]::Out.WriteLine('bestmove g1f3'); [Console]::Out.Flush() }}
  elseif ($t -eq 'quit') {{ break }}
}}
"#
            ),
        );

        let (tx, mut rx) = broadcast::channel(64);
        let eng = UciEngine::new_lazy(mock_cfg(&script), tx);

        // First search triggers crash
        eng.start_analysis(Some("startpos"), &[], 1, None, None, Some(201))
            .await
            .unwrap();

        let mut saw_error = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(BridgeEvent::Error { .. })) =
                tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
            {
                saw_error = true;
                break;
            }
        }
        assert!(saw_error, "expected BridgeEvent::Error after engine crash");

        // Second search cleanly restarts the engine without restarting Talon
        eng.start_analysis(Some("startpos"), &[], 1, None, None, Some(202))
            .await
            .unwrap();

        let mut saw_202 = false;
        let deadline2 = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline2 {
            if let Ok(Ok(BridgeEvent::EngineInfo { search_id: Some(202), .. })) =
                tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
            {
                saw_202 = true;
                break;
            }
        }
        assert!(saw_202, "expected restarted engine to emit search_id 202 EngineInfo");

        eng.unload().await;
        let _ = std::fs::remove_file(&script);
        let _ = std::fs::remove_file(&marker);
    }

    #[tokio::test]
    async fn unload_during_slow_startup_leaves_no_engine_running() {
        let script = write_mock_uci_script(
            "slow_start",
            r#"
while ($null -ne ($line = [Console]::In.ReadLine())) {
  $t = $line.Trim()
  if ($t -eq 'uci') {
    Start-Sleep -Milliseconds 450
    [Console]::Out.WriteLine('id name SlowSF')
    [Console]::Out.WriteLine('uciok')
    [Console]::Out.Flush()
  }
  elseif ($t -eq 'isready') { [Console]::Out.WriteLine('readyok'); [Console]::Out.Flush() }
  elseif ($t -eq 'quit') { break }
}
"#,
        );

        let (tx, _) = broadcast::channel(16);
        let eng = Arc::new(UciEngine::new_lazy(mock_cfg(&script), tx));
        let eng2 = eng.clone();

        let start_handle = tokio::spawn(async move { eng2.ensure_started().await });
        tokio::time::sleep(Duration::from_millis(120)).await;
        eng.unload().await;

        let res = start_handle.await.unwrap();
        assert!(res.is_err(), "expected startup to be cancelled by unload");
        assert!(!eng.is_running().await);
        assert!(eng.inner.lock().await.is_none());

        let _ = std::fs::remove_file(&script);
    }

    /// Waits for the first info line of a search. The limit only stops a broken test from hanging.
    async fn next_info(rx: &mut broadcast::Receiver<BridgeEvent>, id: u64) -> EngineInfo {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match rx.recv().await {
                    Ok(BridgeEvent::EngineInfo { search_id: Some(sid), info, .. }) if sid == id => return info,
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(err) => panic!("engine events ended: {err}"),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no EngineInfo for search_id {id}"))
    }

    #[tokio::test]
    async fn missing_bestmove_recovers_via_isready_without_suppressing_future_analysis() {
        // Mock UCI engine that intentionally omits `bestmove` when receiving `stop`,
        // but still honors `isready` -> `readyok` and subsequent `go` commands.
        let script = write_mock_uci_script(
            "omit_bestmove",
            r#"
$cur = "e2e4"
while ($null -ne ($line = [Console]::In.ReadLine())) {
  $t = $line.Trim()
  if ($t -eq 'uci') { [Console]::Out.WriteLine('id name NoBestMoveSF'); [Console]::Out.WriteLine('uciok'); [Console]::Out.Flush() }
  elseif ($t -eq 'isready') { [Console]::Out.WriteLine('readyok'); [Console]::Out.Flush() }
  elseif ($t -like 'position*d2d4*') { $cur = "d7d5" }
  elseif ($t -like 'position*') { $cur = "e2e4" }
  elseif ($t -like 'go*') {
    [Console]::Out.WriteLine("info depth 10 multipv 1 score cp 33 pv $cur")
    [Console]::Out.Flush()
  }
  elseif ($t -eq 'stop') {
    # Permanently omit bestmove!
  }
  elseif ($t -eq 'quit') { break }
}
"#,
        );

        let (tx, mut rx) = broadcast::channel(64);
        let eng = UciEngine::new_lazy(mock_cfg(&script), tx)
            .with_timeouts(Duration::from_secs(60), Duration::from_secs(3));

        // Search 301 starts and emits info
        eng.start_analysis(Some("startpos"), &[], 1, None, None, Some(301))
            .await
            .unwrap();

        // A failed start is not an error from `start_analysis`, so report it here.
        let first_process = eng.inner.lock().await.as_ref().map(|e| e.process_seq);
        assert!(first_process.is_some(), "mock engine did not start: {:?}", eng.last_error.lock().await);
        next_info(&mut rx, 301).await;

        // Search 302 sends `stop`, times out waiting for `bestmove`, resyncs via `isready`/`readyok`,
        // clears `stale_bestmoves_expected`, and MUST still stream search 302 EngineInfo!
        eng.start_analysis(
            Some("startpos"),
            &["d2d4".to_string()],
            1,
            None,
            None,
            Some(302),
        )
        .await
        .unwrap();

        // Fails if search 302 stays suppressed after the missing bestmove.
        let info = next_info(&mut rx, 302).await;
        assert_eq!(info.pv.first().map(String::as_str), Some("d7d5"));
        let process = eng.inner.lock().await.as_ref().map(|e| e.process_seq);
        assert_eq!(process, first_process, "engine was restarted instead of resynchronized");

        eng.unload().await;
        let _ = std::fs::remove_file(&script);
    }
}
