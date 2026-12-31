use anyhow::{anyhow, Result};
use chess_cloud_core::EngineId;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::engine::EngineLaunchConfig;

fn default_slot() -> String {
    "stockfish".to_string()
}
fn default_hash_mb() -> u32 {
    128
}
/// Half of the processors, so that the PC stays pleasant to use while an engine runs.
pub fn default_threads() -> u32 {
    let processors = std::thread::available_parallelism().map_or(4, |n| n.get());
    (processors / 2).clamp(1, 8) as u32
}
fn default_multipv() -> u32 {
    3
}

/// A saved UCI engine profile (ChessBase-style Create UCI Engine / Engine Profiles).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineProfile {
    pub id: String,
    pub name: String,
    /// Target engine slot: `"stockfish"` (standard UCI engine) or `"lc0"` (neural net / contempt engine).
    #[serde(default = "default_slot")]
    pub slot: String,
    pub binary: String,
    /// Optional path to NNUE (`EvalFile`) for standard UCI engines or Weights (`WeightsFile`) for Lc0.
    #[serde(default)]
    pub nnue_path: String,
    #[serde(default = "default_hash_mb")]
    pub hash_mb: u32,
    #[serde(default = "default_threads")]
    pub threads: u32,
    #[serde(default = "default_multipv")]
    pub multipv: u32,
    /// Optional Lc0 backend (e.g., `cuda-auto`, `onnx-dml`, `blas`, `eigen`).
    #[serde(default)]
    pub backend: String,
    /// Optional extra UCI `setoption` key/value pairs.
    #[serde(default)]
    pub extra_options: HashMap<String, String>,
    #[serde(default)]
    pub is_default: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EngineProfilesStore {
    #[serde(default)]
    pub profiles: Vec<EngineProfile>,
    #[serde(default)]
    pub active_stockfish_id: Option<String>,
    #[serde(default)]
    pub active_lc0_id: Option<String>,
}

pub fn profiles_path(data_dir: &Path) -> PathBuf {
    data_dir.join("engine_profiles.json")
}

pub fn generate_profile_id(name: &str) -> String {
    let slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    let prefix = if slug.is_empty() { "engine" } else { slug };
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{prefix}-{ms:x}")
}

fn extract_option(opts: &[(String, String)], key: &str) -> Option<String> {
    opts.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.clone())
}

fn pretty_name_from_binary(binary: &str, fallback: &str) -> String {
    Path::new(binary)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

/// Load `engine_profiles.json`, seeding default profiles from the active auto-detected
/// Stockfish / Lc0 configurations on first run (without hardcoding any machine-specific paths).
pub fn load_or_seed_store(
    data_dir: &Path,
    sf_cfg: &EngineLaunchConfig,
    lc0_cfg: &EngineLaunchConfig,
) -> EngineProfilesStore {
    let path = profiles_path(data_dir);
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Ok(store) = serde_json::from_str::<EngineProfilesStore>(&raw) {
            return store;
        }
    }

    let mut store = EngineProfilesStore::default();
    if !sf_cfg.binary.trim().is_empty() {
        let threads = extract_option(&sf_cfg.init_options, "Threads")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or_else(default_threads);
        let hash_mb = extract_option(&sf_cfg.init_options, "Hash")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or_else(default_hash_mb);
        let multipv = extract_option(&sf_cfg.init_options, "MultiPV")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(3);
        let nnue_path = extract_option(&sf_cfg.init_options, "EvalFile").unwrap_or_default();
        let name = pretty_name_from_binary(&sf_cfg.binary, "Stockfish");
        store.profiles.push(EngineProfile {
            id: "default-stockfish".to_string(),
            name,
            slot: "stockfish".to_string(),
            binary: sf_cfg.binary.clone(),
            nnue_path,
            hash_mb,
            threads,
            multipv,
            backend: String::new(),
            extra_options: HashMap::new(),
            is_default: true,
        });
        store.active_stockfish_id = Some("default-stockfish".to_string());
    }

    if !lc0_cfg.binary.trim().is_empty() {
        let threads = extract_option(&lc0_cfg.init_options, "Threads")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(2);
        let multipv = extract_option(&lc0_cfg.init_options, "MultiPV")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(3);
        let nnue_path = extract_option(&lc0_cfg.init_options, "WeightsFile").unwrap_or_default();
        let backend = extract_option(&lc0_cfg.init_options, "Backend").unwrap_or_default();
        let name = pretty_name_from_binary(&lc0_cfg.binary, "Lc0");
        let is_default = store.profiles.is_empty();
        store.profiles.push(EngineProfile {
            id: "default-lc0".to_string(),
            name,
            slot: "lc0".to_string(),
            binary: lc0_cfg.binary.clone(),
            nnue_path,
            hash_mb: 128,
            threads,
            multipv,
            backend,
            extra_options: HashMap::new(),
            is_default,
        });
        store.active_lc0_id = Some("default-lc0".to_string());
    }

    store
}

pub fn save_store(data_dir: &Path, store: &EngineProfilesStore) -> Result<()> {
    let path = profiles_path(data_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_string_pretty(store)?;
    std::fs::write(&path, body)?;
    Ok(())
}

impl EngineProfile {
    pub fn normalized_slot(&self) -> EngineId {
        if self.slot.eq_ignore_ascii_case("lc0") {
            EngineId::Lc0
        } else {
            EngineId::Stockfish
        }
    }

    /// Build an `EngineLaunchConfig` from this profile.
    pub fn to_launch_config(&self) -> Result<EngineLaunchConfig> {
        let binary = self.binary.trim().to_string();
        if binary.is_empty() {
            return Err(anyhow!("Engine executable path is required"));
        }
        let id = self.normalized_slot();
        let threads = self.threads.clamp(1, 512);
        let hash_mb = self.hash_mb.clamp(16, 65536);
        let multipv = self.multipv.clamp(1, 10);

        let mut init_options: Vec<(String, String)> = Vec::new();
        if id == EngineId::Lc0 {
            if !self.nnue_path.trim().is_empty() {
                init_options.push(("WeightsFile".to_string(), self.nnue_path.trim().to_string()));
            }
            if !self.backend.trim().is_empty() {
                init_options.push(("Backend".to_string(), self.backend.trim().to_string()));
            }
            init_options.push(("Threads".to_string(), threads.to_string()));
            init_options.push(("MultiPV".to_string(), multipv.to_string()));
            init_options.push(("UCI_ShowWDL".to_string(), "true".to_string()));
        } else {
            init_options.push(("Threads".to_string(), threads.to_string()));
            init_options.push(("Hash".to_string(), hash_mb.to_string()));
            init_options.push(("MultiPV".to_string(), multipv.to_string()));
            init_options.push(("UCI_ShowWDL".to_string(), "true".to_string()));
            if !self.nnue_path.trim().is_empty() {
                init_options.push(("EvalFile".to_string(), self.nnue_path.trim().to_string()));
            }
        }

        for (k, v) in &self.extra_options {
            let key = k.trim();
            if !key.is_empty() {
                init_options.push((key.to_string(), v.trim().to_string()));
            }
        }

        Ok(EngineLaunchConfig {
            id,
            binary,
            args: vec![],
            init_options,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "talon_engine_profiles_{name}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn profile_to_launch_config_includes_nnue_hash_threads() {
        let p = EngineProfile {
            id: "sf-custom".to_string(),
            name: "Stockfish Custom".to_string(),
            slot: "stockfish".to_string(),
            binary: "C:\\Engines\\stockfish.exe".to_string(),
            nnue_path: "C:\\Engines\\nn-test.nnue".to_string(),
            hash_mb: 512,
            threads: 6,
            multipv: 4,
            backend: String::new(),
            extra_options: HashMap::new(),
            is_default: true,
        };
        let cfg = p.to_launch_config().unwrap();
        assert_eq!(cfg.id, EngineId::Stockfish);
        assert_eq!(cfg.binary, "C:\\Engines\\stockfish.exe");
        assert!(cfg.init_options.contains(&("Hash".to_string(), "512".to_string())));
        assert!(cfg.init_options.contains(&("Threads".to_string(), "6".to_string())));
        assert!(cfg.init_options.contains(&("MultiPV".to_string(), "4".to_string())));
        assert!(cfg.init_options.contains(&("EvalFile".to_string(), "C:\\Engines\\nn-test.nnue".to_string())));
    }

    #[test]
    fn save_and_load_engine_profiles_roundtrip() {
        let dir = temp_dir("roundtrip");
        let empty_sf = EngineLaunchConfig {
            id: EngineId::Stockfish,
            binary: String::new(),
            args: vec![],
            init_options: vec![],
        };
        let empty_lc0 = EngineLaunchConfig {
            id: EngineId::Lc0,
            binary: String::new(),
            args: vec![],
            init_options: vec![],
        };
        let mut store = load_or_seed_store(&dir, &empty_sf, &empty_lc0);
        assert!(store.profiles.is_empty());

        store.profiles.push(EngineProfile {
            id: "my-sf".to_string(),
            name: "My Stockfish".to_string(),
            slot: "stockfish".to_string(),
            binary: "sf.exe".to_string(),
            nnue_path: "net.nnue".to_string(),
            hash_mb: 256,
            threads: 4,
            multipv: 3,
            backend: String::new(),
            extra_options: HashMap::new(),
            is_default: true,
        });
        save_store(&dir, &store).unwrap();

        let reloaded = load_or_seed_store(&dir, &empty_sf, &empty_lc0);
        assert_eq!(reloaded.profiles.len(), 1);
        assert_eq!(reloaded.profiles[0].name, "My Stockfish");
        assert_eq!(reloaded.profiles[0].hash_mb, 256);
        assert_eq!(reloaded.profiles[0].nnue_path, "net.nnue");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
