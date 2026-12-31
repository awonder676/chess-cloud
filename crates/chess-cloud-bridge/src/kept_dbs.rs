//! Reference databases that a newer one has replaced. They stay on disk, open like any other
//! database, and can become the reference again.
//!
//! Every database folder holds its own games and position index. The keys in an index depend only
//! on the chess position, so changing the reference opens other files and rewrites nothing.
use anyhow::Result;
use chess_cloud_db::{DbMeta, DbReader};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const LIST: &str = "reference_databases.json";
/// Folder that imports use unless the user picks another.
const DEFAULT: &str = "db";
/// Folder for TWIC games that the user keeps apart from the reference.
pub const TWIC: &str = "TWIC";

#[derive(Debug, Clone, Serialize)]
pub struct KeptDb {
    /// A database that newer weeks are added to, not a replaced reference.
    pub twic: bool,
    /// Game ids of this database have it in their upper half, so they never mix with others.
    pub key: u32,
    pub name: String,
    pub path: String,
    pub games: u64,
}

#[derive(Default)]
pub struct KeptDbs {
    /// The one opened last. Nothing is opened until the user does.
    open: Mutex<Option<(u32, Arc<DbReader>)>>,
}

fn full(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Stays the same for a folder. 20 bits, because a page counts exactly only up to 2^53.
pub fn key_of(path: &Path) -> u32 {
    let name = full(path).to_string_lossy().to_lowercase();
    let hash = name.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193));
    ((hash ^ (hash >> 20)) & 0xF_FFFF).max(1)
}

/// "Megabase" for a database built from Megabase.cbh.
fn name_of(meta: &DbMeta, dir: &Path) -> String {
    if dir.file_name().is_some_and(|n| n == TWIC) {
        return TWIC.into();
    }
    let source = meta.sources.first().map(|s| s.replace('\\', "/"));
    let stem = source.as_deref().and_then(|s| Path::new(s).file_stem()).or(dir.file_name());
    stem.map_or("Reference".into(), |s| s.to_string_lossy().into_owned())
}

fn remembered(data_dir: &Path) -> Vec<PathBuf> {
    let text = std::fs::read_to_string(data_dir.join(LIST)).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_default()
}

/// Called with the reference that is about to be replaced.
pub fn remember(data_dir: &Path, dir: &Path) -> Result<()> {
    let mut list = remembered(data_dir);
    if !list.iter().any(|p| full(p) == full(dir)) {
        list.push(full(dir));
        std::fs::write(data_dir.join(LIST), serde_json::to_string_pretty(&list)?)?;
    }
    Ok(())
}

/// Every replaced reference that is still there. Also finds those that earlier versions left
/// behind next to the new one without showing them.
pub fn list(data_dir: &Path, current: Option<&Path>, sample: &Path) -> Vec<KeptDb> {
    let mut dirs = remembered(data_dir);
    let mut beside: Vec<PathBuf> = std::fs::read_dir(data_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name == DEFAULT || name == TWIC || name.starts_with(&format!("{DEFAULT} (imported "))
        })
        .map(|e| e.path())
        .collect();
    beside.sort();
    dirs.extend(beside);
    let mut seen: Vec<PathBuf> = current.map(full).into_iter().chain([full(sample)]).collect();
    let mut out = Vec::new();
    for dir in dirs {
        let dir = full(&dir);
        if seen.contains(&dir) {
            continue;
        }
        let meta = std::fs::read(dir.join("meta.json")).ok();
        let Some(meta) = meta.and_then(|b| serde_json::from_slice::<DbMeta>(&b).ok()) else {
            continue;
        };
        let path = dir.to_string_lossy();
        out.push(KeptDb {
            twic: dir.file_name().is_some_and(|n| n == TWIC),
            key: key_of(&dir),
            name: name_of(&meta, &dir),
            path: path.strip_prefix(r"\\?\").unwrap_or(&path).to_string(),
            games: meta.total_games,
        });
        seen.push(dir);
    }
    out
}

impl KeptDbs {
    pub fn get(&self, key: u32, all: impl FnOnce() -> Vec<KeptDb>) -> Result<Arc<DbReader>> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, db)) = open.as_ref().filter(|(k, _)| *k == key) {
            // Games may have been added since it was opened.
            if DbMeta::load(&db.dir).is_ok_and(|m| m.total_games == db.total_games()) {
                return Ok(db.clone());
            }
        }
        let found = all().into_iter().find(|d| d.key == key);
        let found = found.ok_or_else(|| anyhow::anyhow!("This database is no longer there."))?;
        let db = Arc::new(DbReader::open(Path::new(&found.path))?);
        *open = Some((key, db.clone()));
        Ok(db)
    }
}
