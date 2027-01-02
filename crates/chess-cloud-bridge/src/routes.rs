use crate::dossier;
use crate::engine::{EngineLaunchConfig, UciEngine};
use crate::engine_profiles::{self, EngineProfile};
use crate::host_keys::{self, HostKey, Known};
use crate::import_jobs;
use crate::kept_dbs::{self, KeptDb, KeptDbs};
use crate::twic_sync::{self, TwicHub};
use crate::lichess_account::{self, AccountStatus, LichessAccount};
use crate::live_sync::{Estimate, EventChoice, LiveHub, LiveStatus, Wanted};
use crate::mywork;
use crate::new_to_you::{self, NewHub};
use crate::play::{self, PlayHub};
use crate::online_sync::{clean_username, split_simple_pgns, utc_start_seconds, SavedGames};
use crate::owner::Owner;
use crate::rentals;
use crate::vast;
use crate::watchdog::SessionWatchdog;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{Path as AxumPath, Query, State, WebSocketUpgrade};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chess_cloud_core::{
    AnalyzeRequest, BridgeEvent, BridgeStatus, ContemptProfile, ContemptProfileId, EngineId,
    ExtendSessionRequest, SessionTimerRequest, ShutdownRequest, UpdateContemptRequest,
};
use chess_cloud_db::live::{LiveQuery, LiveSearchResponse, LIVE_ID_BASE};
use chess_cloud_db::{CategoryFilter, CategoryFlags, DbReader};
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex};
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::ServeDir;
use tracing::{info, warn};

#[derive(Clone)]
pub struct AppState {
    pub started_at: DateTime<Utc>,
    pub stockfish: Arc<UciEngine>,
    pub stockfish_b: Arc<Mutex<Option<Arc<UciEngine>>>>,
    pub sf_bin: String,
    pub sf_total_threads: Arc<Mutex<u64>>,
    pub alloc_sf_threads: Arc<Mutex<u64>>,
    pub alloc_lc0_threads: Arc<Mutex<u64>>,
    pub lc0_is_cpu: bool,
    pub lc0_weights_dir: PathBuf,
    pub sf_hash_mb: u64,
    pub lc0: Arc<UciEngine>,
    pub db: Arc<std::sync::RwLock<Option<Arc<DbReader>>>>,
    pub live: Arc<LiveHub>,
    pub kept: Arc<KeptDbs>,
    pub twic: Arc<TwicHub>,
    pub new_to_you: Arc<NewHub>,
    pub play: Arc<PlayHub>,
    pub data_dir: PathBuf,
    pub mywork_dir: PathBuf,
    pub mywork_index: Arc<mywork::MyWorkIndex>,
    pub import_jobs: Arc<import_jobs::ImportJobManager>,
    pub bind_port: u16,
    pub instance_token: Option<String>,
    pub owner: Option<Arc<Owner>>,
    pub current_position: Arc<Mutex<CurrentPosition>>,
    pub lc0_contempt: Arc<Mutex<ContemptProfile>>,
    pub watchdog: SessionWatchdog,
    pub events: broadcast::Sender<BridgeEvent>,
    pub auth_token: Option<String>,
    pub vast_instance_id: Option<u64>,
    pub vast_api_key: Option<String>,
    pub vast_tunnel: Arc<Mutex<vast::TunnelState>>,
    pub destroy_vast_on_shutdown: Arc<Mutex<bool>>,
}

#[derive(Debug, Default, Clone)]
pub struct CurrentPosition {
    pub fen: Option<String>,
    pub moves: Vec<String>,
    pub multipv: u32,
    pub stockfish_multipv: u32,
    pub lc0_multipv: u32,
    pub depth: Option<u32>,
    pub movetime_ms: Option<u64>,
    pub search_id: Option<u64>,
}

impl AppState {
    pub fn current_db(&self) -> Option<Arc<DbReader>> {
        self.db.read().ok().and_then(|g| g.clone())
    }

    pub fn kept_dbs(&self) -> Vec<KeptDb> {
        let current = self.current_db();
        let current = current.as_ref().map(|db| db.dir.as_path());
        kept_dbs::list(&self.data_dir, current, &self.data_dir.join(STARTER_DB))
    }

    /// The reference, unless it is the sample.
    fn own_reference(&self) -> Option<Arc<DbReader>> {
        self.current_db().filter(|db| !is_starter(self, db))
    }

    /// The database a request is about: a replaced one by its key, or else the reference.
    fn db_of(&self, key: u32) -> anyhow::Result<Arc<DbReader>> {
        match key {
            0 => self.current_db().ok_or_else(|| anyhow::anyhow!("database index not attached")),
            key => self.kept.get(key, || self.kept_dbs()),
        }
    }

    pub async fn status(&self) -> BridgeStatus {
        let pos = self.current_position.lock().await.clone();
        BridgeStatus {
            version: env!("CARGO_PKG_VERSION").to_string(),
            started_at: self.started_at,
            current_fen: pos.fen,
            current_moves: pos.moves,
            stockfish: self.stockfish.state().await,
            lc0: self.lc0.state().await,
            lc0_contempt: self.lc0_contempt.lock().await.clone(),
            session_timer: self.watchdog.status().await,
            vast_instance_id: self.vast_instance_id,
        }
    }

    pub fn check_auth(&self, headers: &HeaderMap, query_token: Option<&str>) -> Result<(), StatusCode> {
        let Some(expected) = self.auth_token.as_deref() else {
            return Ok(());
        };
        if expected.is_empty() {
            return Ok(());
        }
        if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
            if let Some(bearer) = auth.strip_prefix("Bearer ") {
                if bearer == expected {
                    return Ok(());
                }
            }
        }
        if let Some(tok) = query_token {
            if tok == expected {
                return Ok(());
            }
        }
        Err(StatusCode::UNAUTHORIZED)
    }

    /// Automatic multi-engine / multi-process CPU budgeter.
    /// Ensures `Stockfish A + Stockfish B + Lc0 <= sf_total_threads` so concurrent
    /// engines on the same box never oversubscribe CPU cores or starve each other.
    /// Only sends UCI `setoption name Threads` when an engine's allocation actually changes.
    pub async fn rebalance_threads(
        &self,
        sf_active: bool,
        lc0_active: bool,
        compare_active: bool,
    ) -> (u64, u64, u64) {
        let total = (*self.sf_total_threads.lock().await).max(1);
        let lc0_avail = self.lc0.state().await.available;
        let lc0_on = lc0_active && lc0_avail;

        let lc0_t: u64 = if !lc0_on {
            0
        } else if self.lc0_is_cpu {
            if sf_active || compare_active {
                // Co-running CPU Lc0 (T1-256x10 / Maia) with Stockfish:
                // reserve ~25% of cores (clamped to 2..=8) so both run smoothly without thrashing.
                (total / 4).clamp(2, 8).min(total.saturating_sub(1).max(1))
            } else {
                // Lc0 solo on CPU: cap at 16 threads to avoid BLAS contention on giant EPYC boxes.
                (total / 2).clamp(2, 16).min(total)
            }
        } else {
            // GPU Lc0 only needs 2 CPU search worker threads.
            2.min(total)
        };

        let sf_budget = total.saturating_sub(lc0_t).max(1);
        let (sf_a, sf_b) = if compare_active {
            let a = (sf_budget / 2).max(1);
            let b = sf_budget.saturating_sub(a).max(1);
            (a, b)
        } else if sf_active {
            (sf_budget, 0)
        } else {
            (0, 0)
        };

        if sf_a > 0 {
            let mut cur = self.alloc_sf_threads.lock().await;
            if *cur != sf_a {
                let _ = self
                    .stockfish
                    .set_options(&[("Threads".to_string(), sf_a.to_string())], None)
                    .await;
                *cur = sf_a;
                info!(total, sf_a, sf_b, lc0_t, "Rebalanced Stockfish thread budget");
            }
        }
        if lc0_t > 0 {
            let mut cur = self.alloc_lc0_threads.lock().await;
            if *cur != lc0_t {
                let _ = self
                    .lc0
                    .set_options(&[("Threads".to_string(), lc0_t.to_string())], None)
                    .await;
                *cur = lc0_t;
                info!(total, sf_a, sf_b, lc0_t, "Rebalanced Lc0 thread budget");
            }
        }
        (sf_a, sf_b, lc0_t)
    }
}

pub fn router(state: AppState, web_dir: Option<PathBuf>) -> Router {
    let mut allowed: Vec<HeaderValue> = vec![
        HeaderValue::from_static("http://127.0.0.1:8787"),
        HeaderValue::from_static("http://localhost:8787"),
        HeaderValue::from_static("http://127.0.0.1:8788"),
        HeaderValue::from_static("http://localhost:8788"),
    ];
    if state.bind_port != 8787 && state.bind_port != 8788 && state.bind_port != 0 {
        if let Ok(hv) = HeaderValue::from_str(&format!("http://127.0.0.1:{}", state.bind_port)) {
            allowed.push(hv);
        }
        if let Ok(hv) = HeaderValue::from_str(&format!("http://localhost:{}", state.bind_port)) {
            allowed.push(hv);
        }
    }
    if let Ok(extra) = std::env::var("ALLOWED_ORIGIN") {
        for part in extra.split(',') {
            if let Ok(hv) = HeaderValue::from_str(part.trim()) {
                allowed.push(hv);
            }
        }
    }
    let cors = CorsLayer::new()
        .allow_origin(allowed)
        .allow_methods(Any)
        .allow_headers(Any);

    let mut app = Router::new()
        .route("/health", get(health))
        .route("/api/talon/identity", get(get_talon_identity))
        .route("/api/talon/owner", post(post_talon_owner))
        .route("/status", get(get_status))
        .route("/profiles", get(get_profiles))
        .route("/analyze", post(post_analyze))
        .route("/stop", post(post_stop))
        .route("/compare/start", post(post_compare_start))
        .route("/compare/analyze", post(post_compare_analyze))
        .route("/compare/stop", post(post_compare_stop))
        .route("/engine/options", post(post_engine_options))
        .route("/engine/unload", post(post_engine_unload))
        .route("/lc0/contempt", post(post_lc0_contempt))
        .route("/lc0/weights", get(get_lc0_weights))
        .route("/session/extend", post(post_session_extend))
        .route("/session/timer", post(post_session_timer))
        .route("/shutdown", post(post_shutdown))
        .route("/api/db/status", get(get_db_status))
        .route("/api/db/starter", delete(delete_db_starter))
        .route("/api/db/lookup", get(get_db_lookup))
        .route("/api/db/browse", get(get_db_browse))
        .route("/api/db/players", get(get_db_players))
        .route("/api/db/prepare", get(get_db_prepare))
        .route("/api/db/snippets", post(post_db_snippets))
        .route("/api/db/game/{id}", get(get_db_game))
        .route("/api/db/live", get(get_live_status).post(post_live_update).delete(delete_live_update))
        .route("/api/db/live/events", get(get_live_events))
        .route("/api/db/live/estimate", get(get_live_estimate))
        .route("/api/db/others", get(get_other_dbs))
        .route("/api/db/twic", get(get_twic).post(post_twic).delete(delete_twic))
        .route("/api/db/twic/games", get(get_twic_games))
        .route("/api/db/live/search", get(get_live_search))
        .route(
            "/api/db/live/account",
            get(get_lichess_account).post(post_lichess_sign_in).delete(delete_lichess_account),
        )
        .route("/lichess-sign-in", get(get_lichess_sign_in))
        .route("/lichess-signed-in", get(get_lichess_signed_in))
        .route("/api/mywork/tree", get(get_mywork_tree))
        .route("/api/mywork/folder", post(post_mywork_folder))
        .route("/api/mywork/file", get(get_mywork_file).post(post_mywork_file))
        .route("/api/mywork/append", post(post_mywork_append))
        .route("/api/mywork/replace-game", post(post_mywork_replace_game))
        .route("/api/mywork/delete-games", post(post_mywork_delete_games))
        .route("/api/mywork/games", get(get_mywork_games))
        .route("/api/mywork/game", get(get_mywork_game))
        .route("/api/mywork/players", get(get_mywork_players))
        .route("/api/mywork/prepare", get(get_mywork_prepare))
        .route("/api/mywork/snippets", post(post_mywork_snippets))
        .route("/api/mywork/item", delete(delete_mywork_item))
        .route("/api/mywork/search", get(get_mywork_search))
        .route("/api/mywork/rename", post(post_mywork_rename))
        .route("/api/mywork/trash", get(get_mywork_trash).post(post_mywork_trash).delete(delete_mywork_trash))
        .route("/api/mywork/trash/restore", post(post_mywork_trash_restore))
        .route("/api/mywork/import-online", post(post_mywork_import_online))
        .route("/api/import/suggestions", get(get_import_suggestions))
        .route("/api/import/pick", post(post_import_pick))
        .route("/api/import/scan", post(post_import_scan))
        .route("/api/import/start", post(post_import_start))
        .route("/api/import/job/{id}", get(get_import_job))
        .route("/api/import/job/{id}/cancel", post(post_import_job_cancel))
        .route("/api/import/attach-ref-db", post(post_import_attach_ref_db))
        .route("/api/import/open-workspace", post(post_import_open_workspace))
        .route("/api/desktop-settings", get(get_desktop_settings).post(post_desktop_settings))
        .route("/api/engines/profiles", get(get_engine_profiles).post(post_engine_profile))
        .route("/api/engines/profiles/{id}", delete(delete_engine_profile))
        .route("/api/engines/profiles/{id}/default", post(post_engine_profile_default))
        .route("/api/engines/profiles/{id}/load", post(post_engine_profile_load))
        .route("/api/vast/config", get(get_vast_config).post(post_vast_config))
        .route("/api/vast/on-close", post(post_vast_on_close))
        .route("/api/vast/instances/{id}/leave-on", post(post_vast_leave_on))
        .route("/api/vast/offers", post(post_vast_offers))
        .route("/api/vast/instances", get(get_vast_instances))
        .route("/api/vast/rent", post(post_vast_rent))
        .route("/api/vast/instances/{id}/start", post(post_vast_start))
        .route("/api/vast/instances/{id}/stop", post(post_vast_stop))
        .route("/api/vast/instances/{id}/timer", post(post_vast_instance_timer))
        .route("/api/vast/instances/{id}", delete(delete_vast_instance))
        .route("/api/vast/tunnel/connect", post(post_vast_tunnel_connect))
        .route("/api/vast/tunnel/disconnect", post(post_vast_tunnel_disconnect))
        .route("/api/vast/tunnel/status", get(get_vast_tunnel_status))
        .route("/ws", get(ws_handler))
        .merge(new_to_you::routes())
        .merge(dossier::routes())
        .merge(play::routes())
        .layer(cors)
        .with_state(state);

    if let Some(dir) = web_dir {
        if dir.is_dir() {
            info!(path = %dir.display(), "Serving Web Analysis Board UI");
            app = app.fallback_service(ServeDir::new(dir));
        }
    }

    app
}

async fn health() -> &'static str {
    "ok"
}

async fn get_talon_identity(State(state): State<AppState>) -> Json<serde_json::Value> {
    let canonical_data = std::fs::canonicalize(&state.data_dir)
        .unwrap_or_else(|_| state.data_dir.clone());
    Json(serde_json::json!({
        "app": "talon",
        "version": env!("CARGO_PKG_VERSION"),
        "pid": std::process::id(),
        "port": state.bind_port,
        "data_dir": canonical_data.to_string_lossy(),
        "mywork_dir": state.mywork_dir.to_string_lossy(),
        "db_attached": state.current_db().is_some(),
    }))
}

#[derive(Debug, Deserialize)]
struct OwnerRequest {
    pid: u32,
}

/// A Talon that finds this bridge still running after a crash takes it over.
async fn post_talon_owner(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<OwnerRequest>,
) -> StatusCode {
    if let Err(status) = state.check_auth(&headers, None) {
        return status;
    }
    match &state.owner {
        None => StatusCode::CONFLICT, // Started by hand: whoever started it stops it.
        Some(owner) if owner.set(req.pid) => StatusCode::NO_CONTENT,
        Some(_) => StatusCode::GONE,
    }
}

async fn get_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<BridgeStatus>, StatusCode> {
    state.check_auth(&headers, None)?;
    Ok(Json(state.status().await))
}

async fn get_profiles(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<ContemptProfile>>, StatusCode> {
    state.check_auth(&headers, None)?;
    Ok(Json(ContemptProfile::all_presets()))
}

async fn post_analyze(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AnalyzeRequest>,
) -> Result<Json<BridgeStatus>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;

    let multipv = req.multipv.unwrap_or(3).clamp(1, 10);
    let sf_multipv = req.stockfish_multipv.unwrap_or(multipv).clamp(1, 10);
    let lc0_multipv = req.lc0_multipv.unwrap_or(multipv).clamp(1, 10);
    let engines = req
        .engines
        .unwrap_or_else(|| vec![EngineId::Stockfish, EngineId::Lc0]);

    {
        let mut pos = state.current_position.lock().await;
        pos.fen = req.fen.clone();
        pos.moves = req.moves.clone();
        pos.multipv = multipv;
        pos.stockfish_multipv = sf_multipv;
        pos.lc0_multipv = lc0_multipv;
        pos.depth = req.depth;
        pos.movetime_ms = req.movetime_ms;
        pos.search_id = req.search_id;
    }

    let want_sf = engines.contains(&EngineId::Stockfish);
    let want_lc0 = engines.contains(&EngineId::Lc0);
    let compare_active = state.stockfish_b.lock().await.is_some();
    state.rebalance_threads(want_sf, want_lc0, compare_active).await;

    if want_sf {
        state
            .stockfish
            .start_analysis(
                req.fen.as_deref(),
                &req.moves,
                sf_multipv,
                req.depth,
                req.movetime_ms,
                req.search_id,
            )
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    } else {
        let _ = state.stockfish.stop().await;
    }

    if want_lc0 {
        state
            .lc0
            .start_analysis(
                req.fen.as_deref(),
                &req.moves,
                lc0_multipv,
                req.depth,
                req.movetime_ms,
                req.search_id,
            )
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    } else {
        let _ = state.lc0.stop().await;
    }

    Ok(Json(state.status().await))
}

#[derive(Deserialize)]
struct EngineUnloadReq {
    engine: Option<String>, // "stockfish" | "lc0" | "all"
}

async fn post_engine_unload(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<EngineUnloadReq>,
) -> Result<Json<BridgeStatus>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;

    let target = req.engine.as_deref().unwrap_or("all").to_ascii_lowercase();
    if target == "stockfish" || target == "all" {
        state.stockfish.unload().await;
        *state.alloc_sf_threads.lock().await = 0;
        if let Some(eng_b) = state.stockfish_b.lock().await.take() {
            eng_b.unload().await;
        }
    }
    if target == "lc0" || target == "all" {
        state.lc0.unload().await;
        *state.alloc_lc0_threads.lock().await = 0;
        // If Stockfish is still running, hand Lc0's reserved cores back immediately
        if state.stockfish.is_running().await {
            let compare_active = state.stockfish_b.lock().await.is_some();
            state.rebalance_threads(true, false, compare_active).await;
            let pos = state.current_position.lock().await.clone();
            let a_mpv = if pos.stockfish_multipv == 0 { 3 } else { pos.stockfish_multipv };
            let _ = state
                .stockfish
                .start_analysis(pos.fen.as_deref(), &pos.moves, a_mpv, pos.depth, pos.movetime_ms, pos.search_id)
                .await;
        }
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentProcess() -> isize;
            fn SetProcessWorkingSetSize(
                h_process: isize,
                dw_minimum_working_set_size: usize,
                dw_maximum_working_set_size: usize,
            ) -> i32;
        }
        unsafe {
            SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }
    Ok(Json(state.status().await))
}

async fn post_stop(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<BridgeStatus>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;

    let _ = state.stockfish.stop().await;
    let _ = state.lc0.stop().await;
    let eng_b = state.stockfish_b.lock().await.clone();
    if let Some(b) = eng_b {
        let _ = b.stop().await;
    }
    Ok(Json(state.status().await))
}

#[derive(Debug, Deserialize)]
struct EngineOptionsRequest {
    engine: EngineId,
    #[serde(default)]
    options: std::collections::HashMap<String, String>,
    multipv: Option<u32>,
}

async fn post_engine_options(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<EngineOptionsRequest>,
) -> Result<Json<BridgeStatus>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;

    let eng = match req.engine {
        EngineId::Stockfish => state.stockfish.clone(),
        EngineId::StockfishB => match state.stockfish_b.lock().await.clone() {
            Some(e) => e,
            None => return Err((StatusCode::BAD_REQUEST, "compare engine not active".to_string())),
        },
        EngineId::Lc0 => state.lc0.clone(),
    };
    let was_running = eng.is_running().await;
    let opts: Vec<(String, String)> = req.options.into_iter().collect();
    if req.engine == EngineId::Stockfish {
        for (k, v) in &opts {
            if k.eq_ignore_ascii_case("threads") {
                if let Ok(t) = v.parse::<u64>() {
                    let clamped = t.max(1);
                    *state.sf_total_threads.lock().await = clamped;
                    *state.alloc_sf_threads.lock().await = clamped;
                }
            }
        }
    } else if req.engine == EngineId::Lc0 {
        for (k, v) in &opts {
            if k.eq_ignore_ascii_case("threads") {
                if let Ok(t) = v.parse::<u64>() {
                    *state.alloc_lc0_threads.lock().await = t.max(1);
                }
            }
        }
    }
    eng.set_options(&opts, req.multipv)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if let Some(mpv) = req.multipv {
        let mut pos = state.current_position.lock().await;
        match req.engine {
            EngineId::Stockfish => pos.stockfish_multipv = mpv.clamp(1, 10),
            EngineId::Lc0 => pos.lc0_multipv = mpv.clamp(1, 10),
            EngineId::StockfishB => {}
        }
    }

    if was_running && req.engine != EngineId::StockfishB {
        let pos = state.current_position.lock().await.clone();
        let mpv = match req.engine {
            EngineId::Stockfish => if pos.stockfish_multipv == 0 { 3 } else { pos.stockfish_multipv },
            EngineId::Lc0 => if pos.lc0_multipv == 0 { 3 } else { pos.lc0_multipv },
            EngineId::StockfishB => 3,
        };
        let _ = eng
            .start_analysis(pos.fen.as_deref(), &pos.moves, mpv, pos.depth, pos.movetime_ms, pos.search_id)
            .await;
    }

    Ok(Json(state.status().await))
}

#[derive(Debug, Deserialize)]
struct CompareAnalyzeRequest {
    fen: Option<String>,
    #[serde(default)]
    moves: Vec<String>,
    multipv: Option<u32>,
    depth: Option<u32>,
    total_threads: Option<u64>,
    #[serde(default)]
    search_id: Option<u64>,
}

async fn ensure_stockfish_b(state: &AppState, half_threads: u64, multipv: u32) -> Arc<UciEngine> {
    let mut guard = state.stockfish_b.lock().await;
    if let Some(existing) = guard.as_ref() {
        return existing.clone();
    }
    let half_hash = (state.sf_hash_mb / 2).max(32);
    // Use new_lazy so we NEVER hold `state.stockfish_b` lock across process spawn or UCI handshake!
    let eng = Arc::new(UciEngine::new_lazy(
        EngineLaunchConfig {
            id: EngineId::StockfishB,
            binary: state.sf_bin.clone(),
            args: vec![],
            init_options: vec![
                ("Threads".to_string(), half_threads.to_string()),
                ("Hash".to_string(), half_hash.to_string()),
                ("MultiPV".to_string(), multipv.clamp(1, 10).to_string()),
                ("UCI_ShowWDL".to_string(), "true".to_string()),
            ],
        },
        state.events.clone(),
    ));
    *guard = Some(eng.clone());
    eng
}

async fn post_compare_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CompareAnalyzeRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;

    if let Some(t) = req.total_threads {
        if t >= 1 {
            *state.sf_total_threads.lock().await = t;
        }
    }
    let mpv = req.multipv.unwrap_or(3).clamp(1, 10);
    let sf_was_running = state.stockfish.is_running().await;
    let lc0_running = state.lc0.is_running().await;

    // Budget across Stockfish A + Stockfish B + Lc0 without oversubscribing the box
    let (sf_a, sf_b, lc0_t) = state.rebalance_threads(true, lc0_running, true).await;
    if sf_was_running {
        let pos = state.current_position.lock().await.clone();
        let a_mpv = if pos.stockfish_multipv == 0 { 3 } else { pos.stockfish_multipv };
        let _ = state
            .stockfish
            .start_analysis(pos.fen.as_deref(), &pos.moves, a_mpv, pos.depth, pos.movetime_ms, pos.search_id)
            .await;
    }

    let eng_b = ensure_stockfish_b(&state, sf_b, mpv).await;
    let _ = eng_b
        .set_options(&[("Threads".to_string(), sf_b.to_string())], None)
        .await;
    let _ = eng_b
        .start_analysis(req.fen.as_deref(), &req.moves, mpv, req.depth, None, req.search_id)
        .await;

    info!(sf_a, sf_b, lc0_t, "Compare mode started with balanced multi-engine CPU budget");
    Ok(Json(serde_json::json!({ "ok": true, "threads_each": sf_b, "sf_a": sf_a, "sf_b": sf_b, "lc0": lc0_t })))
}

async fn post_compare_analyze(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CompareAnalyzeRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;

    let total = *state.sf_total_threads.lock().await;
    let half = (total / 2).max(1);
    let mpv = req.multipv.unwrap_or(3).clamp(1, 10);
    let eng_b = ensure_stockfish_b(&state, half, mpv).await;
    let _ = eng_b
        .start_analysis(req.fen.as_deref(), &req.moves, mpv, req.depth, None, req.search_id)
        .await;

    Ok(Json(serde_json::json!({ "ok": true, "threads_each": half })))
}

async fn post_compare_stop(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;

    if let Some(eng_b) = state.stockfish_b.lock().await.take() {
        eng_b.unload().await;
    }

    let sf_was_running = state.stockfish.is_running().await;
    let lc0_running = state.lc0.is_running().await;
    let (sf_a, _, lc0_t) = state.rebalance_threads(true, lc0_running, false).await;
    if sf_was_running {
        let pos = state.current_position.lock().await.clone();
        let a_mpv = if pos.stockfish_multipv == 0 { 3 } else { pos.stockfish_multipv };
        let _ = state
            .stockfish
            .start_analysis(pos.fen.as_deref(), &pos.moves, a_mpv, pos.depth, pos.movetime_ms, pos.search_id)
            .await;
    }

    info!(sf_a, lc0_t, "Compare mode stopped; rebalanced CPU budget");
    Ok(Json(serde_json::json!({ "ok": true, "threads_restored": sf_a })))
}

async fn get_lc0_weights(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, StatusCode> {
    state.check_auth(&headers, None)?;
    let mut nets: Vec<serde_json::Value> = Vec::new();
    let dirs = [state.lc0_weights_dir.clone(), PathBuf::from("engines")];
    for dir in dirs {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                let p = e.path();
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if name.ends_with(".pb.gz") || name.ends_with(".pb") {
                    let size_mb = e.metadata().map(|m| m.len() as f64 / (1024.0 * 1024.0)).unwrap_or(0.0);
                    nets.push(serde_json::json!({
                        "name": name,
                        "path": p.to_string_lossy(),
                        "size_mb": (size_mb * 10.0).round() / 10.0,
                    }));
                }
            }
        }
    }
    nets.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(Json(serde_json::json!({ "weights": nets })))
}

async fn post_lc0_contempt(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<UpdateContemptRequest>,
) -> Result<Json<ContemptProfile>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;

    let mut profile = match req.preset {
        Some(preset) => ContemptProfile::preset(preset),
        None => state.lc0_contempt.lock().await.clone(),
    };

    let mut customized = false;
    if let Some(mode) = req.contempt_mode {
        profile.contempt_mode = mode;
        customized = true;
    }
    if let Some(elo) = req.wdl_calibration_elo {
        profile.wdl_calibration_elo = elo;
        customized = true;
    }
    if let Some(c) = req.contempt {
        profile.contempt = c;
        customized = true;
    }
    if let Some(obj) = req.wdl_eval_objectivity {
        profile.wdl_eval_objectivity = obj;
        customized = true;
    }
    if let Some(ds) = req.draw_score {
        profile.draw_score = ds;
        customized = true;
    }
    if customized {
        profile.id = ContemptProfileId::Custom;
        profile.label = "Custom".to_string();
        profile.description = "Custom Lc0 contempt parameters.".to_string();
    }

    let was_running = state.lc0.is_running().await;
    state
        .lc0
        .apply_contempt(&profile)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    *state.lc0_contempt.lock().await = profile.clone();
    let _ = state.events.send(BridgeEvent::ContemptUpdated {
        profile: profile.clone(),
    });

    // If Lc0 was actively analyzing, immediately restart it with the new contempt profile.
    if was_running {
        let pos = state.current_position.lock().await.clone();
        let multipv = if pos.multipv == 0 { 3 } else { pos.multipv };
        if let Err(e) = state
            .lc0
            .start_analysis(
                pos.fen.as_deref(),
                &pos.moves,
                multipv,
                pos.depth,
                pos.movetime_ms,
                pos.search_id,
            )
            .await
        {
            warn!(error = %e, "failed to resume lc0 after contempt switch");
        }
    }

    info!(profile = %profile.id, "Updated Lc0 contempt profile");
    Ok(Json(profile))
}

async fn post_session_extend(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ExtendSessionRequest>,
) -> Result<Json<chess_cloud_core::SessionTimerStatus>, StatusCode> {
    state.check_auth(&headers, None)?;
    let mins = req.minutes.unwrap_or(60).max(1);
    Ok(Json(state.watchdog.extend(mins).await))
}

async fn post_session_timer(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SessionTimerRequest>,
) -> Result<Json<chess_cloud_core::SessionTimerStatus>, StatusCode> {
    state.check_auth(&headers, None)?;
    Ok(Json(state.watchdog.set_timer(req.enabled, req.minutes).await))
}

async fn post_shutdown(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<ShutdownRequest>>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    state.check_auth(&headers, None)?;
    if let Some(expected) = state.instance_token.as_deref() {
        if let Some(provided) = headers
            .get("x-talon-instance-token")
            .and_then(|v| v.to_str().ok())
        {
            if provided != expected {
                return Err(StatusCode::FORBIDDEN);
            }
        }
    }
    let destroy_vast = body.map(|b| b.destroy_vast_instance).unwrap_or(true);
    *state.destroy_vast_on_shutdown.lock().await = destroy_vast;
    state
        .watchdog
        .trigger_shutdown("Manual shutdown requested via API")
        .await;
    Ok(Json(serde_json::json!({
        "status": "shutting_down",
        "destroy_vast_instance": destroy_vast
    })))
}

#[derive(Debug, Deserialize)]
struct DbLookupQuery {
    fen: String,
    anchor_fen: Option<String>,
    include: Option<String>,
    exclude: Option<String>,
    min_elo: Option<u16>,
    min_year: Option<u16>,
    max_year: Option<u16>,
    limit: Option<usize>,
    /// Count finished latest games too. On unless switched off.
    live: Option<bool>,
    #[serde(default)]
    db: u32,
}

async fn get_db_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<DbStatus>, StatusCode> {
    state.check_auth(&headers, None)?;
    let Some(db) = state.current_db() else {
        return Err(StatusCode::NOT_FOUND);
    };
    Ok(Json(DbStatus {
        meta: db.meta.clone(),
        starter: is_starter(&state, &db),
        key: kept_dbs::key_of(&db.dir),
    }))
}

/// The sample reference database. The desktop program puts it there on the very first start.
const STARTER_DB: &str = "starter-db";

#[derive(serde::Serialize)]
struct DbStatus {
    #[serde(flatten)]
    meta: chess_cloud_db::DbMeta,
    /// This is the sample database, which can be deleted from the library.
    starter: bool,
    key: u32,
}

fn is_starter(state: &AppState, db: &DbReader) -> bool {
    let full = |p: &std::path::Path| p.canonicalize().ok();
    let samples = full(&state.data_dir.join(STARTER_DB));
    samples.is_some() && samples == full(&db.dir)
}

/// Deletes the sample reference database. No other database can be deleted here.
async fn delete_db_starter(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<StatusCode, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let dir = state.data_dir.join(STARTER_DB);
    if let Ok(mut guard) = state.db.write() {
        if guard.as_ref().is_some_and(|db| is_starter(&state, db)) {
            *guard = None;
        }
    }
    // Without this file the folder is no longer a database, even if the rest is still in use.
    // Windows keeps files open until a search that is still running has ended.
    for wait in [0, 100, 300, 1000, 3000] {
        tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
        let _ = std::fs::remove_file(dir.join("meta.json"));
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => return Ok(StatusCode::NO_CONTENT),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(StatusCode::NO_CONTENT),
            Err(_) => {}
        }
    }
    Err((
        StatusCode::CONFLICT,
        "The sample database is still in use. Close Talon, open it again and retry.".to_string(),
    ))
}

async fn get_db_lookup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<DbLookupQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let db = state.db_of(q.db).map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    let filter = CategoryFilter {
        include: q
            .include
            .as_deref()
            .map(CategoryFlags::parse_csv)
            .unwrap_or(0),
        // Always exclude FICS games from lookups.
        exclude: q
            .exclude
            .as_deref()
            .map(CategoryFlags::parse_csv)
            .unwrap_or(0)
            | CategoryFlags::FICS,
        min_elo: q.min_elo.unwrap_or(0),
        min_year: q.min_year.unwrap_or(0),
        max_year: q.max_year.unwrap_or(0),
    };
    let limit = q.limit.unwrap_or(25).clamp(1, 100);
    let fen = q.fen;
    let anchor_fen = q.anchor_fen;
    let key = q.db;
    let live = (key == 0 && q.live.unwrap_or(true)).then(|| Arc::clone(&state.live));
    let resp = tokio::task::spawn_blocking(move || {
        if let Some(live) = &live {
            live.sync_with_reference(&db);
        }
        let live = live.as_ref().map(|l| l.read());
        db.lookup_with_continuation(
            &fen,
            anchor_fen.as_deref(),
            &filter,
            limit,
            400_000,
            live.as_deref(),
        )
    })
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    with_key(resp, key)
}

#[derive(Debug, Deserialize)]
struct DbBrowseQuery {
    #[serde(default)]
    db: u32,
    player: Option<String>,
    ignore_colors: Option<bool>,
    white: Option<String>,
    black: Option<String>,
    event: Option<String>,
    eco: Option<String>,
    result: Option<String>,
    sort: Option<String>,
    include: Option<String>,
    exclude: Option<String>,
    min_elo: Option<u16>,
    min_year: Option<u16>,
    max_year: Option<u16>,
    offset: Option<usize>,
    limit: Option<usize>,
}

/// Puts the database's key in the upper half of its game ids, so that a game opened from the list
/// is looked up in the right database.
fn with_key(resp: impl serde::Serialize, key: u32) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let mut resp = serde_json::to_value(resp).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    for game in resp["games"].as_array_mut().into_iter().flatten().filter(|_| key != 0) {
        let id = game["id"].as_u64().unwrap_or(0);
        game["id"] = ((key as u64) << 32 | id).into();
    }
    Ok(Json(resp))
}

#[derive(serde::Serialize)]
struct OtherDbs {
    kept: Vec<KeptDb>,
    broadcast_games: usize,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct TwicQuery {
    /// Also ask the site for its newest issue.
    check: bool,
}

/// How the TWIC games stand here, and with `check` on the site.
async fn get_twic(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TwicQuery>,
) -> Result<Json<twic_sync::Status>, StatusCode> {
    state.check_auth(&headers, None)?;
    let problem = if q.check { state.twic.check().await.err() } else { None };
    let mut status = state.twic.status(state.own_reference().as_deref());
    if let Some(err) = problem {
        status.progress.error = Some(err.to_string());
    }
    Ok(Json(status))
}

async fn post_twic(
    State(state): State<AppState>,
    headers: HeaderMap,
    wanted: Option<Json<twic_sync::Wanted>>,
) -> Result<Json<twic_sync::Status>, StatusCode> {
    state.check_auth(&headers, None)?;
    let own = state.own_reference();
    let wanted = wanted.map(|w| w.0).unwrap_or_default();
    state.twic.start(Arc::clone(&state.db), own.clone(), Arc::clone(&state.live), wanted);
    Ok(Json(state.twic.status(own.as_deref())))
}

async fn delete_twic(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<twic_sync::Status>, StatusCode> {
    state.check_auth(&headers, None)?;
    state.twic.stop();
    Ok(Json(state.twic.status(state.own_reference().as_deref())))
}

#[derive(Debug, Deserialize)]
struct TwicGamesQuery {
    db: u32,
    first: u32,
    count: u32,
}

/// The games of the last update.
async fn get_twic_games(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TwicGamesQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state.check_auth(&headers, None).map_err(|s| (s, "unauthorized".to_string()))?;
    let db = state.db_of(q.db).map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    let games = tokio::task::spawn_blocking(move || db.games_added(q.first, q.count, 10_000))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    with_key(games, q.db)
}

/// The databases shown beside the reference and the user's own files. Opens none of them.
async fn get_other_dbs(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<OtherDbs>, StatusCode> {
    state.check_auth(&headers, None)?;
    tokio::task::spawn_blocking(move || {
        Json(OtherDbs { kept: state.kept_dbs(), broadcast_games: state.live.saved_games() })
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

async fn get_db_browse(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<DbBrowseQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let key = q.db;
    let db = state.db_of(q.db).map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    let filter = CategoryFilter {
        include: q.include.as_deref().map(CategoryFlags::parse_csv).unwrap_or(0),
        exclude: q.exclude.as_deref().map(CategoryFlags::parse_csv).unwrap_or(0)
            | CategoryFlags::FICS,
        min_elo: q.min_elo.unwrap_or(0),
        min_year: q.min_year.unwrap_or(0),
        max_year: q.max_year.unwrap_or(0),
    };
    let offset = q.offset.unwrap_or(0);
    let limit = q.limit.unwrap_or(80).clamp(1, 200);
    let resp = tokio::task::spawn_blocking(move || {
        db.browse_games_with_colors(
            &filter,
            q.player.as_deref(),
            q.white.as_deref(),
            q.black.as_deref(),
            q.event.as_deref(),
            q.eco.as_deref(),
            q.result.as_deref(),
            q.sort.as_deref(),
            offset,
            limit,
            q.ignore_colors.unwrap_or(false),
        )
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    with_key(resp, key)
}

async fn get_live_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<LiveStatus>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let live = Arc::clone(&state.live);
    tokio::task::spawn_blocking(move || live.status())
        .await
        .map(Json)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

/// Starts a download in the background and answers at once.
async fn post_live_update(
    State(state): State<AppState>,
    headers: HeaderMap,
    wanted: Option<Json<Wanted>>,
) -> Result<Json<LiveStatus>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    state.live.start(state.current_db(), wanted.map(|w| w.0).unwrap_or_default());
    get_live_status(State(state), headers).await
}

async fn delete_live_update(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<LiveStatus>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    state.live.stop();
    get_live_status(State(state), headers).await
}

#[derive(Debug, Deserialize)]
struct EstimateQuery {
    event: String,
}

async fn get_live_estimate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<EstimateQuery>,
) -> Result<Json<Estimate>, (StatusCode, String)> {
    state.check_auth(&headers, None).map_err(|s| (s, "unauthorized".to_string()))?;
    if q.event.is_empty() || !q.event.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err((StatusCode::BAD_REQUEST, "unknown event".to_string()));
    }
    state.live.estimate(&q.event).await.map(Json).map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))
}

async fn get_live_events(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<EventChoice>>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    state.live.choices().await.map(Json).map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))
}

async fn get_lichess_account(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<AccountStatus>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    Ok(Json(state.live.account.status()))
}

async fn post_lichess_sign_in(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<AccountStatus>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    state
        .live
        .account
        .start(state.bind_port)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    get_lichess_account(State(state), headers).await
}

async fn delete_lichess_account(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<AccountStatus>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    state
        .live
        .account
        .sign_out()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    get_lichess_account(State(state), headers).await
}

/// Opened in the user's browser, which has no password for Talon. It only leads on to Lichess, and
/// only after Sign in was pressed.
async fn get_lichess_sign_in(State(state): State<AppState>) -> Response {
    match state.live.account.sign_in_page() {
        Some(url) => ([(header::CACHE_CONTROL, "no-store")], Redirect::to(&url)).into_response(),
        None => (StatusCode::NOT_FOUND, "Start the sign-in in Talon.").into_response(),
    }
}

#[derive(Deserialize)]
struct SignedInQuery {
    #[serde(default)]
    state: String,
    code: Option<String>,
}

async fn get_lichess_signed_in(State(state): State<AppState>, Query(q): Query<SignedInQuery>) -> Response {
    let result = state.live.account.finish(&q.state, q.code.as_deref()).await;
    let safety = [
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'"),
    ];
    (safety, Html(lichess_account::closing_page(&result))).into_response()
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LiveSearchQuery {
    official: bool,
    fen: String,
    white: String,
    black: String,
    event: String,
    eco: String,
    result: String,
    sort: String,
    ignore_colors: bool,
    min_elo: u16,
    min_year: u16,
    max_year: u16,
    limit: Option<usize>,
}

/// Searches the saved latest games only. Never waits for the network.
async fn get_live_search(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<LiveSearchQuery>,
) -> Result<Json<LiveSearchResponse>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let query = LiveQuery {
        filter: CategoryFilter {
            min_elo: q.min_elo,
            min_year: q.min_year,
            max_year: q.max_year,
            ..Default::default()
        },
        white: q.white,
        black: q.black,
        event: q.event,
        eco: q.eco,
        result: q.result,
        sort: q.sort,
        fen: q.fen,
        ignore_colors: q.ignore_colors,
        official: q.official,
        limit: q.limit.unwrap_or(200).clamp(1, 10_000),
    };
    let live = Arc::clone(&state.live);
    let db = state.current_db();
    tokio::task::spawn_blocking(move || {
        if let Some(db) = db {
            live.sync_with_reference(&db);
        }
        live.read().search(&query)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map(Json)
    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))
}

async fn get_db_game(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<u64>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let pgn = tokio::task::spawn_blocking(move || match ((id >> 32) as u32, id as u32) {
        (0, id) if id >= LIVE_ID_BASE => state.live.read().game_pgn(id),
        (key, id) => state.db_of(key)?.game_pgn(id),
    })
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    Ok(Json(serde_json::json!({ "id": id, "pgn": pgn })))
}

#[derive(Debug, Deserialize)]
struct DbPlayersQuery {
    q: Option<String>,
    min_games: Option<u32>,
    sort: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
}

async fn get_db_players(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<DbPlayersQuery>,
) -> Result<Json<chess_cloud_db::PlayersResponse>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let Some(db) = state.current_db() else {
        return Err((StatusCode::NOT_FOUND, "database index not attached".to_string()));
    };
    let min_games = q.min_games.unwrap_or(1);
    let offset = q.offset.unwrap_or(0);
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let resp = tokio::task::spawn_blocking(move || {
        db.search_players(q.q.as_deref(), min_games, q.sort.as_deref(), offset, limit)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(resp))
}

#[derive(Debug, Deserialize)]
struct DbPrepareQuery {
    fen: String,
    player_ids: Option<String>,
    players: Option<String>,
    color: Option<String>,
    include: Option<String>,
    exclude: Option<String>,
    min_elo: Option<u16>,
    min_year: Option<u16>,
    max_year: Option<u16>,
    limit: Option<usize>,
}

async fn get_db_prepare(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<DbPrepareQuery>,
) -> Result<Json<chess_cloud_db::PrepareResponse>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let Some(db) = state.current_db() else {
        return Err((StatusCode::NOT_FOUND, "database index not attached".to_string()));
    };
    let player_ids: Vec<u32> = q
        .player_ids
        .as_deref()
        .unwrap_or("")
        .split(',')
        .filter_map(|s| s.trim().parse::<u32>().ok())
        .collect();
    let player_names: Vec<String> = q
        .players
        .as_deref()
        .unwrap_or("")
        .split('|')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let color = q.color.unwrap_or_else(|| "white".to_string());
    let filter = CategoryFilter {
        include: q.include.as_deref().map(CategoryFlags::parse_csv).unwrap_or(0),
        exclude: q.exclude.as_deref().map(CategoryFlags::parse_csv).unwrap_or(0)
            | CategoryFlags::FICS,
        min_elo: q.min_elo.unwrap_or(0),
        min_year: q.min_year.unwrap_or(0),
        max_year: q.max_year.unwrap_or(0),
    };
    let limit = q.limit.unwrap_or(200).clamp(1, 500);
    let fen = q.fen;
    let resp = tokio::task::spawn_blocking(move || {
        db.prepare_lookup(&fen, &player_ids, &player_names, &color, &filter, limit)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(resp))
}

#[derive(Debug, Deserialize)]
struct DbSnippetsReq {
    game_ids: Vec<u64>,
    from_fen: Option<String>,
    plies: Option<usize>,
}

async fn post_db_snippets(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<DbSnippetsReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let plies = req.plies.unwrap_or(14);
    let snippets = tokio::task::spawn_blocking(move || {
        let from = req.from_fen.as_deref();
        let mut by_db: HashMap<u32, Vec<u32>> = HashMap::new();
        for id in req.game_ids {
            by_db.entry((id >> 32) as u32).or_default().push(id as u32);
        }
        let mut out: HashMap<u64, String> = HashMap::new();
        for (key, ids) in by_db {
            let live = |id: &u32| key == 0 && *id >= LIVE_ID_BASE;
            let (live, saved): (Vec<u32>, Vec<u32>) = ids.into_iter().partition(live);
            let mut found = match state.db_of(key) {
                Ok(db) => db.game_snippets(&saved, from, plies),
                Err(_) => Default::default(),
            };
            if !live.is_empty() {
                found.extend(state.live.read().snippets(&live, from, plies));
            }
            out.extend(found.into_iter().map(|(id, text)| ((key as u64) << 32 | id as u64, text)));
        }
        out
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "snippets": snippets })))
}

#[derive(Debug, Deserialize)]
struct MyWorkPlayersQuery {
    path: String,
    q: Option<String>,
    sort: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
}

async fn get_mywork_players(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<MyWorkPlayersQuery>,
) -> Result<Json<chess_cloud_db::PlayersResponse>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let dir = state.mywork_dir.clone();
    let offset = q.offset.unwrap_or(0);
    let limit = q.limit.unwrap_or(150).clamp(1, 500);
    let resp = tokio::task::spawn_blocking(move || {
        mywork::list_players_in_pgn(&dir, &q.path, q.q.as_deref(), q.sort.as_deref(), offset, limit)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(resp))
}

#[derive(Debug, Deserialize)]
struct MyWorkPrepareQuery {
    path: String,
    fen: String,
    players: Option<String>,
    color: Option<String>,
    limit: Option<usize>,
}

async fn get_mywork_prepare(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<MyWorkPrepareQuery>,
) -> Result<Json<chess_cloud_db::PrepareResponse>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let dir = state.mywork_dir.clone();
    let player_names: Vec<String> = q
        .players
        .as_deref()
        .unwrap_or("")
        .split('|')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let color = q.color.unwrap_or_else(|| "white".to_string());
    let limit = q.limit.unwrap_or(200).clamp(1, 500);
    let resp = tokio::task::spawn_blocking(move || {
        mywork::prepare_in_pgn(&dir, &q.path, &q.fen, &player_names, &color, limit)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(resp))
}

#[derive(Debug, Deserialize)]
struct MyWorkSnippetsReq {
    path: String,
    game_indices: Vec<usize>,
    from_fen: Option<String>,
    plies: Option<usize>,
}

async fn post_mywork_snippets(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MyWorkSnippetsReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let dir = state.mywork_dir.clone();
    let plies = req.plies.unwrap_or(14);
    let snippets = tokio::task::spawn_blocking(move || {
        mywork::snippets_in_pgn(&dir, &req.path, &req.game_indices, req.from_fen.as_deref(), plies)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!({ "snippets": snippets })))
}

#[derive(Debug, Deserialize)]
struct MyWorkPathQuery {
    path: String,
}

#[derive(Debug, Deserialize)]
struct MyWorkGameQuery {
    path: String,
    index: usize,
}

#[derive(Debug, Deserialize)]
struct MyWorkFolderReq {
    path: String,
}

#[derive(Debug, Deserialize)]
struct MyWorkSaveReq {
    path: String,
    pgn: String,
}

#[derive(Debug, Deserialize)]
struct MyWorkReplaceGameReq {
    path: String,
    index: usize,
    pgn: String,
    #[serde(default)]
    expected_fingerprint: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MyWorkDeleteGamesReq {
    path: String,
    indices: Vec<usize>,
}

#[derive(Debug, Deserialize)]
struct MyWorkSearchQuery {
    fen: String,
    path: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn get_mywork_tree(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let root = state.mywork_dir.clone();
    let nodes = tokio::task::spawn_blocking(move || mywork::list_tree(&root))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({
        "root": state.mywork_dir.display().to_string(),
        "nodes": nodes
    })))
}

async fn post_mywork_folder(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MyWorkFolderReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let root = state.mywork_dir.clone();
    let created = tokio::task::spawn_blocking(move || mywork::create_folder(&root, &req.path))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!({ "path": created })))
}

async fn get_mywork_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<MyWorkPathQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let root = state.mywork_dir.clone();
    let path = q.path.clone();
    let pgn = tokio::task::spawn_blocking(move || mywork::read_pgn(&root, &path))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    Ok(Json(serde_json::json!({ "path": q.path, "pgn": pgn })))
}

async fn post_mywork_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MyWorkSaveReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let root = state.mywork_dir.clone();
    let (saved, fingerprint) =
        tokio::task::spawn_blocking(move || mywork::save_pgn(&root, &req.path, &req.pgn))
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let idx_ref = Arc::clone(&state.mywork_index);
    let root_bg = state.mywork_dir.clone();
    let saved_bg = saved.clone();
    tokio::task::spawn_blocking(move || idx_ref.reindex_file(&root_bg, &saved_bg));
    Ok(Json(serde_json::json!({ "path": saved, "index": 0, "fingerprint": fingerprint })))
}

async fn post_mywork_append(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MyWorkSaveReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let root = state.mywork_dir.clone();
    let (saved, index, fingerprint) =
        tokio::task::spawn_blocking(move || mywork::append_pgn(&root, &req.path, &req.pgn))
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let idx_ref = Arc::clone(&state.mywork_index);
    let root_bg = state.mywork_dir.clone();
    let saved_bg = saved.clone();
    tokio::task::spawn_blocking(move || idx_ref.reindex_file(&root_bg, &saved_bg));
    Ok(Json(serde_json::json!({ "path": saved, "index": index, "fingerprint": fingerprint })))
}

async fn post_mywork_replace_game(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MyWorkReplaceGameReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let expected_fp = req
        .expected_fingerprint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            (
                StatusCode::CONFLICT,
                "Missing target game fingerprint — reload the game or use Save As to prevent overwriting a different game.".to_string(),
            )
        })?
        .to_string();
    let root = state.mywork_dir.clone();
    let (saved, index, fingerprint) = tokio::task::spawn_blocking(move || {
        mywork::replace_game_in_pgn(
            &root,
            &req.path,
            req.index,
            &req.pgn,
            Some(expected_fp.as_str()),
        )
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| {
        let msg = e.to_string();
        if let Some(stripped) = msg.strip_prefix("CONFLICT: ") {
            (StatusCode::CONFLICT, stripped.to_string())
        } else {
            (StatusCode::BAD_REQUEST, msg)
        }
    })?;
    let idx_ref = Arc::clone(&state.mywork_index);
    let root_bg = state.mywork_dir.clone();
    let saved_bg = saved.clone();
    tokio::task::spawn_blocking(move || idx_ref.reindex_file(&root_bg, &saved_bg));
    Ok(Json(serde_json::json!({ "path": saved, "index": index, "fingerprint": fingerprint })))
}

async fn post_mywork_delete_games(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MyWorkDeleteGamesReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let root = state.mywork_dir.clone();
    let (saved, deleted, remaining) = tokio::task::spawn_blocking(move || {
        mywork::delete_games_in_pgn(&root, &req.path, &req.indices)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let idx_ref = Arc::clone(&state.mywork_index);
    let root_bg = state.mywork_dir.clone();
    let saved_bg = saved.clone();
    tokio::task::spawn_blocking(move || idx_ref.reindex_file(&root_bg, &saved_bg));
    Ok(Json(serde_json::json!({
        "path": saved,
        "deleted": deleted,
        "remaining": remaining,
    })))
}

async fn get_mywork_games(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<MyWorkPathQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let root = state.mywork_dir.clone();
    let path = q.path.clone();
    let games = tokio::task::spawn_blocking(move || mywork::list_games_in_pgn(&root, &path))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    Ok(Json(serde_json::json!({ "path": q.path, "games": games })))
}

async fn get_mywork_game(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<MyWorkGameQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let root = state.mywork_dir.clone();
    let path = q.path.clone();
    let idx = q.index;
    let pgn = tokio::task::spawn_blocking(move || mywork::get_game_in_pgn(&root, &path, idx))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    let fingerprint = mywork::game_fingerprint(&pgn);
    Ok(Json(serde_json::json!({
        "path": q.path,
        "index": idx,
        "pgn": pgn,
        "fingerprint": fingerprint,
    })))
}

async fn delete_mywork_item(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<MyWorkPathQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let root = state.mywork_dir.clone();
    let path = q.path.clone();
    let idx_ref = Arc::clone(&state.mywork_index);
    tokio::task::spawn_blocking(move || {
        mywork::delete_item(&root, &path)?;
        idx_ref.remove_path(&path);
        Ok::<_, anyhow::Error>(())
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!({ "deleted": q.path })))
}

async fn get_mywork_search(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<MyWorkSearchQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let idx_ref = Arc::clone(&state.mywork_index);
    let fen = q.fen.clone();
    let filter_path = q.path.clone().filter(|s| !s.trim().is_empty());
    let limit = q.limit.map(|l| l.clamp(1, 5000));
    let res = tokio::task::spawn_blocking(move || {
        idx_ref.lookup_fen_filtered(&fen, filter_path.as_deref(), limit)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!({
        "hits": res.hits,
        "total_hits": res.total_hits,
        "next_moves": res.next_moves,
        "ready": res.ready,
        "indexed_games": res.indexed_games,
    })))
}

#[derive(Debug, Deserialize)]
struct MyWorkRenameReq {
    old_path: String,
    new_name: String,
}

async fn post_mywork_rename(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MyWorkRenameReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let root = state.mywork_dir.clone();
    let old_path = req.old_path.clone();
    let new_name = req.new_name.clone();
    let idx_ref = Arc::clone(&state.mywork_index);
    let new_path = tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
        let renamed = mywork::rename_item(&root, &old_path, &new_name)?;
        idx_ref.remove_path(&old_path);
        idx_ref.reindex_file(&root, &renamed);
        Ok(renamed)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!({ "old_path": req.old_path, "new_path": new_path })))
}

#[derive(Debug, Deserialize)]
struct MyWorkTrashReq {
    path: String,
}

#[derive(Debug, Deserialize)]
struct MyWorkTrashIdReq {
    id: String,
}

#[derive(Debug, Deserialize)]
struct MyWorkTrashDelQuery {
    id: Option<String>,
}

async fn get_mywork_trash(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let root = state.mywork_dir.clone();
    let items = tokio::task::spawn_blocking(move || mywork::list_trash(&root))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "items": items })))
}

async fn post_mywork_trash(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MyWorkTrashReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let root = state.mywork_dir.clone();
    let path = req.path.clone();
    let idx_ref = Arc::clone(&state.mywork_index);
    let id = tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
        let tid = mywork::trash_item(&root, &path)?;
        idx_ref.remove_path(&path);
        Ok(tid)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!({ "id": id, "path": req.path })))
}

async fn post_mywork_trash_restore(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MyWorkTrashIdReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let root = state.mywork_dir.clone();
    let id = req.id.clone();
    let idx_ref = Arc::clone(&state.mywork_index);
    let restored = tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
        let p = mywork::restore_trash_item(&root, &id)?;
        idx_ref.reindex_file(&root, &p);
        Ok(p)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!({ "restored_path": restored })))
}

async fn delete_mywork_trash(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<MyWorkTrashDelQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let root = state.mywork_dir.clone();
    let id = q.id.clone();
    let purged = tokio::task::spawn_blocking(move || mywork::purge_trash_item(&root, id.as_deref()))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!({ "purged": purged })))
}

#[derive(Debug, Deserialize)]
struct OnlineImportReq {
    chesscom_user: Option<String>,
    lichess_user: Option<String>,
    target_path: Option<String>,
    max_months: Option<usize>,
    max_games: Option<usize>,
    time_class: Option<String>,
    titled_tuesday_only: Option<bool>,
}

/// The newest `max_games` Chess.com games that match the filters, as (pgn, url) pairs.
/// Saved games count towards the limit, so a re-sync looks at the same recent window
/// instead of reaching further back each time.
async fn fetch_chesscom_games(
    client: &reqwest::Client,
    user: &str,
    max_months: usize,
    max_games: usize,
    time_class: &str,
    tt_only: bool,
) -> Result<(Vec<(String, String)>, Option<String>), String> {
    let resp = client
        .get(format!("https://api.chess.com/pub/player/{user}/games/archives"))
        .send()
        .await
        .map_err(|e| format!("Chess.com could not be reached: {e}."))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(format!("Chess.com has no player named '{user}'."));
    }
    if !resp.status().is_success() {
        return Err(format!("Chess.com refused the request ({}).", resp.status()));
    }
    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("Chess.com sent an unreadable reply: {e}."))?;
    let mut archives: Vec<String> = body["archives"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    archives.reverse(); // newest month first
    if max_months > 0 {
        archives.truncate(max_months);
    }

    let mut out = Vec::new();
    let mut failed_months = 0usize;
    'months: for m_url in archives {
        let month = match client.get(&m_url).send().await {
            Ok(r) if r.status().is_success() => r.json::<serde_json::Value>().await.ok(),
            _ => None,
        };
        let Some(games) = month.as_ref().and_then(|m| m["games"].as_array()) else {
            failed_months += 1;
            continue;
        };
        for g in games.iter().rev() {
            if out.len() >= max_games {
                break 'months;
            }
            let rules = g["rules"].as_str().unwrap_or("chess").to_ascii_lowercase();
            let variant_tag: Option<&'static str> = match rules.as_str() {
                "chess" => None,
                "chess960" => Some("Chess960"),
                "crazyhouse" => Some("Crazyhouse"),
                "threecheck" => Some("Three-check"),
                "kingofthehill" => Some("King of the Hill"),
                _ => continue,
            };
            let tc = g["time_class"].as_str().unwrap_or("").to_ascii_lowercase();
            let is_variant_filter = matches!(
                time_class,
                "crazyhouse" | "atomic" | "antichess" | "threecheck" | "kingofthehill" | "racingkings" | "horde" | "chess960"
            );
            if is_variant_filter {
                if rules != time_class {
                    continue;
                }
            } else if time_class != "all" && tc != time_class {
                continue;
            }
            let Some(raw_pgn) = g["pgn"].as_str() else {
                continue;
            };
            let lower = raw_pgn.to_ascii_lowercase();
            let is_tt = g["tournament"]
                .as_str()
                .unwrap_or("")
                .to_ascii_lowercase()
                .contains("titled-tuesday")
                || lower.contains("titled-tuesday")
                || lower.contains("titled tuesday");
            if tt_only && !is_tt {
                continue;
            }
            let mut pgn = raw_pgn.trim().to_string();
            if is_tt {
                pgn = pgn.replacen("[Event \"Live Chess\"]", "[Event \"Titled Tuesday\"]", 1);
            }
            if let Some(vtag) = variant_tag {
                if !pgn.contains("[Variant ") {
                    pgn = format!("[Variant \"{vtag}\"]\n{pgn}");
                }
            }
            out.push((pgn, g["url"].as_str().unwrap_or("").to_string()));
        }
    }
    let warning = (failed_months > 0).then(|| {
        format!("Chess.com did not return {failed_months} month(s) of games. Sync again to pick them up.")
    });
    Ok((out, warning))
}

/// The newest `max_games` Lichess games that match the filter.
async fn fetch_lichess_games(
    client: &reqwest::Client,
    account: &LichessAccount,
    user: &str,
    max_games: usize,
    time_class: &str,
) -> Result<Vec<String>, String> {
    let mut url = format!(
        "{}/api/games/user/{user}?max={max_games}&pgnInJson=false&opening=true&clocks=false&evals=false",
        account.base()
    );
    if time_class != "all" {
        let perf = match time_class {
            "threecheck" => "threeCheck",
            "kingofthehill" => "kingOfTheHill",
            "racingkings" => "racingKings",
            other => other,
        };
        url.push_str(&format!("&perfType={perf}"));
    }
    // Lichess streams about 20 games per second, so the time allowed grows with the limit.
    let request = || {
        client
            .get(&url)
            .header("Accept", "application/x-chess-pgn")
            .timeout(std::time::Duration::from_secs(60 + max_games as u64 / 8))
    };
    let _turn = account.turn.lock().await;
    let (resp, _) = account
        .send(request)
        .await
        .map_err(|e| format!("Lichess could not be reached: {e}."))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(format!("Lichess has no player named '{user}'."));
    }
    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err("Lichess is limiting requests. Wait a minute and sync again.".to_string());
    }
    if !resp.status().is_success() {
        return Err(format!("Lichess refused the request ({}).", resp.status()));
    }
    let raw = resp
        .text()
        .await
        .map_err(|e| format!("The Lichess download was interrupted: {e}."))?;
    Ok(split_simple_pgns(&raw))
}

async fn post_mywork_import_online(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<OnlineImportReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;

    let cc_user = req
        .chesscom_user
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(clean_username)
        .transpose()
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?
        .map(|s| s.to_ascii_lowercase());
    let li_user = req
        .lichess_user
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(clean_username)
        .transpose()
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    if cc_user.is_none() && li_user.is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Provide a Chess.com and/or Lichess username".to_string(),
        ));
    }

    let mut target_path = req
        .target_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("OnlineGames.pgn")
        .to_string();
    if !target_path.to_ascii_lowercase().ends_with(".pgn") {
        target_path.push_str(".pgn");
    }

    let max_months = req.max_months.unwrap_or(6);
    let max_games = req.max_games.unwrap_or(400).clamp(1, 5000);
    let time_class = req
        .time_class
        .as_deref()
        .unwrap_or("all")
        .to_ascii_lowercase();
    let tt_only = req.titled_tuesday_only.unwrap_or(false);

    // One sync at a time. Two at once would both see a game as missing, and save it twice.
    static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _turn = ONE_AT_A_TIME.lock().await;

    // Read what is already saved, so only games missing from the database are added.
    // An unreadable file must stop the sync: treating it as empty would duplicate every game.
    let root_for_read = state.mywork_dir.clone();
    let path_for_read = target_path.clone();
    let mut saved = tokio::task::spawn_blocking(move || -> anyhow::Result<SavedGames> {
        if !mywork::safe_resolve(&root_for_read, &path_for_read)?.exists() {
            return Ok(SavedGames::default());
        }
        Ok(SavedGames::from_pgn(&mywork::read_pgn(&root_for_read, &path_for_read)?))
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::BAD_REQUEST, format!("Could not read {target_path}: {e}")))?;

    let client = reqwest::Client::builder()
        .user_agent("TalonChess/1.0 (local desktop chess analysis client)")
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut collected: Vec<(i64, String, &'static str)> = Vec::new(); // (start, pgn, source)
    let mut skipped_duplicates = 0usize;
    let mut warnings: Vec<String> = Vec::new();
    let mut sites_read = 0usize;

    // One site being down must not lose the other site's games.
    if let Some(user) = cc_user {
        match fetch_chesscom_games(&client, &user, max_months, max_games, &time_class, tt_only).await {
            Ok((games, warning)) => {
                sites_read += 1;
                warnings.extend(warning);
                for (pgn, url) in games {
                    if saved.insert_if_new(&pgn, &url) {
                        collected.push((utc_start_seconds(&pgn).unwrap_or(0), pgn, "chesscom"));
                    } else {
                        skipped_duplicates += 1;
                    }
                }
            }
            Err(e) => warnings.push(e),
        }
    }
    if let Some(user) = li_user.filter(|_| !tt_only) {
        match fetch_lichess_games(&client, &state.live.account, &user, max_games, &time_class).await {
            Ok(games) => {
                sites_read += 1;
                for pgn in games {
                    if saved.insert_if_new(&pgn, "") {
                        collected.push((utc_start_seconds(&pgn).unwrap_or(0), pgn, "lichess"));
                    } else {
                        skipped_duplicates += 1;
                    }
                }
            }
            Err(e) => warnings.push(e),
        }
    }
    if sites_read == 0 && !warnings.is_empty() {
        return Err((StatusCode::BAD_GATEWAY, warnings.join(" ")));
    }

    // Sort oldest -> newest so latest games appear at the bottom of the DB
    collected.sort_by_key(|(ts, _, _)| *ts);
    let chesscom_added = collected.iter().filter(|(_, _, s)| *s == "chesscom").count();
    let lichess_added = collected.iter().filter(|(_, _, s)| *s == "lichess").count();
    let added = collected.len();

    if added > 0 {
        let root_for_write = state.mywork_dir.clone();
        let path_for_write = target_path.clone();
        let idx_ref = Arc::clone(&state.mywork_index);
        let pgns_to_add: Vec<String> = collected.into_iter().map(|(_, p, _)| p).collect();
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            let _ = mywork::append_pgns_batch(&root_for_write, &path_for_write, &pgns_to_add)?;
            idx_ref.reindex_file(&root_for_write, &path_for_write);
            Ok(())
        })
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    }

    Ok(Json(serde_json::json!({
        "path": target_path,
        "added": added,
        "chesscom_added": chesscom_added,
        "lichess_added": lichess_added,
        "skipped_duplicates": skipped_duplicates,
        "warnings": warnings,
    })))
}

#[derive(Debug, Clone, serde::Serialize, Deserialize)]
struct DesktopSettings {
    #[serde(default)]
    disable_gpu: bool,
    #[serde(default = "default_sf_hash_mb")]
    stockfish_hash_mb: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stockfish_threads: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stockfish_bin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lc0_bin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lc0_weights: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lc0_backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mywork_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    db_dir: Option<String>,
    /// Read by `vast::on_close_action`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cloud_on_close: Option<String>,
    /// Read by `vast::silence_minutes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cloud_silence_minutes: Option<u64>,
}

fn default_sf_hash_mb() -> u32 {
    128
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self {
            disable_gpu: false,
            stockfish_hash_mb: 128,
            stockfish_threads: None,
            stockfish_bin: None,
            lc0_bin: None,
            lc0_weights: None,
            lc0_backend: None,
            mywork_dir: None,
            db_dir: None,
            cloud_on_close: None,
            cloud_silence_minutes: None,
        }
    }
}

fn desktop_settings_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("desktop_settings.json")
}

async fn get_desktop_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<DesktopSettings>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let p = desktop_settings_path(&state.data_dir);
    let settings = std::fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str::<DesktopSettings>(&s).ok())
        .unwrap_or_default();
    Ok(Json(settings))
}

async fn post_desktop_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<DesktopSettings>,
) -> Result<Json<DesktopSettings>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let p = desktop_settings_path(&state.data_dir);
    let mut merged = std::fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str::<DesktopSettings>(&s).ok())
        .unwrap_or_default();
    merged.disable_gpu = req.disable_gpu;
    merged.stockfish_hash_mb = req.stockfish_hash_mb.clamp(16, 4096);
    if req.stockfish_threads.is_some() {
        merged.stockfish_threads = req.stockfish_threads;
    }
    if req.stockfish_bin.is_some() {
        merged.stockfish_bin = req.stockfish_bin;
    }
    if req.lc0_bin.is_some() {
        merged.lc0_bin = req.lc0_bin;
    }
    if req.lc0_weights.is_some() {
        merged.lc0_weights = req.lc0_weights;
    }
    if req.lc0_backend.is_some() {
        merged.lc0_backend = req.lc0_backend;
    }
    if req.mywork_dir.is_some() {
        merged.mywork_dir = req.mywork_dir;
    }
    if req.db_dir.is_some() {
        merged.db_dir = req.db_dir;
    }
    if req.cloud_on_close.is_some() {
        merged.cloud_on_close = req.cloud_on_close;
    }
    if let Some(minutes) = req.cloud_silence_minutes {
        if !vast::SILENCE_CHOICES.contains(&minutes) {
            return Err((StatusCode::BAD_REQUEST, "not one of the choices".to_string()));
        }
        merged.cloud_silence_minutes = Some(minutes);
    }
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let body = serde_json::to_string_pretty(&merged)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    std::fs::write(&p, body)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    // A new cloud limit applies to the box in use too.
    state.vast_tunnel.lock().await.update_signal();
    Ok(Json(merged))
}

#[derive(Debug, Deserialize)]
struct WsQuery {
    token: Option<String>,
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<WsQuery>,
) -> Response {
    if let Err(status) = state.check_auth(&headers, query.token.as_deref()) {
        return status.into_response();
    }
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(socket: WebSocket, state: AppState) {
    let (mut sender, mut receiver) = socket.split();

    // Send initial snapshot immediately on connect.
    let snapshot = BridgeEvent::StatusSnapshot {
        status: state.status().await,
    };
    if let Ok(text) = serde_json::to_string(&snapshot) {
        let _ = sender.send(Message::Text(text.into())).await;
    }
    if let Some(notice) = rentals::notice(&state).await {
        let _ = sender.send(Message::Text(notice.to_string().into())).await;
    }

    let mut rx = state.events.subscribe();

    let send_task = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    if let Ok(text) = serde_json::to_string(&event) {
                        if sender.send(Message::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    warn!(skipped = n, "WebSocket client lagged behind engine stream");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    // Drain incoming messages (keepalive pings / future client commands) until close.
    while let Some(Ok(msg)) = receiver.next().await {
        if matches!(msg, Message::Close(_)) {
            break;
        }
    }

    send_task.abort();
}

// --- Vast.ai Cloud Marketplace & Background SSH Tunnel Routes ---

fn resolve_vast_key(state: &AppState) -> Result<String, (StatusCode, String)> {
    vast::load_api_key(state.vast_api_key.as_deref(), &state.mywork_dir).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "Vast.ai API key not configured. Paste it in the API Key tab.".to_string(),
        )
    })
}

async fn get_vast_config(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, StatusCode> {
    state.check_auth(&headers, None)?;
    let key = vast::load_api_key(state.vast_api_key.as_deref(), &state.mywork_dir);
    let mut t = state.vast_tunnel.lock().await;
    let running = t.is_running();
    let pending_cleanup = t.pending_cleanup_records();
    Ok(Json(serde_json::json!({
        "configured": key.is_some(),
        "masked_key": key.as_deref().map(vast::mask_api_key),
        "default_image": vast::DEFAULT_CLOUD_IMAGE,
        "pending_cleanup": pending_cleanup,
        "on_close": vast::on_close_action(&state.data_dir),
        "silence_minutes": vast::silence_minutes(&state.data_dir),
        "tunnel": {
            "running": running,
            "ssh_host": t.ssh_host,
            "ssh_port": t.ssh_port,
            "instance_id": t.instance_id,
            "local_port": t.local_port,
        }
    })))
}

#[derive(Debug, Deserialize)]
struct OnCloseReq {
    action: vast::EndAction,
}

/// Saves what closing Talon does to the machines it rented.
async fn post_vast_on_close(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<OnCloseReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state.check_auth(&headers, None).map_err(|s| (s, "unauthorized".to_string()))?;
    let failed = |e: String| (StatusCode::INTERNAL_SERVER_ERROR, e);
    let path = desktop_settings_path(&state.data_dir);
    let mut settings = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<DesktopSettings>(&text).map_err(|e| failed(e.to_string()))?,
        Err(_) => DesktopSettings::default(),
    };
    let action = match req.action {
        vast::EndAction::Destroy => "destroy",
        vast::EndAction::Stop => "stop",
    };
    settings.cloud_on_close = Some(action.to_string());
    let body = serde_json::to_string_pretty(&settings).map_err(|e| failed(e.to_string()))?;
    std::fs::write(&path, body).map_err(|e| failed(e.to_string()))?;
    state.vast_tunnel.lock().await.update_signal();
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Debug, Deserialize)]
struct LeaveOnReq {
    leave_on: bool,
}

/// Saves whether one rental stays on when Talon closes.
async fn post_vast_leave_on(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<u64>,
    Json(req): Json<LeaveOnReq>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    state.check_auth(&headers, None)?;
    let mut t = state.vast_tunnel.lock().await;
    let Some(rec) = t.managed.get_mut(&id) else {
        return Err(StatusCode::NOT_FOUND);
    };
    rec.leave_on = Some(req.leave_on);
    t.persist_ledger(&state.data_dir);
    t.update_signal();
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Debug, Deserialize)]
struct SaveVastConfigReq {
    api_key: String,
}

async fn post_vast_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SaveVastConfigReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    vast::save_api_key(&state.mywork_dir, &req.api_key)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let trimmed = req.api_key.trim();
    Ok(Json(serde_json::json!({
        "ok": true,
        "configured": !trimmed.is_empty(),
        "masked_key": if trimmed.is_empty() { None } else { Some(vast::mask_api_key(trimmed)) },
    })))
}

async fn post_vast_offers(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(params): Json<vast::OfferSearchParams>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let key = resolve_vast_key(&state)?;
    let offers = vast::search_offers(&key, &params)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(serde_json::json!({ "offers": offers })))
}

async fn get_vast_instances(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let key = resolve_vast_key(&state)?;
    let instances = vast::list_instances(&key)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    rentals::catch_up(&state, vast::VAST_API_BASE, &key, &instances).await;
    let found = rentals::notice(&state).await;
    let mut t = state.vast_tunnel.lock().await;
    let running = t.is_running();
    let last_error = t.last_error_string();
    let pending_cleanup = t.pending_cleanup_records();
    Ok(Json(serde_json::json!({
        "instances": instances,
        "pending_cleanup": pending_cleanup,
        "ended": t.ended,
        "rentals": found,
        "left_on": t.managed.values().filter(|r| r.leave_on == Some(true)).map(|r| r.id).collect::<Vec<_>>(),
        "tunnel": {
            "running": running,
            "ssh_host": t.ssh_host,
            "ssh_port": t.ssh_port,
            "instance_id": t.instance_id,
            "local_port": t.local_port,
            "last_error": last_error,
        }
    })))
}

#[derive(Debug, Deserialize)]
struct RentOfferReq {
    offer_id: u64,
    #[serde(default)]
    image: Option<String>,
    #[serde(default)]
    disk_gb: Option<f64>,
    #[serde(default)]
    auto_shutdown_minutes: Option<u64>,
}

async fn post_vast_rent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RentOfferReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let key = resolve_vast_key(&state)?;
    let image = req
        .image
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(vast::DEFAULT_CLOUD_IMAGE);
    // Made before anything is rented, so a problem with it costs nothing.
    let host_key = HostKey::create(&state.data_dir)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let res = vast::rent_offer(
        &key,
        req.offer_id,
        image,
        req.disk_gb.unwrap_or(8.0),
        req.auto_shutdown_minutes.unwrap_or(60),
        &host_key,
        vast::on_close_action(&state.data_dir),
    )
    .await
    .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;

    // Track rented instance in persistent ledger for auto-destroy on timeout or app exit.
    if let Some(cid) = res.get("new_contract").and_then(|v| v.as_u64()) {
        if let Err(err) = host_key.save(&state.data_dir, cid) {
            warn!(instance_id = cid, error = %err, "Could not save the key of a new rental");
        }
        let mins = req.auto_shutdown_minutes.unwrap_or(60).clamp(5, 360);
        let deadline = Utc::now() + chrono::Duration::minutes(mins as i64);
        {
            let mut t = state.vast_tunnel.lock().await;
            t.register_rented(cid, Some(deadline), &state.data_dir);
        }
        spawn_instance_timer(state.clone(), cid);
    }
    Ok(Json(res))
}

/// Spawn a single idempotent local safety-timer task for a managed Vast.ai instance.
/// Used both on rent/start/timer-enable AND during startup reconciliation for recovered instances.
pub(crate) fn spawn_instance_timer(state: AppState, cid: u64) {
    spawn_instance_timer_with_config(
        state,
        cid,
        None,
        std::time::Duration::from_secs(15),
        std::time::Duration::from_secs(45),
        vast::DestroyRetryConfig::default(),
    );
}

pub(crate) fn spawn_instance_timer_with_config(
    state_bg: AppState,
    cid: u64,
    api_base_override: Option<String>,
    poll_interval: std::time::Duration,
    retry_backoff: std::time::Duration,
    retry_cfg: vast::DestroyRetryConfig,
) {
    tokio::spawn(async move {
        {
            let mut t = state_bg.vast_tunnel.lock().await;
            if !t.active_timers.insert(cid) {
                return; // Timer task already monitoring this instance
            }
        }
        loop {
            tokio::time::sleep(poll_interval).await;
            let action = {
                let chosen = vast::on_close_action(&state_bg.data_dir);
                let mut t = state_bg.vast_tunnel.lock().await;
                let Some(rec) = t.managed.get(&cid) else {
                    t.active_timers.remove(&cid);
                    break; // Confirmed destroyed or no longer tracked
                };
                match rec.due(Utc::now(), chosen) {
                    Some(action) if t.in_flight_ops.insert(cid) => action,
                    _ => continue,
                }
            };
            let base = api_base_override.as_deref();
            match rentals::end(&state_bg, base, cid, action, retry_cfg).await {
                Ok(()) => {
                    state_bg.vast_tunnel.lock().await.active_timers.remove(&cid);
                    break;
                }
                Err(err) => {
                    let _ = state_bg.events.send(BridgeEvent::Error {
                        engine: None,
                        message: format!("Cloud rental #{cid} could not be ended yet: {err}"),
                    });
                    tokio::time::sleep(retry_backoff).await;
                }
            }
        }
    });
}

#[derive(Debug, Deserialize)]
struct VastInstanceTimerReq {
    #[serde(default)]
    extend_minutes: Option<u64>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    minutes: Option<u64>,
}

async fn post_vast_instance_timer(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<u64>,
    Json(req): Json<VastInstanceTimerReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let (deadline, mode, need_timer) = {
        let mut t = state.vast_tunnel.lock().await;
        if t.in_flight_ops.contains(&id) {
            return Err((
                StatusCode::CONFLICT,
                format!(
                    "A provider lifecycle operation (destroy/stop) is already in progress for instance #{id}; timer change cannot prevent it."
                ),
            ));
        }
        let Some(rec) = t.managed.get_mut(&id) else {
            return Ok(Json(serde_json::json!({ "ok": true, "managed": false })));
        };
        if rec.pending_destroy {
            return Err((
                StatusCode::CONFLICT,
                format!(
                    "Instance #{id} is already queued for destruction cleanup; timer change cannot cancel pending destruction."
                ),
            ));
        }
        rec.pending_stop = false;
        rec.leave_on.get_or_insert(false);
        let now = Utc::now();
        if req.enabled == Some(false) {
            rec.mode = vast::ManagedMode::Manual;
            rec.deadline = None;
        } else if let Some(add_mins) = req.extend_minutes {
            let base = rec.deadline.map(|d| d.max(now)).unwrap_or(now);
            let next = base + chrono::Duration::minutes(add_mins.clamp(1, 720) as i64);
            rec.mode = vast::ManagedMode::Auto;
            rec.deadline = Some(next);
        } else if req.enabled == Some(true) || req.minutes.is_some() {
            let mins = req.minutes.unwrap_or(60).clamp(5, 720);
            rec.mode = vast::ManagedMode::Auto;
            rec.deadline = Some(now + chrono::Duration::minutes(mins as i64));
        }
        rec.updated_at = now;
        let deadline = rec.deadline;
        let mode = rec.mode;
        let need_timer = mode == vast::ManagedMode::Auto && deadline.is_some();
        t.persist_ledger(&state.data_dir);
        t.update_signal();
        (deadline, mode, need_timer)
    };
    if need_timer {
        spawn_instance_timer(state.clone(), id);
    }
    Ok(Json(serde_json::json!({
        "ok": true,
        "managed": true,
        "mode": mode,
        "deadline": deadline
    })))
}

async fn post_vast_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<u64>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let key = resolve_vast_key(&state)?;
    let res = vast::set_instance_state(&key, id, "running")
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    let should_monitor = {
        let mut t = state.vast_tunnel.lock().await;
        t.mark_started(id, 60, &state.data_dir);
        t.managed
            .get(&id)
            .map(|r| r.mode == vast::ManagedMode::Auto && r.deadline.is_some())
            .unwrap_or(false)
    };
    if should_monitor {
        spawn_instance_timer(state.clone(), id);
    }
    Ok(Json(res))
}

async fn post_vast_stop(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<u64>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let key = resolve_vast_key(&state)?;
    {
        let mut t = state.vast_tunnel.lock().await;
        if !t.in_flight_ops.insert(id) {
            return Err((
                StatusCode::CONFLICT,
                format!("A lifecycle operation is already in progress for instance #{id}"),
            ));
        }
        if t.instance_id == Some(id) {
            t.disconnect().await;
        }
    }
    let res = vast::set_instance_state(&key, id, "stopped").await;
    let mut t = state.vast_tunnel.lock().await;
    t.in_flight_ops.remove(&id);
    match res {
        Ok(val) => {
            // Mark intentionally stopped/saved so timer expiry & app exit never destroy it!
            t.mark_stopped_saved(id, &state.data_dir);
            Ok(Json(val))
        }
        Err(e) => Err((StatusCode::BAD_GATEWAY, e.to_string())),
    }
}

async fn delete_vast_instance(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<u64>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let key = resolve_vast_key(&state)?;
    {
        let mut t = state.vast_tunnel.lock().await;
        if !t.in_flight_ops.insert(id) {
            return Err((
                StatusCode::CONFLICT,
                format!("Destroy or stop is already in progress for instance #{id}"),
            ));
        }
    }

    // Confirm destruction with provider BEFORE removing from managed tracking!
    let outcome = vast::destroy_instance(&key, id).await;
    let mut t = state.vast_tunnel.lock().await;
    t.in_flight_ops.remove(&id);
    match outcome {
        Ok(vast::DestroyOutcome::Destroyed(val)) => {
            t.confirm_destroyed(id, &state.data_dir);
            if t.instance_id == Some(id) {
                t.disconnect().await;
            }
            Ok(Json(val))
        }
        Ok(vast::DestroyOutcome::AlreadyAbsent) => {
            t.confirm_destroyed(id, &state.data_dir);
            if t.instance_id == Some(id) {
                t.disconnect().await;
            }
            Ok(Json(serde_json::json!({ "ok": true, "already_absent": true })))
        }
        Err(err) => {
            // Retain tracking & persist pending cleanup so billing risk is never silently forgotten!
            if t.managed.contains_key(&id) || t.instance_id == Some(id) {
                t.mark_destroy_failed(id, err.to_string(), &state.data_dir);
            }
            Err((StatusCode::BAD_GATEWAY, err.to_string()))
        }
    }
}

#[derive(Debug, Deserialize)]
struct TunnelConnectReq {
    ssh_host: String,
    ssh_port: u16,
    #[serde(default)]
    instance_id: Option<u64>,
    #[serde(default)]
    local_port: Option<u16>,
}

async fn post_vast_tunnel_connect(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<TunnelConnectReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let local_port = req.local_port.unwrap_or(8788);
    let mut t = state.vast_tunnel.lock().await;
    if let Some(id) = req.instance_id {
        if t.in_flight_ops.contains(&id) {
            return Err((StatusCode::CONFLICT, "This box is being stopped or destroyed.".into()));
        }
        // Talon rented it before boxes had their own key.
        if t.managed.contains_key(&id) && host_keys::known(&state.data_dir, id) == Known::Missing {
            return Err((StatusCode::CONFLICT, host_keys::NO_KEY.into()));
        }
    }
    t.connect(req.ssh_host.clone(), req.ssh_port, req.instance_id, local_port, &state.data_dir)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let key = vast::load_api_key(state.vast_api_key.as_deref(), &state.mywork_dir);
    crate::tunnel_watch::start(&t, state.vast_tunnel.clone(), key);
    Ok(Json(serde_json::json!({
        "ok": true,
        "local_url": format!("http://127.0.0.1:{local_port}"),
        "ssh_host": req.ssh_host,
        "ssh_port": req.ssh_port,
        "instance_id": req.instance_id,
    })))
}

async fn post_vast_tunnel_disconnect(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, StatusCode> {
    state.check_auth(&headers, None)?;
    let mut t = state.vast_tunnel.lock().await;
    // Nothing keeps it on from here, so the page says what will happen.
    let guarded = *t.guarded.lock().unwrap_or_else(|e| e.into_inner()) == Some(true);
    let signal = *t.signal.borrow();
    let ends = guarded && matches!(signal.order, crate::box_guard::Order::End(_));
    t.disconnect().await;
    Ok(Json(serde_json::json!({
        "ok": true,
        "ends_after_minutes": ends.then_some(signal.silence.as_secs() / 60),
    })))
}

async fn get_vast_tunnel_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, StatusCode> {
    state.check_auth(&headers, None)?;
    let mut t = state.vast_tunnel.lock().await;
    let running = t.is_running();
    let last_error = t.last_error_string();
    Ok(Json(serde_json::json!({
        "running": running,
        "ssh_host": t.ssh_host,
        "ssh_port": t.ssh_port,
        "instance_id": t.instance_id,
        "local_port": t.local_port,
        "last_error": last_error,
        "notice": t.notice,
        "rented": t.instance_id.is_some_and(|id| t.managed.contains_key(&id)),
        "guarded": *t.guarded.lock().unwrap_or_else(|e| e.into_inner()),
    })))
}

// --- Phase 3A: Integrated ChessBase & PGN Migration / First-Run Onboarding Routes ---

async fn get_import_suggestions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, StatusCode> {
    state.check_auth(&headers, None)?;
    let suggestions = chess_cloud_db::suggest_chessbase_dirs();
    // PGN files are added to the reference in use, and never to the samples.
    let current = state.current_db().filter(|db| !is_starter(&state, db));
    let ref_dir = current.map_or_else(|| state.data_dir.join("db"), |db| db.dir.clone());
    Ok(Json(serde_json::json!({
        "suggestions": suggestions,
        "default_ref_db_dir": ref_dir.to_string_lossy(),
        "current_mywork_dir": state.mywork_dir.to_string_lossy(),
        "db_attached": state.current_db().is_some(),
    })))
}

#[derive(Debug, Deserialize)]
struct ImportPickReq {
    mode: String, // "cbh_file" | "pgn_files" | "folder"
}

async fn post_import_pick(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ImportPickReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let mode = req.mode;
    let over_talon = state.owner.is_some();
    let paths = tokio::task::spawn_blocking(move || crate::picker::open(&mode, over_talon))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!({ "paths": paths })))
}

#[derive(Debug, Deserialize)]
struct ImportScanReq {
    path: String,
}

async fn post_import_scan(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ImportScanReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let p = PathBuf::from(req.path.trim());
    let items = tokio::task::spawn_blocking(move || chess_cloud_db::discover_chess_databases(&p))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!({ "items": items })))
}

async fn post_import_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<import_jobs::StartImportReq>,
) -> Result<Json<import_jobs::ImportJobSnapshot>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let snap = state
        .import_jobs
        .start_job(
            req,
            state.mywork_dir.clone(),
            state.data_dir.clone(),
            Arc::clone(&state.mywork_index),
            Arc::clone(&state.db),
        )
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(snap))
}

async fn get_import_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<import_jobs::ImportJobSnapshot>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let Some(snap) = state.import_jobs.get_snapshot(&id) else {
        return Err((StatusCode::NOT_FOUND, format!("Import job '{id}' not found")));
    };
    Ok(Json(snap))
}

async fn post_import_job_cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let ok = state.import_jobs.cancel_job(&id);
    Ok(Json(serde_json::json!({ "ok": ok })))
}

#[derive(Debug, Deserialize)]
struct ImportDirReq {
    path: String,
}

async fn post_import_attach_ref_db(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ImportDirReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let dir = PathBuf::from(req.path.trim());
    if !dir.join("meta.json").is_file() {
        return Err((
            StatusCode::BAD_REQUEST,
            format!(
                "No Talon reference database found in '{}' (missing meta.json).",
                dir.display()
            ),
        ));
    }
    let dir_clone = dir.clone();
    let reader = tokio::task::spawn_blocking(move || DbReader::open(&dir_clone))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let total_games = reader.total_games();
    import_jobs::attach(&state.data_dir, &state.db, reader);
    Ok(Json(serde_json::json!({
        "ok": true,
        "path": dir.to_string_lossy(),
        "total_games": total_games,
    })))
}

async fn post_import_open_workspace(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ImportDirReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let dir = PathBuf::from(req.path.trim());
    if !dir.is_dir() {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("Workspace folder does not exist: {}", dir.display()),
        ));
    }
    // Accept either a Talon data dir containing MyWork/ or a direct MyWork PGN folder
    let resolved = if dir.join("MyWork").is_dir() {
        dir.join("MyWork")
    } else {
        dir
    };
    import_jobs::persist_mywork_dir_setting(&state.data_dir, &resolved)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "mywork_dir": resolved.to_string_lossy(),
        "restart_required": true,
    })))
}

// --- UCI Engine Profiles API ---

async fn get_engine_profiles(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;
    let sf_cfg = state.stockfish.config_snapshot().await;
    let lc0_cfg = state.lc0.config_snapshot().await;
    let store = engine_profiles::load_or_seed_store(&state.data_dir, &sf_cfg, &lc0_cfg);
    let host_cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    Ok(Json(serde_json::json!({
        "profiles": store.profiles,
        "active_stockfish_id": store.active_stockfish_id,
        "active_lc0_id": store.active_lc0_id,
        "host_cpus": host_cpus,
    })))
}

#[derive(Debug, Deserialize)]
struct SaveEngineProfileReq {
    #[serde(default)]
    id: String,
    name: String,
    #[serde(default)]
    slot: String,
    binary: String,
    #[serde(default)]
    nnue_path: String,
    #[serde(default = "default_req_hash")]
    hash_mb: u32,
    #[serde(default = "default_req_threads")]
    threads: u32,
    #[serde(default = "default_req_multipv")]
    multipv: u32,
    #[serde(default)]
    backend: String,
    #[serde(default)]
    extra_options: std::collections::HashMap<String, String>,
    #[serde(default)]
    is_default: bool,
}

fn default_req_hash() -> u32 { 128 }
fn default_req_threads() -> u32 { engine_profiles::default_threads() }
fn default_req_multipv() -> u32 { 3 }

async fn post_engine_profile(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SaveEngineProfileReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;

    let binary = req.binary.trim().to_string();
    if binary.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Engine executable path is required".to_string()));
    }
    if !std::path::Path::new(&binary).is_file() {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("Engine executable not found: {binary}"),
        ));
    }
    let nnue_path = req.nnue_path.trim().to_string();
    if !nnue_path.is_empty() && !std::path::Path::new(&nnue_path).is_file() {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("NNUE / weights file not found: {nnue_path}"),
        ));
    }

    let sf_cfg = state.stockfish.config_snapshot().await;
    let lc0_cfg = state.lc0.config_snapshot().await;
    let mut store = engine_profiles::load_or_seed_store(&state.data_dir, &sf_cfg, &lc0_cfg);

    let slot = if req.slot.eq_ignore_ascii_case("lc0") {
        "lc0".to_string()
    } else {
        "stockfish".to_string()
    };
    let name = if req.name.trim().is_empty() {
        std::path::Path::new(&binary)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("UCI Engine")
            .to_string()
    } else {
        req.name.trim().to_string()
    };
    let id = if req.id.trim().is_empty() {
        engine_profiles::generate_profile_id(&name)
    } else {
        req.id.trim().to_string()
    };

    let profile = EngineProfile {
        id: id.clone(),
        name,
        slot,
        binary,
        nnue_path,
        hash_mb: req.hash_mb.clamp(16, 65536),
        threads: req.threads.clamp(1, 512),
        multipv: req.multipv.clamp(1, 10),
        backend: req.backend.trim().to_string(),
        extra_options: req.extra_options,
        is_default: req.is_default || store.profiles.is_empty(),
    };

    if profile.is_default {
        for p in &mut store.profiles {
            p.is_default = false;
        }
    }

    if let Some(existing) = store.profiles.iter_mut().find(|p| p.id == id) {
        *existing = profile.clone();
    } else {
        store.profiles.push(profile.clone());
    }

    engine_profiles::save_store(&state.data_dir, &store)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(serde_json::json!({
        "ok": true,
        "profile": profile,
        "profiles": store.profiles,
        "active_stockfish_id": store.active_stockfish_id,
        "active_lc0_id": store.active_lc0_id,
    })))
}

async fn delete_engine_profile(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;

    let sf_cfg = state.stockfish.config_snapshot().await;
    let lc0_cfg = state.lc0.config_snapshot().await;
    let mut store = engine_profiles::load_or_seed_store(&state.data_dir, &sf_cfg, &lc0_cfg);

    let before = store.profiles.len();
    let was_default = store.profiles.iter().any(|p| p.id == id && p.is_default);
    store.profiles.retain(|p| p.id != id);
    if store.profiles.len() == before {
        return Err((StatusCode::NOT_FOUND, format!("Engine profile '{id}' not found")));
    }
    if was_default {
        if let Some(first) = store.profiles.first_mut() {
            first.is_default = true;
        }
    }
    if store.active_stockfish_id.as_deref() == Some(id.as_str()) {
        store.active_stockfish_id = None;
    }
    if store.active_lc0_id.as_deref() == Some(id.as_str()) {
        store.active_lc0_id = None;
    }

    engine_profiles::save_store(&state.data_dir, &store)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(serde_json::json!({
        "ok": true,
        "profiles": store.profiles,
        "active_stockfish_id": store.active_stockfish_id,
        "active_lc0_id": store.active_lc0_id,
    })))
}

async fn post_engine_profile_default(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;

    let sf_cfg = state.stockfish.config_snapshot().await;
    let lc0_cfg = state.lc0.config_snapshot().await;
    let mut store = engine_profiles::load_or_seed_store(&state.data_dir, &sf_cfg, &lc0_cfg);

    if !store.profiles.iter().any(|p| p.id == id) {
        return Err((StatusCode::NOT_FOUND, format!("Engine profile '{id}' not found")));
    }
    for p in &mut store.profiles {
        p.is_default = p.id == id;
    }
    engine_profiles::save_store(&state.data_dir, &store)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(serde_json::json!({
        "ok": true,
        "profiles": store.profiles,
    })))
}

#[derive(Debug, Default, Deserialize)]
struct LoadEngineProfileReq {
    #[serde(default)]
    start: bool,
}

async fn post_engine_profile_load(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<LoadEngineProfileReq>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .check_auth(&headers, None)
        .map_err(|s| (s, "unauthorized".to_string()))?;

    let sf_cfg = state.stockfish.config_snapshot().await;
    let lc0_cfg = state.lc0.config_snapshot().await;
    let mut store = engine_profiles::load_or_seed_store(&state.data_dir, &sf_cfg, &lc0_cfg);

    let Some(profile) = store.profiles.iter().find(|p| p.id == id).cloned() else {
        return Err((StatusCode::NOT_FOUND, format!("Engine profile '{id}' not found")));
    };
    if !std::path::Path::new(profile.binary.trim()).is_file() {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("Engine executable not found: {}", profile.binary),
        ));
    }

    let launch_cfg = profile
        .to_launch_config()
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let slot_id = profile.normalized_slot();
    let should_start = body.map(|b| b.0.start).unwrap_or(false);

    let (target_eng, was_running) = match slot_id {
        EngineId::Lc0 => (state.lc0.clone(), state.lc0.is_running().await),
        _ => (state.stockfish.clone(), state.stockfish.is_running().await),
    };

    target_eng.reconfigure(launch_cfg).await;

    match slot_id {
        EngineId::Lc0 => {
            *state.alloc_lc0_threads.lock().await = profile.threads.max(1) as u64;
            store.active_lc0_id = Some(profile.id.clone());
        }
        _ => {
            let t = profile.threads.max(1) as u64;
            *state.sf_total_threads.lock().await = t;
            *state.alloc_sf_threads.lock().await = t;
            store.active_stockfish_id = Some(profile.id.clone());
        }
    }

    let _ = engine_profiles::save_store(&state.data_dir, &store);

    if was_running || should_start {
        let pos = state.current_position.lock().await.clone();
        let mpv = profile.multipv.clamp(1, 10);
        let _ = target_eng
            .start_analysis(
                pos.fen.as_deref(),
                &pos.moves,
                mpv,
                pos.depth,
                pos.movetime_ms,
                pos.search_id,
            )
            .await;
    }

    info!(id = %profile.id, name = %profile.name, slot = %profile.slot, "Loaded UCI engine profile");
    let status = state.status().await;
    Ok(Json(serde_json::json!({
        "ok": true,
        "profile": profile,
        "status": status,
        "active_stockfish_id": store.active_stockfish_id,
        "active_lc0_id": store.active_lc0_id,
    })))
}

#[cfg(test)]
pub(crate) mod phase8_tests {
    use super::*;
    use crate::engine::{EngineLaunchConfig, UciEngine};
    use crate::watchdog::SessionWatchdog;
    use chess_cloud_core::{ContemptProfile, ContemptProfileId, EngineId};
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub(crate) fn make_test_state(tmp: &Path) -> AppState {
        let (events, _) = broadcast::channel(32);
        let sf = Arc::new(UciEngine::new_lazy(
            EngineLaunchConfig {
                id: EngineId::Stockfish,
                binary: String::new(),
                args: Vec::new(),
                init_options: Vec::new(),
            },
            events.clone(),
        ));
        let lc0 = Arc::new(UciEngine::new_lazy(
            EngineLaunchConfig {
                id: EngineId::Lc0,
                binary: String::new(),
                args: Vec::new(),
                init_options: Vec::new(),
            },
            events.clone(),
        ));
        let mywork_dir = tmp.join("MyWork");
        let _ = std::fs::create_dir_all(&mywork_dir);
        let wd = SessionWatchdog::new(60, 5, events.clone());
        AppState {
            started_at: Utc::now(),
            stockfish: sf,
            stockfish_b: Arc::new(Mutex::new(None)),
            sf_bin: String::new(),
            sf_total_threads: Arc::new(Mutex::new(1)),
            alloc_sf_threads: Arc::new(Mutex::new(1)),
            alloc_lc0_threads: Arc::new(Mutex::new(1)),
            lc0_is_cpu: true,
            lc0_weights_dir: tmp.join("weights"),
            sf_hash_mb: 64,
            lc0,
            db: Arc::new(std::sync::RwLock::new(None)),
            live: Arc::new(LiveHub::new(tmp)),
            kept: Arc::default(),
            twic: Arc::new(TwicHub::new(tmp)),
            new_to_you: Arc::new(NewHub::new(tmp)),
            play: Arc::new(PlayHub::new(tmp)),
            data_dir: tmp.to_path_buf(),
            mywork_dir,
            mywork_index: Arc::new(mywork::MyWorkIndex::new()),
            import_jobs: Arc::new(import_jobs::ImportJobManager::new()),
            bind_port: 0,
            instance_token: Some("test-token".to_string()),
            owner: None,
            current_position: Arc::new(Mutex::new(CurrentPosition::default())),
            lc0_contempt: Arc::new(Mutex::new(ContemptProfile::preset(
                ContemptProfileId::Objective,
            ))),
            watchdog: wd,
            events,
            auth_token: None,
            vast_instance_id: None,
            vast_api_key: Some("mock-api-key".to_string()),
            vast_tunnel: Arc::new(Mutex::new(vast::TunnelState::default())),
            destroy_vast_on_shutdown: Arc::new(Mutex::new(false)),
        }
    }

    #[tokio::test]
    async fn a_lichess_download_that_breaks_off_saves_nothing() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let game = "[Site \"https://lichess.org/abcdefgh\"]\n\n1. e4 *\n";
        let whole = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{game}", game.len());
        let cut = format!("HTTP/1.1 200 OK\r\nContent-Length: 9000\r\n\r\n{game}");
        let missing = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_string();
        for (reply, wanted) in [(whole, Ok(1)), (cut, Err("interrupted")), (missing, Err("no player"))] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let _ = socket.read(&mut [0; 4096]).await;
                socket.write_all(reply.as_bytes()).await.unwrap();
            });
            let account = LichessAccount::new(&std::env::temp_dir().join("talon_no_account"), &base);
            let got = fetch_lichess_games(&reqwest::Client::new(), &account, "a", 5, "all").await;
            match wanted {
                Ok(n) => assert_eq!(got.map(|games| games.len()), Ok(n)),
                Err(text) => assert!(got.unwrap_err().contains(text)),
            }
        }
    }

    #[tokio::test]
    async fn replace_game_rejects_missing_or_blank_expected_fingerprint() {
        let tmp = std::env::temp_dir().join(format!("talon_p8_replace_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let state = make_test_state(&tmp);

        let pgn_path = state.mywork_dir.join("rep.pgn");
        std::fs::write(
            &pgn_path,
            "[Event \"G0\"]\n[White \"W0\"]\n[Black \"B0\"]\n[Result \"*\"]\n\n1. e4 *\n",
        )
        .unwrap();

        // Missing expected_fingerprint -> MUST return 409 Conflict and leave file untouched
        let res = post_mywork_replace_game(
            State(state.clone()),
            HeaderMap::new(),
            Json(MyWorkReplaceGameReq {
                path: "rep.pgn".to_string(),
                index: 0,
                pgn: "[Event \"Overwrite\"]\n\n1. d4 *\n".to_string(),
                expected_fingerprint: None,
            }),
        )
        .await;
        let (status, msg) = res.unwrap_err();
        assert_eq!(status, StatusCode::CONFLICT, "expected 409 Conflict, got {status}: {msg}");
        assert!(std::fs::read_to_string(&pgn_path).unwrap().contains("1. e4"));

        // Blank expected_fingerprint -> MUST also return 409 Conflict
        let res2 = post_mywork_replace_game(
            State(state),
            HeaderMap::new(),
            Json(MyWorkReplaceGameReq {
                path: "rep.pgn".to_string(),
                index: 0,
                pgn: "[Event \"Overwrite\"]\n\n1. d4 *\n".to_string(),
                expected_fingerprint: Some("   ".to_string()),
            }),
        )
        .await;
        assert_eq!(res2.unwrap_err().0, StatusCode::CONFLICT);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn timer_change_rejects_when_destroy_is_in_flight_or_pending() {
        let tmp = std::env::temp_dir().join(format!("talon_p8_timer_race_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let state = make_test_state(&tmp);

        {
            let mut t = state.vast_tunnel.lock().await;
            t.register_rented(501, Some(Utc::now() + chrono::Duration::minutes(30)), &tmp);
            t.in_flight_ops.insert(501);
        }

        // In-flight destroy -> MUST return 409 Conflict, never ok:true!
        let err = post_vast_instance_timer(
            State(state.clone()),
            HeaderMap::new(),
            AxumPath(501),
            Json(VastInstanceTimerReq {
                extend_minutes: Some(30),
                enabled: None,
                minutes: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::CONFLICT);

        // Clear in_flight_ops but mark pending_destroy -> MUST also return 409 Conflict!
        {
            let mut t = state.vast_tunnel.lock().await;
            t.in_flight_ops.remove(&501);
            t.mark_destroy_failed(501, "prior error".to_string(), &tmp);
        }
        let err2 = post_vast_instance_timer(
            State(state),
            HeaderMap::new(),
            AxumPath(501),
            Json(VastInstanceTimerReq {
                extend_minutes: None,
                enabled: Some(false),
                minutes: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err2.0, StatusCode::CONFLICT);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn closing_stops_or_destroys_rentals_and_keeps_a_record_of_failures() {
        let tmp = std::env::temp_dir().join(format!("talon_close_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let state = make_test_state(&tmp);
        // The provider takes one request at a time, and never answers well for 13.
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let log = calls.clone();
        let provider = Router::new().fallback(move |req: axum::extract::Request| {
            let log = log.clone();
            async move {
                let call = format!("{} {}", req.method(), req.uri().path());
                let mut log = log.lock().await;
                log.push(call.clone());
                if call.contains("13") {
                    (StatusCode::OK, r#"{"success":false,"msg":"try later"}"#)
                } else if log.iter().filter(|c| **c == call).count() == 1 {
                    (StatusCode::TOO_MANY_REQUESTS, "too frequent")
                } else {
                    (StatusCode::OK, r#"{"success":true}"#)
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, provider).await });
        let retry = vast::DestroyRetryConfig {
            max_attempts: 1,
            base_backoff: std::time::Duration::from_millis(10),
            request_timeout: std::time::Duration::from_millis(500),
            rate_limit_wait: std::time::Duration::from_millis(20),
        };

        // Destroying is the default, with or without a time limit.
        {
            let mut t = state.vast_tunnel.lock().await;
            t.register_rented(11, Some(Utc::now() + chrono::Duration::minutes(30)), &tmp);
            t.register_rented(12, None, &tmp);
            t.register_rented(13, None, &tmp);
        }
        rentals::end_all_on_close(&state, Some(&base), retry).await;
        let left = vast::load_lifecycle_ledger(&tmp).instances;
        assert_eq!(left.iter().map(|r| (r.id, r.pending_destroy)).collect::<Vec<_>>(), [(13, true)]);
        assert!(calls.lock().await.iter().all(|c| c.starts_with("DELETE")));

        // Saving the choice keeps the other settings.
        std::fs::write(desktop_settings_path(&tmp), r#"{"disable_gpu":true,"stockfish_hash_mb":64}"#).unwrap();
        let req = OnCloseReq { action: vast::EndAction::Stop };
        post_vast_on_close(State(state.clone()), HeaderMap::new(), Json(req)).await.unwrap();
        let saved = std::fs::read_to_string(desktop_settings_path(&tmp)).unwrap();
        assert!(saved.contains(r#""disable_gpu": true"#) && saved.contains(r#""stockfish_hash_mb": 64"#));

        // The limit is saved by the settings window, keeps the rest, and reaches the box in use.
        let limit = |minutes| DesktopSettings { cloud_silence_minutes: Some(minutes), ..Default::default() };
        let save = |req| post_desktop_settings(State(state.clone()), HeaderMap::new(), Json(req));
        state.vast_tunnel.lock().await.keys_dir = Some(tmp.clone());
        save(limit(10)).await.unwrap();
        save(DesktopSettings::default()).await.unwrap(); // Sent by a page that does not know it.
        assert_eq!(vast::silence_minutes(&tmp), 10);
        assert_eq!(vast::on_close_action(&tmp), vast::EndAction::Stop);
        assert_eq!(state.vast_tunnel.lock().await.signal.borrow().silence.as_secs(), 600);
        assert!(save(limit(0)).await.is_err() && vast::silence_minutes(&tmp) == 10);

        // Now closing stops. The one that failed before is still destroyed, as promised then.
        calls.lock().await.clear();
        state.vast_tunnel.lock().await.register_rented(21, None, &tmp);
        rentals::end_all_on_close(&state, Some(&base), retry).await;
        let mut seen = calls.lock().await.clone();
        seen.sort();
        seen.dedup();
        assert_eq!(seen, ["DELETE /instances/13/", "PUT /instances/21/"]);
        let t = state.vast_tunnel.lock().await;
        assert_eq!(t.managed[&21].mode, vast::ManagedMode::StoppedSaved);
        assert!(!t.managed[&21].pending_stop && t.managed[&13].pending_destroy);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn recovered_future_deadline_auto_instance_expires_via_spawned_timer() {
        let tmp = std::env::temp_dir().join(format!("talon_p8_timer_rec_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let state = make_test_state(&tmp);

        let destroy_calls = Arc::new(AtomicUsize::new(0));
        let dc = destroy_calls.clone();
        let mock_app = Router::new().route(
            "/instances/{id}/",
            delete(move || {
                let dc = dc.clone();
                async move {
                    dc.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, r#"{"success":true}"#)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        // Simulate a recovered Auto instance whose deadline is 120ms in the future
        {
            let mut t = state.vast_tunnel.lock().await;
            t.register_rented(
                888,
                Some(Utc::now() + chrono::Duration::milliseconds(120)),
                &tmp,
            );
        }

        // Spawn recovered timer twice to verify idempotency (active_timers deduplication)
        let retry_cfg = vast::DestroyRetryConfig {
            max_attempts: 2,
            base_backoff: std::time::Duration::from_millis(20),
            request_timeout: std::time::Duration::from_millis(500),
            rate_limit_wait: std::time::Duration::from_millis(50),
        };
        for _ in 0..2 {
            spawn_instance_timer_with_config(
                state.clone(),
                888,
                Some(format!("http://{addr}")),
                std::time::Duration::from_millis(30),
                std::time::Duration::from_millis(50),
                retry_cfg,
            );
        }

        // Wait up to 2s for timer to fire and destroy instance 888
        let mut destroyed = false;
        for _ in 0..60 {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            let t = state.vast_tunnel.lock().await;
            if !t.managed.contains_key(&888) {
                destroyed = true;
                break;
            }
        }
        assert!(destroyed, "recovered future-deadline Auto instance was never destroyed by timer");
        assert_eq!(destroy_calls.load(Ordering::SeqCst), 1, "expected exactly 1 destroy call");
        assert!(!state.vast_tunnel.lock().await.active_timers.contains(&888));

        srv.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
