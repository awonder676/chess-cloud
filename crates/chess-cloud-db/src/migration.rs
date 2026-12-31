use anyhow::{anyhow, Context, Result};
use cbvault::bridge::Database;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    /// Default safe behavior: create `"Name (imported 2).pgn"` instead of overwriting.
    Rename,
    /// Skip importing if destination file already exists.
    Skip,
    /// Explicitly overwrite existing destination file (atomic replace).
    Overwrite,
}

impl Default for ConflictPolicy {
    fn default() -> Self {
        Self::Rename
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuggestedLocation {
    pub label: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredDb {
    pub name: String,
    pub path: String,
    pub relative_path: String,
    /// `"cbh"` | `"2cbh"` | `"pgn"`
    pub format: String,
    /// `"valid"` | `"incomplete"` | `"corrupt"`
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_detail: Option<String>,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_count: Option<u64>,
    pub companion_files: usize,
    #[serde(default)]
    pub missing_companions: Vec<String>,
    /// `"mywork_pgn"` | `"reference_index"`
    pub recommended_mode: String,
    pub estimated_index_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationItemReport {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_path: Option<String>,
    /// `"ok"` | `"skipped"` | `"cancelled"` | `"error"`
    pub status: String,
    pub games_imported: u64,
    pub games_skipped: u64,
    pub elapsed_secs: f64,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Suggest conventional ChessBase folders that actually exist on the current machine.
/// Never hardcodes personal usernames or drive letters.
pub fn suggest_chessbase_dirs() -> Vec<SuggestedLocation> {
    let mut out = Vec::new();
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);

    let Some(home) = home else {
        return out;
    };

    let candidates: Vec<(&str, PathBuf)> = vec![
        ("Documents / ChessBase", home.join("Documents").join("ChessBase")),
        ("ChessBase / MyWork", home.join("Documents").join("ChessBase").join("MyWork")),
        ("ChessBase / Bases", home.join("Documents").join("ChessBase").join("Bases")),
        ("ChessBase / Shop", home.join("Documents").join("ChessBase").join("Shop")),
        ("OneDrive / ChessBase", home.join("OneDrive").join("Documents").join("ChessBase")),
        ("Downloads", home.join("Downloads")),
    ];

    for (label, path) in candidates {
        if path.is_dir() {
            out.push(SuggestedLocation {
                label: label.to_string(),
                path: path.to_string_lossy().into_owned(),
            });
        }
    }
    out
}

const CBH_COMPANION_EXTS: &[&str] = &[
    "cbh", "cbg", "cba", "cbp", "cbt", "cbs", "cbc", "cbe", "cbj", "cbl", "cbm", "cbo", "cbf",
    "cbgi", "cbtt", "ini", "2cbh", "2cbg", "2cba", "2cbp", "2cbt", "2cbs", "2cbc", "2cbe", "2cbj",
    "2cbl", "2cbm", "2cbo",
];

fn inspect_cbh_companions(path: &Path, is_2cbh: bool) -> (u64, usize, Vec<String>) {
    let stem = cbvault::stem_of(path);
    let mut total_bytes = 0u64;
    let mut count = 0usize;

    let check_ext = |ext: &str| -> Option<u64> {
        let mut p = stem.clone().into_os_string();
        p.push(".");
        p.push(ext);
        let pb = PathBuf::from(p);
        fs::metadata(&pb).ok().filter(|m| m.is_file()).map(|m| m.len())
    };

    for ext in CBH_COMPANION_EXTS {
        if let Some(sz) = check_ext(ext) {
            total_bytes += sz;
            count += 1;
        }
    }

    let mut missing = Vec::new();
    if is_2cbh {
        if check_ext("2cbg").is_none() && check_ext("cbg").is_none() {
            missing.push(".2cbg (game moves)".to_string());
        }
    } else {
        if check_ext("cbg").is_none() {
            missing.push(".cbg (game moves)".to_string());
        }
        if check_ext("cbp").is_none() {
            missing.push(".cbp (players)".to_string());
        }
        if check_ext("cbt").is_none() {
            missing.push(".cbt (tournaments)".to_string());
        }
    }

    (total_bytes, count, missing)
}

fn count_pgn_games_fast(path: &Path) -> u64 {
    let Ok(f) = File::open(path) else {
        return 0;
    };
    let mut reader = BufReader::with_capacity(64 * 1024, f);
    let mut line = String::with_capacity(256);
    let mut games = 0u64;
    let mut has_content = false;
    let mut seen_moves = false;
    loop {
        line.clear();
        let Ok(n) = reader.read_line(&mut line) else {
            break;
        };
        if n == 0 {
            break;
        }
        let t = line.trim();
        let is_hdr = t.starts_with('[') && t.ends_with(']');
        if is_hdr && seen_moves {
            if has_content {
                games += 1;
            }
            has_content = false;
            seen_moves = false;
        }
        if !is_hdr && !t.is_empty() {
            seen_moves = true;
        }
        if !t.is_empty() {
            has_content = true;
        }
    }
    if has_content {
        games += 1;
    }
    games
}

/// What bytes 0x80 to 0x9F mean in Windows-1252. The rest of that encoding equals Latin-1.
const WINDOWS_1252: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
];

/// Writes a PGN file as plain UTF-8, which the rest of Talon expects. Many programs save PGN as
/// Windows-1252 or UTF-16. Fails when the file holds no chess games. Reads line by line, so the
/// size of the file does not matter.
fn write_pgn_as_utf8(src: &Path, out: &mut impl Write, cancel: &AtomicBool) -> Result<()> {
    let mut reader = BufReader::with_capacity(256 * 1024, File::open(src)?);
    let start = reader.fill_buf()?;
    let utf16: Option<fn([u8; 2]) -> u16> = match start {
        [0xFF, 0xFE, ..] => Some(u16::from_le_bytes),
        [0xFE, 0xFF, ..] => Some(u16::from_be_bytes),
        _ => None,
    };
    if utf16.is_none() && start.starts_with(b"\xEF\xBB\xBF") {
        reader.consume(3);
    }
    let mut reader: Box<dyn BufRead> = match utf16 {
        None => Box::new(reader),
        Some(unit) => {
            let bytes = fs::read(src)?;
            let units: Vec<u16> = bytes[2..].chunks_exact(2).map(|b| unit([b[0], b[1]])).collect();
            Box::new(std::io::Cursor::new(String::from_utf16_lossy(&units).into_bytes()))
        }
    };
    let mut has_chess = false;
    let mut line = Vec::with_capacity(256);
    while !cancel.load(Ordering::Relaxed) {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        if line.contains(&0) {
            return Err(anyhow!("This is not a PGN file."));
        }
        let trimmed = line.trim_ascii();
        has_chess |= trimmed.starts_with(b"1.")
            || (trimmed.starts_with(b"[") && trimmed.ends_with(b"\"]"));
        if std::str::from_utf8(&line).is_ok() {
            out.write_all(&line)?;
        } else {
            let text: String = line
                .iter()
                .map(|&b| match b {
                    0x80..=0x9F => WINDOWS_1252[usize::from(b - 0x80)],
                    _ => char::from(b),
                })
                .collect();
            out.write_all(text.as_bytes())?;
        }
    }
    if !has_chess && !cancel.load(Ordering::Relaxed) {
        return Err(anyhow!("No chess games were found in this file."));
    }
    Ok(())
}

/// A whole PGN file as text, whatever encoding it was saved in.
pub fn read_pgn_as_utf8(src: &Path) -> Result<String> {
    let mut out = Vec::new();
    write_pgn_as_utf8(src, &mut out, &AtomicBool::new(false))?;
    Ok(String::from_utf8(out)?)
}

fn inspect_single_db(root: &Path, path: &Path) -> Option<DiscoveredDb> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())?;
    if ext != "cbh" && ext != "2cbh" && ext != "pgn" {
        return None;
    }
    let fname = path.file_name()?.to_string_lossy();
    if fname.starts_with('.') || fname.contains(".talon.tmp.") || fname.contains(".talon.import.") {
        return None;
    }
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| fname.into_owned());
    let relative_path = path
        .strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");

    if ext == "pgn" {
        let size_bytes = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let games = if size_bytes <= 25 * 1024 * 1024 {
            Some(count_pgn_games_fast(path))
        } else {
            None
        };
        let recommended_mode = if size_bytes >= 100 * 1024 * 1024
            || games.map(|g| g >= 50_000).unwrap_or(false)
        {
            "reference_index"
        } else {
            "mywork_pgn"
        };
        let est = games.map(|g| g * 750).unwrap_or(size_bytes);
        return Some(DiscoveredDb {
            name,
            path: path.to_string_lossy().into_owned(),
            relative_path,
            format: "pgn".to_string(),
            status: "valid".to_string(),
            status_detail: None,
            size_bytes,
            game_count: games,
            companion_files: 1,
            missing_companions: Vec::new(),
            recommended_mode: recommended_mode.to_string(),
            estimated_index_bytes: est,
        });
    }

    let is_2cbh = ext == "2cbh";
    let (size_bytes, companion_files, missing_companions) = inspect_cbh_companions(path, is_2cbh);

    let (status, status_detail, game_count) = if !missing_companions.is_empty() {
        (
            "incomplete".to_string(),
            Some(format!("Missing companion files: {}", missing_companions.join(", "))),
            None,
        )
    } else {
        match Database::open(path) {
            Ok(db) => ("valid".to_string(), None, Some(db.records() as u64)),
            Err(err) => (
                "corrupt".to_string(),
                Some(format!("Could not open ChessBase header: {err}")),
                None,
            ),
        }
    };

    let recommended_mode = if size_bytes >= 100 * 1024 * 1024
        || game_count.map(|g| g >= 50_000).unwrap_or(false)
    {
        "reference_index"
    } else {
        "mywork_pgn"
    };
    let estimated_index_bytes = game_count
        .map(|g| g.saturating_mul(750))
        .unwrap_or_else(|| size_bytes.saturating_mul(2));

    Some(DiscoveredDb {
        name,
        path: path.to_string_lossy().into_owned(),
        relative_path,
        format: ext,
        status,
        status_detail,
        size_bytes,
        game_count,
        companion_files,
        missing_companions,
        recommended_mode: recommended_mode.to_string(),
        estimated_index_bytes,
    })
}

fn walk_discover(root: &Path, dir: &Path, out: &mut Vec<DiscoveredDb>, depth: usize) {
    if depth > 12 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name.eq_ignore_ascii_case("node_modules") || name == "target" {
            continue;
        }
        if p.is_dir() {
            walk_discover(root, &p, out, depth + 1);
        } else if p.is_file() {
            if let Some(d) = inspect_single_db(root, &p) {
                out.push(d);
            }
        }
    }
}

/// Recursively discover `.cbh`, `.2cbh`, and `.pgn` databases inside a file or folder (strictly read-only).
pub fn discover_chess_databases(path: &Path) -> Result<Vec<DiscoveredDb>> {
    if !path.exists() {
        return Err(anyhow!("Path does not exist: {}", path.display()));
    }
    let mut out = Vec::new();
    if path.is_file() {
        let parent = path.parent().unwrap_or(path);
        if let Some(d) = inspect_single_db(parent, path) {
            out.push(d);
        } else {
            return Err(anyhow!(
                "Unsupported file type: {} (expected .cbh, .2cbh, or .pgn)",
                path.display()
            ));
        }
    } else {
        walk_discover(path, path, &mut out, 0);
    }
    out.sort_by(|a, b| {
        a.relative_path
            .to_ascii_lowercase()
            .cmp(&b.relative_path.to_ascii_lowercase())
    });
    Ok(out)
}

/// Resolve a safe output path under `dest_dir` respecting `ConflictPolicy`.
/// Returns `Ok(None)` when `ConflictPolicy::Skip` skips an existing file.
pub fn resolve_output_path(desired: &Path, policy: ConflictPolicy) -> Result<Option<PathBuf>> {
    if !desired.exists() {
        return Ok(Some(desired.to_path_buf()));
    }
    match policy {
        ConflictPolicy::Skip => Ok(None),
        ConflictPolicy::Overwrite => Ok(Some(desired.to_path_buf())),
        ConflictPolicy::Rename => {
            let parent = desired.parent().unwrap_or_else(|| Path::new("."));
            let stem = desired
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Imported");
            let ext = desired.extension().and_then(|e| e.to_str()).unwrap_or("pgn");
            for n in 2..=9999u32 {
                let cand = parent.join(format!("{stem} (imported {n}).{ext}"));
                if !cand.exists() {
                    return Ok(Some(cand));
                }
            }
            Err(anyhow!("Too many existing copies of {}", desired.display()))
        }
    }
}

fn publish_staged_file(tmp: &Path, dest: &Path) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    if dest.exists() {
        // Atomic replace on Unix; remove+rename fallback on Windows
        if let Err(_e) = fs::rename(tmp, dest) {
            let _ = fs::remove_file(dest);
            fs::rename(tmp, dest)
                .with_context(|| format!("failed publishing staged file to {}", dest.display()))?;
        }
    } else {
        fs::rename(tmp, dest)
            .with_context(|| format!("failed publishing staged file to {}", dest.display()))?;
    }
    Ok(())
}

fn make_staging_path(dest: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let fname = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("import.pgn");
    parent.join(format!(".{fname}.talon.import.{}.{n}.tmp", std::process::id()))
}

/// Safely export a ChessBase `.cbh`/`.2cbh` database (strictly read-only) to a staged `.pgn` file,
/// publishing atomically only after completion and respecting cancellation & collision policies.
pub fn export_cbh_to_pgn_safe(
    cbh_path: &Path,
    desired_out_pgn: &Path,
    policy: ConflictPolicy,
    cancel: &AtomicBool,
) -> MigrationItemReport {
    let t0 = Instant::now();
    let src_str = cbh_path.to_string_lossy().into_owned();

    if cancel.load(Ordering::SeqCst) {
        return MigrationItemReport {
            source: src_str,
            output_path: None,
            status: "cancelled".to_string(),
            games_imported: 0,
            games_skipped: 0,
            elapsed_secs: t0.elapsed().as_secs_f64(),
            warnings: Vec::new(),
            error: None,
        };
    }

    let final_out = match resolve_output_path(desired_out_pgn, policy) {
        Ok(Some(p)) => p,
        Ok(None) => {
            return MigrationItemReport {
                source: src_str,
                output_path: Some(desired_out_pgn.to_string_lossy().into_owned()),
                status: "skipped".to_string(),
                games_imported: 0,
                games_skipped: 0,
                elapsed_secs: t0.elapsed().as_secs_f64(),
                warnings: vec!["Destination file already exists (skipped)".to_string()],
                error: None,
            };
        }
        Err(err) => {
            return MigrationItemReport {
                source: src_str,
                output_path: None,
                status: "error".to_string(),
                games_imported: 0,
                games_skipped: 0,
                elapsed_secs: t0.elapsed().as_secs_f64(),
                warnings: Vec::new(),
                error: Some(err.to_string()),
            };
        }
    };

    if let Some(parent) = final_out.parent() {
        if let Err(err) = fs::create_dir_all(parent) {
            return MigrationItemReport {
                source: src_str,
                output_path: None,
                status: "error".to_string(),
                games_imported: 0,
                games_skipped: 0,
                elapsed_secs: t0.elapsed().as_secs_f64(),
                warnings: Vec::new(),
                error: Some(format!("Failed creating destination folder: {err}")),
            };
        }
    }

    let tmp_path = make_staging_path(&final_out);
    let mut warnings = Vec::new();
    let expected_records = Database::open(cbh_path).ok().map(|d| d.records() as u64);

    let export_res = (|| -> Result<u64> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .with_context(|| format!("failed to create staging file {}", tmp_path.display()))?;
        let mut writer = BufWriter::with_capacity(256 * 1024, file);
        let stem = cbvault::stem_of(cbh_path);
        let stats = cbvault::pgn::export_parallel(
            &stem,
            &mut writer,
            2,
            cbvault::pgn::DEFAULT_BATCH,
            100,
        )
        .map_err(|e| anyhow!("cbvault export failed: {e}"))?;
        writer.flush()?;
        let inner_file = writer.into_inner().map_err(|e| anyhow!("flush error: {e}"))?;
        inner_file.sync_all()?;
        Ok(stats.games)
    })();

    if cancel.load(Ordering::SeqCst) {
        let _ = fs::remove_file(&tmp_path);
        return MigrationItemReport {
            source: src_str,
            output_path: None,
            status: "cancelled".to_string(),
            games_imported: 0,
            games_skipped: 0,
            elapsed_secs: t0.elapsed().as_secs_f64(),
            warnings: vec!["Cancelled — staged output discarded cleanly".to_string()],
            error: None,
        };
    }

    match export_res {
        Ok(games) => {
            if let Err(err) = publish_staged_file(&tmp_path, &final_out) {
                let _ = fs::remove_file(&tmp_path);
                return MigrationItemReport {
                    source: src_str,
                    output_path: None,
                    status: "error".to_string(),
                    games_imported: 0,
                    games_skipped: 0,
                    elapsed_secs: t0.elapsed().as_secs_f64(),
                    warnings,
                    error: Some(err.to_string()),
                };
            }
            let skipped = expected_records
                .map(|exp| exp.saturating_sub(games))
                .unwrap_or(0);
            if skipped > 0 {
                warnings.push(format!(
                    "{skipped} record(s) in source were non-game/deleted/unconvertible entries"
                ));
            }
            if final_out != desired_out_pgn {
                warnings.push(format!(
                    "Saved as '{}' to avoid overwriting existing file",
                    final_out
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ));
            }
            MigrationItemReport {
                source: src_str,
                output_path: Some(final_out.to_string_lossy().into_owned()),
                status: "ok".to_string(),
                games_imported: games,
                games_skipped: skipped,
                elapsed_secs: t0.elapsed().as_secs_f64(),
                warnings,
                error: None,
            }
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            MigrationItemReport {
                source: src_str,
                output_path: None,
                status: "error".to_string(),
                games_imported: 0,
                games_skipped: 0,
                elapsed_secs: t0.elapsed().as_secs_f64(),
                warnings,
                error: Some(err.to_string()),
            }
        }
    }
}

/// Safely copy an existing `.pgn` file into `MyWork` using atomic staging and collision handling.
pub fn import_pgn_to_mywork_safe(
    src_pgn: &Path,
    desired_out_pgn: &Path,
    policy: ConflictPolicy,
    cancel: &AtomicBool,
) -> MigrationItemReport {
    let t0 = Instant::now();
    let src_str = src_pgn.to_string_lossy().into_owned();

    if cancel.load(Ordering::SeqCst) {
        return MigrationItemReport {
            source: src_str,
            output_path: None,
            status: "cancelled".to_string(),
            games_imported: 0,
            games_skipped: 0,
            elapsed_secs: t0.elapsed().as_secs_f64(),
            warnings: Vec::new(),
            error: None,
        };
    }

    let final_out = match resolve_output_path(desired_out_pgn, policy) {
        Ok(Some(p)) => p,
        Ok(None) => {
            return MigrationItemReport {
                source: src_str,
                output_path: Some(desired_out_pgn.to_string_lossy().into_owned()),
                status: "skipped".to_string(),
                games_imported: 0,
                games_skipped: 0,
                elapsed_secs: t0.elapsed().as_secs_f64(),
                warnings: vec!["Destination file already exists (skipped)".to_string()],
                error: None,
            };
        }
        Err(err) => {
            return MigrationItemReport {
                source: src_str,
                output_path: None,
                status: "error".to_string(),
                games_imported: 0,
                games_skipped: 0,
                elapsed_secs: t0.elapsed().as_secs_f64(),
                warnings: Vec::new(),
                error: Some(err.to_string()),
            };
        }
    };

    if let Some(parent) = final_out.parent() {
        if let Err(err) = fs::create_dir_all(parent) {
            return MigrationItemReport {
                source: src_str,
                output_path: None,
                status: "error".to_string(),
                games_imported: 0,
                games_skipped: 0,
                elapsed_secs: t0.elapsed().as_secs_f64(),
                warnings: Vec::new(),
                error: Some(format!("Failed creating destination folder: {err}")),
            };
        }
    }

    let tmp_path = make_staging_path(&final_out);
    let copy_res = (|| -> Result<u64> {
        let mut out = BufWriter::new(File::create(&tmp_path)?);
        write_pgn_as_utf8(src_pgn, &mut out, cancel)?;
        out.flush()?;
        Ok(count_pgn_games_fast(&tmp_path))
    })();

    if cancel.load(Ordering::SeqCst) {
        let _ = fs::remove_file(&tmp_path);
        return MigrationItemReport {
            source: src_str,
            output_path: None,
            status: "cancelled".to_string(),
            games_imported: 0,
            games_skipped: 0,
            elapsed_secs: t0.elapsed().as_secs_f64(),
            warnings: vec!["Cancelled — staged copy discarded cleanly".to_string()],
            error: None,
        };
    }

    match copy_res {
        Ok(games) => {
            if let Err(err) = publish_staged_file(&tmp_path, &final_out) {
                let _ = fs::remove_file(&tmp_path);
                return MigrationItemReport {
                    source: src_str,
                    output_path: None,
                    status: "error".to_string(),
                    games_imported: 0,
                    games_skipped: 0,
                    elapsed_secs: t0.elapsed().as_secs_f64(),
                    warnings: Vec::new(),
                    error: Some(err.to_string()),
                };
            }
            let mut warnings = Vec::new();
            if final_out != desired_out_pgn {
                warnings.push(format!(
                    "Saved as '{}' to avoid overwriting existing file",
                    final_out
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ));
            }
            MigrationItemReport {
                source: src_str,
                output_path: Some(final_out.to_string_lossy().into_owned()),
                status: "ok".to_string(),
                games_imported: games,
                games_skipped: 0,
                elapsed_secs: t0.elapsed().as_secs_f64(),
                warnings,
                error: None,
            }
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            MigrationItemReport {
                source: src_str,
                output_path: None,
                status: "error".to_string(),
                games_imported: 0,
                games_skipped: 0,
                elapsed_secs: t0.elapsed().as_secs_f64(),
                warnings: Vec::new(),
                error: Some(err.to_string()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!(
            "talon_mig_test_{tag}_{}_{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn discover_detects_valid_pgn_incomplete_cbh_and_nested_structure() {
        let root = temp_dir("discover");
        fs::create_dir_all(root.join("Openings").join("White")).unwrap();
        fs::write(
            root.join("Openings").join("White").join("Catalan.pgn"),
            "[Event \"Prep\"]\n[White \"A\"]\n[Black \"B\"]\n[Result \"*\"]\n\n1. d4 Nf6 2. c4 e6 3. g3 *\n",
        )
        .unwrap();
        // Incomplete CBH (missing .cbg, .cbp, .cbt)
        fs::write(root.join("Incomplete.cbh"), b"dummy").unwrap();

        let found = discover_chess_databases(&root).unwrap();
        assert_eq!(found.len(), 2);

        let inc = found.iter().find(|d| d.name == "Incomplete").unwrap();
        assert_eq!(inc.status, "incomplete");
        assert!(!inc.missing_companions.is_empty());

        let pgn = found.iter().find(|d| d.name == "Catalan").unwrap();
        assert_eq!(pgn.status, "valid");
        assert_eq!(pgn.game_count, Some(1));
        assert_eq!(pgn.relative_path, "Openings/White/Catalan.pgn");
        assert_eq!(pgn.recommended_mode, "mywork_pgn");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pgn_files_from_other_programs_are_saved_as_utf8() {
        let root = temp_dir("encodings");
        let src = root.join("src.pgn");
        let text = "[White \"M\u{fc}ller\"]\r\n[Annotator \"\u{8a}\"]\r\n\r\n1. e4 *\r\n";
        let latin: Vec<u8> = text.chars().map(|c| c as u32 as u8).collect();
        let good = text.replace('\u{8a}', "Š");
        let utf16: Vec<u8> = std::iter::once(0xFEFF)
            .chain(good.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        let bom = [b"\xEF\xBB\xBF", good.as_bytes()].concat();
        for bytes in [latin, utf16, bom, good.clone().into_bytes()] {
            fs::write(&src, bytes).unwrap();
            assert_eq!(read_pgn_as_utf8(&src).unwrap(), good);
        }
        for bad in [&b""[..], b"\x00\x01 not chess", b"<html>page</html>"] {
            fs::write(&src, bad).unwrap();
            let out = root.join("out.pgn");
            let rep = import_pgn_to_mywork_safe(&src, &out, ConflictPolicy::Rename, &AtomicBool::new(false));
            assert!(rep.status == "error" && !out.exists(), "{rep:?}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pgn_import_respects_conflict_policies_and_cancellation() {
        let root = temp_dir("pgn_import");
        let src = root.join("src.pgn");
        let dst = root.join("MyWork").join("Repertoire.pgn");
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        fs::write(
            &src,
            "[Event \"E\"]\n[White \"W\"]\n[Black \"B\"]\n[Result \"1-0\"]\n\n1. e4 e5 1-0\n",
        )
        .unwrap();
        fs::write(&dst, "EXISTING DATA").unwrap();

        let cancel = AtomicBool::new(false);

        // 1. Skip preserves existing
        let rep_skip = import_pgn_to_mywork_safe(&src, &dst, ConflictPolicy::Skip, &cancel);
        assert_eq!(rep_skip.status, "skipped");
        assert_eq!(fs::read_to_string(&dst).unwrap(), "EXISTING DATA");

        // 2. Rename creates "(imported 2).pgn" without touching original
        let rep_ren = import_pgn_to_mywork_safe(&src, &dst, ConflictPolicy::Rename, &cancel);
        assert_eq!(rep_ren.status, "ok");
        assert_eq!(rep_ren.games_imported, 1);
        assert!(rep_ren.output_path.as_deref().unwrap().contains("(imported 2).pgn"));
        assert_eq!(fs::read_to_string(&dst).unwrap(), "EXISTING DATA");

        // 3. Cancellation leaves existing data untouched and produces no output
        let cancel_on = AtomicBool::new(true);
        let dst_new = root.join("MyWork").join("Cancelled.pgn");
        let rep_cancel = import_pgn_to_mywork_safe(&src, &dst_new, ConflictPolicy::Rename, &cancel_on);
        assert_eq!(rep_cancel.status, "cancelled");
        assert!(!dst_new.exists());

        let _ = fs::remove_dir_all(&root);
    }
}
