mod box_guard;
mod dossier;
mod engine;
mod engine_profiles;
mod host_keys;
mod import_jobs;
mod kept_dbs;
mod key_store;
mod lichess_account;
mod live_sync;
mod local_only;
mod mywork;
mod new_to_you;
mod online_sync;
mod play;
mod openings;
mod owner;
mod picker;
mod rentals;
mod routes;
mod tunnel_watch;
mod twic_sync;
mod uci_eval;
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
use std::sync::atomic::{AtomicUsize, Ordering};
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
    info!(instance_id, "Calling Vast.ai API to destroy instance (with bounded retries)");
    match vast::destroy_instance(api_key, instance_id).await {
        Ok(vast::DestroyOutcome::Destroyed(_)) => {
            info!(instance_id, "Vast.ai instance destroy confirmed");
        }
        Ok(vast::DestroyOutcome::AlreadyAbsent) => {
            info!(instance_id, "Vast.ai instance confirmed already absent");
        }
        Err(err) => {
            error!(instance_id, error = %err, "Vast.ai instance destroy failed after retries");
        }
    }
}

/// One request being answered.
struct CountedRequest(Arc<AtomicUsize>);

impl CountedRequest {
    fn new(running: &Arc<AtomicUsize>) -> Self {
        running.fetch_add(1, Ordering::SeqCst);
        Self(running.clone())
    }
}

impl Drop for CountedRequest {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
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
    // A rented machine only runs the engine. Someone's own PC does not.
    let default_sf_threads = if auto_shutdown_minutes > 0 {
        detect_cpu_threads() as u64
    } else {
        u64::from(engine_profiles::default_threads())
    };
    let sf_threads = env_u64("STOCKFISH_THREADS", default_sf_threads);
    let default_hash_mb = if auto_shutdown_minutes > 0 { 2048 } else { 128 };
    let sf_hash_mb = env_u64("STOCKFISH_HASH_MB", default_hash_mb);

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
        ("Threads".to_string(), lc0_threads.to_string()),
        ("MultiPV".to_string(), "3".to_string()),
        ("UCI_ShowWDL".to_string(), "true".to_string()),
        ("ContemptMode".to_string(), default_contempt.contempt_mode.as_uci_value().to_string()),
        ("WDLCalibrationElo".to_string(), default_contempt.wdl_calibration_elo.to_string()),
        ("Contempt".to_string(), default_contempt.contempt.to_string()),
        ("WDLEvalObjectivity".to_string(), format!("{:.2}", default_contempt.wdl_eval_objectivity)),
        ("DrawScore".to_string(), format!("{:.2}", default_contempt.draw_score)),
    ];
    if !lc0_backend.trim().is_empty() {
        lc0_options.insert(0, ("Backend".to_string(), lc0_backend));
    }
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
    if let Some(dir) = &db_dir {
        chess_cloud_db::clean_up(dir);
    }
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
    let data_dir = env::var("TALON_DATA_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            mywork_dir
                .parent()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("data"))
        });
    let mywork_custom = env::var("MYWORK_DIR_CUSTOM").ok().as_deref() == Some("1");
    let custom_unavailable = mywork_custom
        && !mywork_dir.exists()
        && !mywork_dir.parent().map(|p| p.exists()).unwrap_or(false);
    if custom_unavailable {
        warn!(
            path = %mywork_dir.display(),
            "Configured custom MyWork directory is unavailable (drive or parent folder missing); not creating an empty workspace"
        );
    } else if let Err(err) = mywork::ensure_root(&mywork_dir) {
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

    let instance_token = env::var("TALON_INSTANCE_TOKEN")
        .ok()
        .filter(|s| !s.is_empty());

    // If the user has saved custom UCI engine profiles on local desktop, apply active profiles lazily.
    if lazy_engines {
        let sf_snap = stockfish.config_snapshot().await;
        let lc0_snap = lc0.config_snapshot().await;
        let store = engine_profiles::load_or_seed_store(&data_dir, &sf_snap, &lc0_snap);
        if let Some(ref active_id) = store.active_stockfish_id {
            if let Some(p) = store.profiles.iter().find(|p| &p.id == active_id) {
                if std::path::Path::new(p.binary.trim()).is_file() {
                    if let Ok(cfg) = p.to_launch_config() {
                        stockfish.reconfigure(cfg).await;
                    }
                }
            }
        }
        if let Some(ref active_id) = store.active_lc0_id {
            if let Some(p) = store.profiles.iter().find(|p| &p.id == active_id) {
                if std::path::Path::new(p.binary.trim()).is_file() {
                    if let Ok(cfg) = p.to_launch_config() {
                        lc0.reconfigure(cfg).await;
                    }
                }
            }
        }
    }

    vast::protect_saved_api_key(&mywork_dir);

    // Set only by the desktop program. A bridge started by hand has no owner and stays up.
    let owner = env::var("TALON_OWNER_PID").ok().and_then(|pid| pid.parse().ok()).map(|pid| {
        owner::outlast_desktop();
        let owner = owner::Owner::new(watchdog.clone(), owner::TAKEOVER_TIME);
        owner.set(pid);
        owner
    });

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
        db: Arc::new(std::sync::RwLock::new(db)),
        live: Arc::new(live_sync::LiveHub::new(&data_dir)),
        kept: Arc::default(),
        twic: Arc::new(twic_sync::TwicHub::new(&data_dir)),
        new_to_you: Arc::new(new_to_you::NewHub::new(&data_dir)),
        play: Arc::new(play::PlayHub::new(&data_dir)),
        data_dir,
        mywork_dir,
        mywork_index,
        import_jobs: Arc::new(import_jobs::ImportJobManager::new()),
        bind_port: bind_addr.port(),
        instance_token,
        owner,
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

    rentals::restore(&state).await;
    tokio::spawn(rentals::resume(state.clone()));

    let wd_for_signal = watchdog.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        wd_for_signal.trigger_shutdown("Received SIGINT").await;
    });

    // Counted here because the browser also keeps unused connections open. Waiting for those
    // to go away could hold up closing by ten seconds.
    let running = Arc::new(AtomicUsize::new(0));
    let counter = running.clone();
    let app = app.layer(axum::middleware::from_fn(
        move |req: axum::extract::Request, next: axum::middleware::Next| {
            let one = CountedRequest::new(&counter);
            async move {
                let response = next.run(req).await;
                drop(one);
                response
            }
        },
    ));
    let loopback = bind_addr.ip().is_loopback();
    let allowed = env_string("ALLOWED_ORIGIN", "");
    let app = app.layer(axum::middleware::from_fn(
        move |req: axum::extract::Request, next: axum::middleware::Next| {
            let checked = local_only::check(req.headers(), loopback, &allowed);
            async move {
                match checked {
                    Ok(()) => next.run(req).await,
                    Err(status) => axum::response::IntoResponse::into_response(status),
                }
            }
        },
    ));
    let wd_for_serve = watchdog.clone();
    let wd_for_drain = watchdog.clone();
    let serve = axum::serve(listener, app).with_graceful_shutdown(async move {
        let reason = wd_for_serve.wait_for_shutdown().await;
        warn!(%reason, "Graceful shutdown initiated");
    });
    let drained = async {
        wd_for_drain.wait_for_shutdown().await;
        // Rentals first: they cost money, and the desktop only waits so long.
        let rented = rentals::end_all_on_close(&state, None, vast::DestroyRetryConfig::default());
        state.import_jobs.cancel_all();
        tokio::join!(rented, state.live.close(), state.twic.close(), state.new_to_you.close(), state.play.close());
        let limit = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while running.load(Ordering::SeqCst) > 0 && tokio::time::Instant::now() < limit {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // Lets the last answers leave.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    tokio::pin!(drained);
    tokio::select! {
        result = serve => {
            result?;
            drained.await;
        }
        _ = &mut drained => {}
    }

    // Cleanly terminate engine processes (including Compare mode Stockfish B) and any active SSH tunnel.
    stockfish.quit().await;
    lc0.quit().await;
    if let Some(eng_b) = state.stockfish_b.lock().await.take() {
        eng_b.quit().await;
    }
    // A launch that was still under way when closing began.
    rentals::end_late_launches(&state).await;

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
