mod engine;
mod mywork;
mod routes;
mod vast;
mod watchdog;

use anyhow::Result;
use chess_cloud_core::{BridgeEvent, ContemptProfile, ContemptProfileId, EngineId};
use chess_cloud_db::DbReader;
use chrono::Utc;
use engine::{EngineLaunchConfig, UciEngine};
use routes::{router, AppState, CurrentPosition};
use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use watchdog::SessionWatchdog;

fn env_u64(key: &str, default: u64) -> u64 {
    env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn env_string(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_string())
}

fn detect_cgroup_cpu_quota() -> Option<usize> {
    // cgroup v2: "/sys/fs/cgroup/cpu.max" -> "<quota> <period>" or "max <period>"
    if let Ok(content) = std::fs::read_to_string("/sys/fs/cgroup/cpu.max") {
        let mut parts = content.split_whitespace();
        if let (Some(q), Some(p)) = (parts.next(), parts.next()) {
            if q != "max" {
                if let (Ok(quota), Ok(period)) = (q.parse::<f64>(), p.parse::<f64>()) {
                    if quota > 0.0 && period > 0.0 {
                        return Some((quota / period).floor().max(1.0) as usize);
                    }
                }
            }
        }
    }
    // cgroup v1: cpu.cfs_quota_us / cpu.cfs_period_us
    if let (Ok(q), Ok(p)) = (
        std::fs::read_to_string("/sys/fs/cgroup/cpu/cpu.cfs_quota_us"),
        std::fs::read_to_string("/sys/fs/cgroup/cpu/cpu.cfs_period_us"),
    ) {
        if let (Ok(quota), Ok(period)) = (q.trim().parse::<f64>(), p.trim().parse::<f64>()) {
            if quota > 0.0 && period > 0.0 {
                return Some((quota / period).floor().max(1.0) as usize);
            }
        }
    }
    None
}

fn detect_cpu_threads() -> usize {
    let host_total = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let effective = detect_cgroup_cpu_quota()
        .map(|q| q.min(host_total))
        .unwrap_or(host_total);
    // Leave headroom for OS + HTTP bridge so Linux CFS never throttles Stockfish's spin-threads.
    if effective > 32 {
        effective - 4
    } else if effective > 2 {
        effective - 1
    } else {
        effective.max(1)
    }
}

async fn destroy_vast_instance_if_configured(api_key: &str, instance_id: u64) {
    let url = format!("https://console.vast.ai/api/v0/instances/{instance_id}/");
    info!(instance_id, "Calling Vast.ai API to destroy instance");
    let client = reqwest::Client::new();
    match client
        .delete(&url)
        .bearer_auth(api_key)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            info!(instance_id, "Vast.ai instance destroy request accepted");
        }
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            error!(instance_id, %status, %body, "Vast.ai instance destroy failed");
        }
        Err(err) => {
            error!(instance_id, error = %err, "Vast.ai instance destroy HTTP error");
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let bind_addr: SocketAddr = env_string("BRIDGE_BIND", "0.0.0.0:8787").parse()?;
    let auto_shutdown_minutes = env_u64("AUTO_SHUTDOWN_MINUTES", 60);
    let warning_lead_minutes = env_u64("WARNING_LEAD_MINUTES", 5);
    let auth_token = env::var("BRIDGE_TOKEN").ok().filter(|s| !s.is_empty());
    let vast_api_key = env::var("VAST_API_KEY").ok().filter(|s| !s.is_empty());
    let vast_instance_id = env::var("VAST_INSTANCE_ID")
        .or_else(|_| env::var("CONTAINER_ID"))
        .ok()
        .and_then(|v| v.parse::<u64>().ok());

    let sf_bin = env_string("STOCKFISH_BIN", "/usr/local/bin/stockfish");
    let sf_threads = env_u64("STOCKFISH_THREADS", detect_cpu_threads() as u64);
    let sf_hash_mb = env_u64("STOCKFISH_HASH_MB", 2048);

    let lc0_bin = env_string("LC0_BIN", "/usr/local/bin/lc0");
    let lc0_weights = env_string("LC0_WEIGHTS", "/opt/chess-cloud/weights/t1-256x10-contempt.pb.gz");
    let lc0_weights_dir = PathBuf::from(env_string("LC0_WEIGHTS_DIR", "/opt/chess-cloud/weights"));
    let lc0_backend = env_string("LC0_BACKEND", "cuda-auto");
    let lc0_is_cpu = matches!(
        lc0_backend.to_ascii_lowercase().as_str(),
        "blas" | "eigen" | "onednn" | "cpu" | "dnnl" | "random"
    );
    let lc0_threads = env_u64("LC0_THREADS", if lc0_is_cpu { 4.min(sf_threads.max(1)) } else { 2 });

    let (events, _) = broadcast::channel::<BridgeEvent>(512);

    info!(
        %bind_addr,
        sf_threads,
        sf_hash_mb,
        %lc0_backend,
        auto_shutdown_minutes,
        warning_lead_minutes,
        "Starting chess-cloud-bridge"
    );

    // Lazy-spawn engines on local desktop (0 MB RAM until you turn an engine ON);
    // eager-spawn on cloud containers (AUTO_SHUTDOWN_MINUTES > 0) so Vast.ai is pre-warmed.
    let lazy_engines = auto_shutdown_minutes == 0 && env::var("EAGER_ENGINES").is_err();

    let sf_cfg = EngineLaunchConfig {
        id: EngineId::Stockfish,
        binary: sf_bin.clone(),
        args: vec![],
        init_options: vec![
            ("Threads".to_string(), sf_threads.to_string()),
            ("Hash".to_string(), sf_hash_mb.to_string()),
            ("MultiPV".to_string(), "3".to_string()),
            ("UCI_ShowWDL".to_string(), "true".to_string()),
        ],
    };
    let stockfish = Arc::new(if lazy_engines {
        UciEngine::new_lazy(sf_cfg, events.clone())
    } else {
        UciEngine::spawn(sf_cfg, events.clone()).await
    });

    let default_contempt = ContemptProfile::preset(ContemptProfileId::Objective);
    let mut lc0_options = vec![
        ("Backend".to_string(), lc0_backend),
        ("Threads".to_string(), lc0_threads.to_string()),
        ("MultiPV".to_string(), "3".to_string()),
        ("UCI_ShowWDL".to_string(), "true".to_string()),
        ("ContemptMode".to_string(), default_contempt.contempt_mode.as_uci_value().to_string()),
        ("WDLCalibrationElo".to_string(), default_contempt.wdl_calibration_elo.to_string()),
        ("Contempt".to_string(), default_contempt.contempt.to_string()),
        ("WDLEvalObjectivity".to_string(), format!("{:.2}", default_contempt.wdl_eval_objectivity)),
        ("DrawScore".to_string(), format!("{:.2}", default_contempt.draw_score)),
    ];
    if !lc0_weights.is_empty() {
        lc0_options.insert(0, ("WeightsFile".to_string(), lc0_weights));
    }

    let lc0_cfg = EngineLaunchConfig {
        id: EngineId::Lc0,
        binary: lc0_bin,
        args: vec![],
        init_options: lc0_options,
    };
    let lc0 = Arc::new(if lazy_engines {
        UciEngine::new_lazy(lc0_cfg, events.clone())
    } else {
        UciEngine::spawn(lc0_cfg, events.clone()).await
    });

    let watchdog = SessionWatchdog::new(auto_shutdown_minutes, warning_lead_minutes, events.clone());
    watchdog.clone().spawn_monitor();

    let db_dir = env::var("CHESS_CLOUD_DB_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let local_db = PathBuf::from("data/db");
            local_db.join("meta.json").is_file().then_some(local_db)
        });
    let db = match db_dir {
        Some(dir) => match DbReader::open(&dir) {
            Ok(reader) => {
                info!(path = %dir.display(), games = reader.total_games(), "Attached chess-cloud-db index");
                Some(Arc::new(reader))
            }
            Err(err) => {
                warn!(path = %dir.display(), error = %err, "Failed to open chess-cloud-db index");
                None
            }
        },
        None => None,
    };

    let mywork_dir = env::var("MYWORK_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("data/MyWork"));
    if let Err(err) = mywork::ensure_root(&mywork_dir) {
        warn!(path = %mywork_dir.display(), error = %err, "Failed to create MyWork directory");
    } else {
        info!(path = %mywork_dir.display(), "MyWork local PGN workspace ready");
    }

    let mywork_index = Arc::new(mywork::MyWorkIndex::new());
    {
        let idx = Arc::clone(&mywork_index);
        let dir = mywork_dir.clone();
        // Defer background MyWork transposition indexing by 800ms so startup CPU & disk I/O
        // are 100% dedicated to serving the UI and initial database list in <10ms.
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            let _ = tokio::task::spawn_blocking(move || {
                let t0 = std::time::Instant::now();
                match idx.build_from_dir(&dir) {
                    Ok((games, positions)) => {
                        info!(
                            games,
                            positions,
                            elapsed_ms = t0.elapsed().as_millis() as u64,
                            "MyWork transposition index ready"
                        );
                    }
                    Err(err) => {
                        warn!(error = %err, "Failed to build MyWork transposition index");
                    }
                }
            })
            .await;
        });
    }

    let state = AppState {
        started_at: Utc::now(),
        stockfish: stockfish.clone(),
        stockfish_b: Arc::new(Mutex::new(None)),
        sf_bin,
        sf_total_threads: Arc::new(Mutex::new(sf_threads)),
        alloc_sf_threads: Arc::new(Mutex::new(sf_threads)),
        alloc_lc0_threads: Arc::new(Mutex::new(lc0_threads)),
        lc0_is_cpu,
        lc0_weights_dir,
        sf_hash_mb,
        lc0: lc0.clone(),
        db,
        mywork_dir,
        mywork_index,
        current_position: Arc::new(Mutex::new(CurrentPosition::default())),
        lc0_contempt: Arc::new(Mutex::new(default_contempt)),
        watchdog: watchdog.clone(),
        events,
        auth_token,
        vast_instance_id,
        vast_api_key: vast_api_key.clone(),
        vast_tunnel: Arc::new(Mutex::new(vast::TunnelState::default())),
        destroy_vast_on_shutdown: Arc::new(Mutex::new(true)),
    };

    let web_dir = env::var("WEB_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let docker_path = PathBuf::from("/opt/chess-cloud/web");
            if docker_path.is_dir() {
                Some(docker_path)
            } else {
                let local_path = PathBuf::from("web");
                local_path.is_dir().then_some(local_path)
            }
        });

    let app = router(state.clone(), web_dir);
    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    info!(%bind_addr, "chess-cloud-bridge listening");

    let wd_for_signal = watchdog.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        wd_for_signal.trigger_shutdown("Received SIGINT").await;
    });

    let wd_for_serve = watchdog.clone();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let reason = wd_for_serve.wait_for_shutdown().await;
            warn!(%reason, "Graceful shutdown initiated");
        })
        .await?;

    // Cleanly terminate engine processes and any active SSH tunnel.
    stockfish.quit().await;
    lc0.quit().await;
    let managed_to_destroy: Vec<u64> = {
        let mut t = state.vast_tunnel.lock().await;
        t.disconnect().await;
        if t.auto_destroy_on_exit {
            std::mem::take(&mut t.managed_instances)
        } else {
            Vec::new()
        }
    };
    if !managed_to_destroy.is_empty() {
        if let Some(k) = vast::load_api_key(vast_api_key.as_deref(), &state.mywork_dir) {
            for cid in managed_to_destroy {
                warn!(instance_id = cid, "Auto-destroying Vast.ai instance on app exit");
                let _ = vast::destroy_instance(&k, cid).await;
            }
        }
    }

    // If configured with Vast.ai credentials and requested, destroy the Vast.ai instance so billing stops.
    let should_destroy = *state.destroy_vast_on_shutdown.lock().await;
    if should_destroy {
        if let (Some(api_key), Some(instance_id)) = (vast_api_key.as_deref(), vast_instance_id) {
            destroy_vast_instance_if_configured(api_key, instance_id).await;
        }
    }

    info!("chess-cloud-bridge exited cleanly");
    Ok(())
}
