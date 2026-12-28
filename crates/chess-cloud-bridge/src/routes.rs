use crate::engine::UciEngine;
use crate::watchdog::SessionWatchdog;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{Query, State, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chess_cloud_core::{
    AnalyzeRequest, BridgeEvent, BridgeStatus, ContemptProfile, ContemptProfileId, EngineId,
    ExtendSessionRequest, SessionTimerRequest, ShutdownRequest, UpdateContemptRequest,
};
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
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
    pub lc0: Arc<UciEngine>,
    pub current_position: Arc<Mutex<CurrentPosition>>,
    pub lc0_contempt: Arc<Mutex<ContemptProfile>>,
    pub watchdog: SessionWatchdog,
    pub events: broadcast::Sender<BridgeEvent>,
    pub auth_token: Option<String>,
    pub vast_instance_id: Option<u64>,
    pub vast_api_key: Option<String>,
    pub destroy_vast_on_shutdown: Arc<Mutex<bool>>,
}

#[derive(Debug, Default, Clone)]
pub struct CurrentPosition {
    pub fen: Option<String>,
    pub moves: Vec<String>,
    pub multipv: u32,
    pub depth: Option<u32>,
    pub movetime_ms: Option<u64>,
}

impl AppState {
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

    fn check_auth(&self, headers: &HeaderMap, query_token: Option<&str>) -> Result<(), StatusCode> {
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
}

pub fn router(state: AppState, web_dir: Option<PathBuf>) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    let mut app = Router::new()
        .route("/health", get(health))
        .route("/status", get(get_status))
        .route("/profiles", get(get_profiles))
        .route("/analyze", post(post_analyze))
        .route("/stop", post(post_stop))
        .route("/lc0/contempt", post(post_lc0_contempt))
        .route("/session/extend", post(post_session_extend))
        .route("/session/timer", post(post_session_timer))
        .route("/shutdown", post(post_shutdown))
        .route("/ws", get(ws_handler))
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
    let engines = req
        .engines
        .unwrap_or_else(|| vec![EngineId::Stockfish, EngineId::Lc0]);

    {
        let mut pos = state.current_position.lock().await;
        pos.fen = req.fen.clone();
        pos.moves = req.moves.clone();
        pos.multipv = multipv;
        pos.depth = req.depth;
        pos.movetime_ms = req.movetime_ms;
    }

    if engines.contains(&EngineId::Stockfish) {
        state
            .stockfish
            .start_analysis(
                req.fen.as_deref(),
                &req.moves,
                multipv,
                req.depth,
                req.movetime_ms,
            )
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    } else {
        let _ = state.stockfish.stop().await;
    }

    if engines.contains(&EngineId::Lc0) {
        state
            .lc0
            .start_analysis(
                req.fen.as_deref(),
                &req.moves,
                multipv,
                req.depth,
                req.movetime_ms,
            )
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    } else {
        let _ = state.lc0.stop().await;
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
    Ok(Json(state.status().await))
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
