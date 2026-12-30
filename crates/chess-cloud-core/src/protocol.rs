use crate::contempt::{ContemptMode, ContemptProfile, ContemptProfileId};
use crate::uci::EngineInfo;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineId {
    Stockfish,
    #[serde(rename = "stockfish_b")]
    StockfishB,
    Lc0,
}

impl fmt::Display for EngineId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineId::Stockfish => f.write_str("stockfish"),
            EngineId::StockfishB => f.write_str("stockfish_b"),
            EngineId::Lc0 => f.write_str("lc0"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineState {
    pub id: EngineId,
    pub name: String,
    pub available: bool,
    pub running: bool,
    pub multipv: u32,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionTimerStatus {
    /// Whether auto-shutdown is currently armed.
    pub enabled: bool,
    /// When the instance will automatically shut down (if enabled).
    pub expires_at: Option<DateTime<Utc>>,
    /// Seconds remaining until shutdown (if enabled).
    pub remaining_seconds: Option<i64>,
    /// Warning lead time in seconds (default 300 = 5 minutes).
    pub warning_lead_seconds: u64,
    /// True once remaining_seconds <= warning_lead_seconds.
    pub warning_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeStatus {
    pub version: String,
    pub started_at: DateTime<Utc>,
    pub current_fen: Option<String>,
    pub current_moves: Vec<String>,
    pub stockfish: EngineState,
    pub lc0: EngineState,
    pub lc0_contempt: ContemptProfile,
    pub session_timer: SessionTimerStatus,
    pub vast_instance_id: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalyzeRequest {
    /// FEN string, or `"startpos"` (default if omitted).
    pub fen: Option<String>,
    /// Optional UCI moves applied after `fen` / `startpos`.
    #[serde(default)]
    pub moves: Vec<String>,
    /// Number of principal variations to compute (default 3).
    pub multipv: Option<u32>,
    /// Optional per-engine MultiPV override for Stockfish.
    #[serde(default)]
    pub stockfish_multipv: Option<u32>,
    /// Optional per-engine MultiPV override for Lc0.
    #[serde(default)]
    pub lc0_multipv: Option<u32>,
    /// Optional depth limit (None = infinite until stopped).
    pub depth: Option<u32>,
    /// Optional time limit in milliseconds (None = infinite until stopped).
    pub movetime_ms: Option<u64>,
    /// Which engines to run (defaults to both Stockfish and Lc0).
    pub engines: Option<Vec<EngineId>>,
    /// Optional client-assigned monotonic search generation ID for filtering stale UCI output.
    #[serde(default)]
    pub search_id: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateContemptRequest {
    /// Select a built-in preset (e.g. `white-prep`, `objective`, `must-win-white`).
    pub preset: Option<ContemptProfileId>,
    /// Optional field-level overrides (sets profile id to `custom` if any override is given).
    pub contempt_mode: Option<ContemptMode>,
    pub wdl_calibration_elo: Option<i32>,
    pub contempt: Option<i32>,
    pub wdl_eval_objectivity: Option<f64>,
    pub draw_score: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtendSessionRequest {
    /// Minutes to add to the current auto-shutdown deadline (default 60).
    pub minutes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionTimerRequest {
    /// Enable or disable the auto-shutdown timer.
    pub enabled: bool,
    /// When enabling, optional duration in minutes from now (default 60).
    pub minutes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShutdownRequest {
    /// Also call Vast.ai API to destroy the instance if VAST_API_KEY + instance id are configured.
    #[serde(default = "default_true")]
    pub destroy_vast_instance: bool,
}

fn default_true() -> bool {
    true
}

/// Real-time events broadcast over `GET /ws` to the CLI and Phase 2 Web UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum BridgeEvent {
    StatusSnapshot {
        status: BridgeStatus,
    },
    EngineInfo {
        engine: EngineId,
        info: EngineInfo,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        search_id: Option<u64>,
    },
    BestMove {
        engine: EngineId,
        bestmove: String,
        ponder: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        search_id: Option<u64>,
    },
    ContemptUpdated {
        profile: ContemptProfile,
    },
    SessionWarning {
        remaining_seconds: i64,
        expires_at: DateTime<Utc>,
        message: String,
    },
    SessionExtended {
        timer: SessionTimerStatus,
    },
    ShuttingDown {
        reason: String,
    },
    Error {
        engine: Option<EngineId>,
        message: String,
    },
}
