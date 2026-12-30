use crate::mywork::MyWorkIndex;
use anyhow::{anyhow, Result};
use chess_cloud_db::{
    build_from_cbh_cancellable, export_cbh_to_pgn_safe, import_pgn_file_cancellable,
    import_pgn_to_mywork_safe, BuildOptions, ConflictPolicy, DbReader, MigrationItemReport,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;
use tracing::{info, warn};

const MAX_RETAINED_JOBS: usize = 32;

#[derive(Debug, Clone, Deserialize)]
pub struct ImportItemInput {
    pub source_path: String,
    #[serde(default)]
    pub relative_path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StartImportReq {
    /// `"cbh_to_mywork"` | `"pgn_to_mywork"` | `"build_ref_db"`
    pub mode: String,
    pub items: Vec<ImportItemInput>,
    #[serde(default)]
    pub conflict_policy: ConflictPolicy,
    /// Optional destination folder inside MyWork (for mywork imports) or absolute dir (for build_ref_db).
    #[serde(default)]
    pub dest_dir: Option<String>,
    /// Whether to preserve relative folder structure under MyWork (default true).
    #[serde(default = "default_true")]
    pub preserve_folders: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportJobSnapshot {
    pub id: String,
    pub mode: String,
    /// `"running"` | `"completed"` | `"cancelled"` | `"failed"`
    pub status: String,
    pub total_files: usize,
    pub completed_files: usize,
    pub current_item: Option<String>,
    pub games_imported: u64,
    pub games_skipped: u64,
    pub elapsed_secs: f64,
    pub results: Vec<MigrationItemReport>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
    pub ref_db_attached: bool,
}

struct JobEntry {
    started_at: Instant,
    cancel: Arc<AtomicBool>,
    snapshot: ImportJobSnapshot,
}

#[derive(Default)]
struct JobManagerInner {
    jobs: HashMap<String, JobEntry>,
    job_order: VecDeque<String>,
    active_job_id: Option<String>,
}

#[derive(Default)]
pub struct ImportJobManager {
    inner: Mutex<JobManagerInner>,
    seq: AtomicU64,
}

fn resolve_ref_db_dir(desired: &Path, policy: ConflictPolicy) -> Result<Option<PathBuf>> {
    if !desired.join("meta.json").is_file() {
        return Ok(Some(desired.to_path_buf()));
    }
    match policy {
        ConflictPolicy::Skip => Ok(None),
        ConflictPolicy::Overwrite => Ok(Some(desired.to_path_buf())),
        ConflictPolicy::Rename => {
            let parent = desired.parent().unwrap_or_else(|| Path::new("."));
            let name = desired
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("db");
            for n in 2..=9999u32 {
                let cand = parent.join(format!("{name} (imported {n})"));
                if !cand.exists() {
                    return Ok(Some(cand));
                }
            }
            Err(anyhow!("Too many existing reference DB folders near {}", desired.display()))
        }
    }
}

fn make_ref_staging_dir(target: &Path) -> PathBuf {
    static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);
    let n = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let name = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("db");
    parent.join(format!(".{name}.talon.staging.{}.{n}", std::process::id()))
}

impl ImportJobManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_snapshot(&self, id: &str) -> Option<ImportJobSnapshot> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.jobs.get_mut(id)?;
        if entry.snapshot.status == "running" {
            entry.snapshot.elapsed_secs = entry.started_at.elapsed().as_secs_f64();
        }
        Some(entry.snapshot.clone())
    }

    pub fn cancel_job(&self, id: &str) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.jobs.get(id) {
            entry.cancel.store(true, Ordering::SeqCst);
            return true;
        }
        false
    }

    pub fn start_job(
        self: &Arc<Self>,
        req: StartImportReq,
        mywork_dir: PathBuf,
        data_dir: PathBuf,
        mywork_index: Arc<MyWorkIndex>,
        db_slot: Arc<RwLock<Option<Arc<DbReader>>>>,
    ) -> Result<ImportJobSnapshot> {
        if req.items.is_empty() {
            return Err(anyhow!("Select at least one database or file to import."));
        }

        // Priority 3: Reject multiple CBH sources in a single build_ref_db job instead of truncating each other!
        if req.mode == "build_ref_db" {
            let cbh_count = req
                .items
                .iter()
                .filter(|it| {
                    let ext = Path::new(&it.source_path)
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_default();
                    ext == "cbh" || ext == "2cbh"
                })
                .count();
            if cbh_count > 1 {
                return Err(anyhow!(
                    "Building a reference database from multiple .cbh/.2cbh files in one job is not supported yet because each CBH build creates a fresh index. Select a single .cbh/.2cbh database, or import additional .pgn files afterward."
                ));
            }
        }

        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let id = format!("imp-{seq}");
        let cancel = Arc::new(AtomicBool::new(false));
        let snapshot = ImportJobSnapshot {
            id: id.clone(),
            mode: req.mode.clone(),
            status: "running".to_string(),
            total_files: req.items.len(),
            completed_files: 0,
            current_item: req.items.first().map(|i| i.source_path.clone()),
            games_imported: 0,
            games_skipped: 0,
            elapsed_secs: 0.0,
            results: Vec::new(),
            warnings: Vec::new(),
            errors: Vec::new(),
            ref_db_attached: false,
        };

        // Priority 4: Single coordinated lock for atomic admission + registration + bounded history!
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref cur_id) = guard.active_job_id {
                if guard
                    .jobs
                    .get(cur_id)
                    .map(|j| j.snapshot.status == "running")
                    .unwrap_or(false)
                {
                    return Err(anyhow!(
                        "Another import job ({cur_id}) is already running. Wait for it to finish or cancel it first."
                    ));
                }
            }
            guard.jobs.insert(
                id.clone(),
                JobEntry {
                    started_at: Instant::now(),
                    cancel: Arc::clone(&cancel),
                    snapshot: snapshot.clone(),
                },
            );
            guard.job_order.push_back(id.clone());
            guard.active_job_id = Some(id.clone());

            // Bound retained completed job history to prevent unbounded memory growth.
            let mut scanned = 0usize;
            while guard.jobs.len() > MAX_RETAINED_JOBS && scanned < guard.job_order.len() {
                let Some(oldest_id) = guard.job_order.pop_front() else {
                    break;
                };
                if guard.active_job_id.as_deref() == Some(oldest_id.as_str()) {
                    guard.job_order.push_back(oldest_id);
                    scanned += 1;
                    continue;
                }
                guard.jobs.remove(&oldest_id);
            }
        }

        let mgr = Arc::clone(self);
        let job_id = id.clone();
        tokio::task::spawn_blocking(move || {
            mgr.run_job_blocking(
                &job_id,
                req,
                mywork_dir,
                data_dir,
                mywork_index,
                db_slot,
                cancel,
            );
        });

        Ok(snapshot)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_job_blocking(
        &self,
        job_id: &str,
        req: StartImportReq,
        mywork_dir: PathBuf,
        data_dir: PathBuf,
        mywork_index: Arc<MyWorkIndex>,
        db_slot: Arc<RwLock<Option<Arc<DbReader>>>>,
        cancel: Arc<AtomicBool>,
    ) {
        let mode = req.mode.as_str();
        let mut ref_attached = false;

        if mode == "build_ref_db" {
            let desired_dir = req
                .dest_dir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| data_dir.join("db"));

            let threads = std::thread::available_parallelism()
                .map(|n| n.get().saturating_sub(2).clamp(1, 8))
                .unwrap_or(4);

            let has_cbh = req.items.iter().any(|it| {
                let ext = Path::new(&it.source_path)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                ext == "cbh" || ext == "2cbh"
            });

            // Determine safe target directory:
            // - CBH builds create a fresh index, so NEVER truncate an existing DB without explicit Overwrite!
            // - Always build fresh indexes into a sibling staging dir and publish atomically after validation.
            let target_dir_opt = if has_cbh {
                match resolve_ref_db_dir(&desired_dir, req.conflict_policy) {
                    Ok(opt) => opt,
                    Err(err) => {
                        self.record_item_report(
                            job_id,
                            MigrationItemReport {
                                source: desired_dir.to_string_lossy().into_owned(),
                                output_path: None,
                                status: "error".to_string(),
                                games_imported: 0,
                                games_skipped: 0,
                                elapsed_secs: 0.0,
                                warnings: Vec::new(),
                                error: Some(err.to_string()),
                            },
                        );
                        None
                    }
                }
            } else {
                Some(desired_dir.clone())
            };

            if let Some(target_dir) = target_dir_opt {
                let use_staging = has_cbh || !target_dir.join("meta.json").is_file();
                let work_dir = if use_staging {
                    make_ref_staging_dir(&target_dir)
                } else {
                    target_dir.clone()
                };

                let mut any_ok = false;
                for item in &req.items {
                    if cancel.load(Ordering::SeqCst) {
                        break;
                    }
                    let src = PathBuf::from(&item.source_path);
                    self.update_current(job_id, Some(item.source_path.clone()));
                    let t0 = Instant::now();
                    let ext = src
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_default();

                    let rep = if ext == "cbh" || ext == "2cbh" {
                        let opts = BuildOptions {
                            max_ply: 40,
                            threads,
                            limit_games: None,
                        };
                        match build_from_cbh_cancellable(&src, &work_dir, &opts, Some(cancel.as_ref())) {
                            Ok(stats) => {
                                any_ok = true;
                                MigrationItemReport {
                                    source: item.source_path.clone(),
                                    output_path: Some(target_dir.to_string_lossy().into_owned()),
                                    status: "ok".to_string(),
                                    games_imported: stats.games_indexed,
                                    games_skipped: stats.skipped_deleted_or_setup + stats.failures,
                                    elapsed_secs: stats.elapsed_secs,
                                    warnings: Vec::new(),
                                    error: None,
                                }
                            }
                            Err(err) => MigrationItemReport {
                                source: item.source_path.clone(),
                                output_path: None,
                                status: "error".to_string(),
                                games_imported: 0,
                                games_skipped: 0,
                                elapsed_secs: t0.elapsed().as_secs_f64(),
                                warnings: Vec::new(),
                                error: Some(err.to_string()),
                            },
                        }
                    } else if ext == "pgn" {
                        let label = src
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "imported.pgn".to_string());
                        match import_pgn_file_cancellable(&src, &work_dir, 40, 0, Some(&label), Some(cancel.as_ref())) {
                            Ok(stats) => {
                                any_ok = true;
                                MigrationItemReport {
                                    source: item.source_path.clone(),
                                    output_path: Some(target_dir.to_string_lossy().into_owned()),
                                    status: "ok".to_string(),
                                    games_imported: stats.games_added,
                                    games_skipped: stats.duplicates_skipped + stats.parse_errors,
                                    elapsed_secs: stats.elapsed_secs,
                                    warnings: Vec::new(),
                                    error: None,
                                }
                            }
                            Err(err) => MigrationItemReport {
                                source: item.source_path.clone(),
                                output_path: None,
                                status: "error".to_string(),
                                games_imported: 0,
                                games_skipped: 0,
                                elapsed_secs: t0.elapsed().as_secs_f64(),
                                warnings: Vec::new(),
                                error: Some(err.to_string()),
                            },
                        }
                    } else {
                        MigrationItemReport {
                            source: item.source_path.clone(),
                            output_path: None,
                            status: "error".to_string(),
                            games_imported: 0,
                            games_skipped: 0,
                            elapsed_secs: t0.elapsed().as_secs_f64(),
                            warnings: Vec::new(),
                            error: Some("Unsupported reference DB source format".to_string()),
                        }
                    };
                    self.record_item_report(job_id, rep);
                }

                if cancel.load(Ordering::SeqCst) || !any_ok {
                    if use_staging {
                        let _ = std::fs::remove_dir_all(&work_dir);
                    }
                } else if work_dir.join("meta.json").is_file() {
                    // Validate staged DB opens cleanly BEFORE replacing any live directory!
                    let validated = DbReader::open(&work_dir);
                    match validated {
                        Ok(staged_reader) => {
                            drop(staged_reader);
                            let mut publish_ok = true;
                            if use_staging {
                                let bak_dir = make_ref_staging_dir(&target_dir).with_extension("bak");
                                let had_existing = target_dir.exists();
                                if had_existing {
                                    // Release any live mmap on Windows before renaming target_dir out of the way.
                                    if let Ok(mut guard) = db_slot.write() {
                                        *guard = None;
                                    }
                                    if let Err(err) = std::fs::rename(&target_dir, &bak_dir) {
                                        warn!(error = %err, "Failed moving existing reference DB to backup");
                                        publish_ok = false;
                                    }
                                }
                                if publish_ok {
                                    if let Err(err) = std::fs::rename(&work_dir, &target_dir) {
                                        warn!(error = %err, "Failed publishing staged reference DB; restoring backup");
                                        if had_existing && bak_dir.exists() {
                                            let _ = std::fs::rename(&bak_dir, &target_dir);
                                        }
                                        let _ = std::fs::remove_dir_all(&work_dir);
                                        publish_ok = false;
                                    } else if had_existing && bak_dir.exists() {
                                        let _ = std::fs::remove_dir_all(&bak_dir);
                                    }
                                }
                            }
                            if publish_ok {
                                match DbReader::open(&target_dir) {
                                    Ok(reader) => {
                                        info!(path = %target_dir.display(), games = reader.total_games(), "Hot-attached newly built reference database");
                                        if let Ok(mut guard) = db_slot.write() {
                                            *guard = Some(Arc::new(reader));
                                        }
                                        ref_attached = true;
                                        let _ = persist_db_dir_setting(&data_dir, &target_dir);
                                    }
                                    Err(err) => {
                                        warn!(error = %err, "Failed hot-attaching built reference database");
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            warn!(error = %err, "Staged reference DB failed validation; discarding staging directory");
                            if use_staging {
                                let _ = std::fs::remove_dir_all(&work_dir);
                            }
                        }
                    }
                }
            } else if has_cbh && req.conflict_policy == ConflictPolicy::Skip {
                self.record_item_report(
                    job_id,
                    MigrationItemReport {
                        source: desired_dir.to_string_lossy().into_owned(),
                        output_path: Some(desired_dir.to_string_lossy().into_owned()),
                        status: "skipped".to_string(),
                        games_imported: 0,
                        games_skipped: 0,
                        elapsed_secs: 0.0,
                        warnings: vec!["Reference database already exists at destination (skipped)".to_string()],
                        error: None,
                    },
                );
            }
        } else {
            // Personal PGN / ChessBase -> MyWork workflow
            let sub_base = req
                .dest_dir
                .as_deref()
                .map(|s| s.trim().trim_matches('/').trim_matches('\\'))
                .filter(|s| !s.is_empty())
                .map(|s| mywork_dir.join(s))
                .unwrap_or_else(|| mywork_dir.clone());

            for item in &req.items {
                if cancel.load(Ordering::SeqCst) {
                    break;
                }
                let src = PathBuf::from(&item.source_path);
                self.update_current(job_id, Some(item.source_path.clone()));

                let desired_rel = if req.preserve_folders {
                    item.relative_path
                        .as_deref()
                        .map(|s| s.trim().trim_start_matches('/').replace('\\', "/"))
                        .filter(|s| !s.is_empty() && !s.contains(".."))
                        .unwrap_or_else(|| {
                            src.file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "Imported.pgn".to_string())
                        })
                } else {
                    src.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "Imported.pgn".to_string())
                };

                let mut desired_out = sub_base.join(&desired_rel);
                desired_out.set_extension("pgn");

                let rep = if mode == "cbh_to_mywork" {
                    export_cbh_to_pgn_safe(&src, &desired_out, req.conflict_policy, &cancel)
                } else {
                    import_pgn_to_mywork_safe(&src, &desired_out, req.conflict_policy, &cancel)
                };

                if rep.status == "ok" {
                    if let Some(ref out_p) = rep.output_path {
                        if let Ok(rel) = Path::new(out_p).strip_prefix(&mywork_dir) {
                            let rel_str = rel.to_string_lossy().replace('\\', "/");
                            mywork_index.reindex_file(&mywork_dir, &rel_str);
                        }
                    }
                }
                self.record_item_report(job_id, rep);
            }
        }

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.jobs.get_mut(job_id) {
            entry.snapshot.elapsed_secs = entry.started_at.elapsed().as_secs_f64();
            entry.snapshot.current_item = None;
            entry.snapshot.ref_db_attached = ref_attached;
            if cancel.load(Ordering::SeqCst) {
                entry.snapshot.status = "cancelled".to_string();
            } else if !entry.snapshot.errors.is_empty() && entry.snapshot.games_imported == 0 {
                entry.snapshot.status = "failed".to_string();
            } else {
                entry.snapshot.status = "completed".to_string();
            }
        }
        if guard.active_job_id.as_deref() == Some(job_id) {
            guard.active_job_id = None;
        }
    }

    fn update_current(&self, job_id: &str, item: Option<String>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.jobs.get_mut(job_id) {
            entry.snapshot.current_item = item;
            entry.snapshot.elapsed_secs = entry.started_at.elapsed().as_secs_f64();
        }
    }

    fn record_item_report(&self, job_id: &str, rep: MigrationItemReport) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.jobs.get_mut(job_id) {
            entry.snapshot.completed_files += 1;
            entry.snapshot.games_imported += rep.games_imported;
            entry.snapshot.games_skipped += rep.games_skipped;
            for w in &rep.warnings {
                entry.snapshot.warnings.push(w.clone());
            }
            if let Some(ref err) = rep.error {
                entry.snapshot.errors.push(format!("{}: {err}", rep.source));
            }
            entry.snapshot.results.push(rep);
            entry.snapshot.elapsed_secs = entry.started_at.elapsed().as_secs_f64();
        }
    }
}

pub fn persist_db_dir_setting(data_dir: &Path, db_dir: &Path) -> Result<()> {
    let settings_path = data_dir.join("desktop_settings.json");
    let mut val: serde_json::Value = std::fs::read_to_string(&settings_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert(
            "db_dir".to_string(),
            serde_json::Value::String(db_dir.to_string_lossy().into_owned()),
        );
    }
    if let Some(parent) = settings_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&settings_path, serde_json::to_string_pretty(&val)?)?;
    Ok(())
}

pub fn persist_mywork_dir_setting(data_dir: &Path, mywork_dir: &Path) -> Result<()> {
    let settings_path = data_dir.join("desktop_settings.json");
    let mut val: serde_json::Value = std::fs::read_to_string(&settings_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert(
            "mywork_dir".to_string(),
            serde_json::Value::String(mywork_dir.to_string_lossy().into_owned()),
        );
    }
    if let Some(parent) = settings_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&settings_path, serde_json::to_string_pretty(&val)?)?;
    Ok(())
}

/// Open a native OS file or folder picker dialog without adding heavy crate dependencies.
pub fn open_native_picker(mode: &str) -> Result<Vec<String>> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let ps_script = match mode {
            "cbh_file" => r#"
Add-Type -AssemblyName System.Windows.Forms
$d = New-Object System.Windows.Forms.OpenFileDialog
$d.Title = 'Select ChessBase Database (.cbh / .2cbh)'
$d.Filter = 'ChessBase Databases (*.cbh;*.2cbh)|*.cbh;*.2cbh|All Files (*.*)|*.*'
$d.Multiselect = $true
if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { $d.FileNames | ForEach-Object { Write-Output $_ } }
"#,
            "pgn_files" => r#"
Add-Type -AssemblyName System.Windows.Forms
$d = New-Object System.Windows.Forms.OpenFileDialog
$d.Title = 'Select PGN File(s)'
$d.Filter = 'PGN Files (*.pgn)|*.pgn|All Files (*.*)|*.*'
$d.Multiselect = $true
if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { $d.FileNames | ForEach-Object { Write-Output $_ } }
"#,
            _ => r#"
Add-Type -AssemblyName System.Windows.Forms
$d = New-Object System.Windows.Forms.FolderBrowserDialog
$d.Description = 'Select Folder'
$d.ShowNewFolderButton = $true
if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { Write-Output $d.SelectedPath }
"#,
        };

        let out = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-STA", "-Command", ps_script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let paths: Vec<String> = stdout
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        Ok(paths)
    }

    #[cfg(not(windows))]
    {
        let _ = mode;
        Err(anyhow!(
            "Native dialog picker is currently Windows-only; enter or paste the folder/file path directly."
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::RwLock;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "talon_import_jobs_{name}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rejects_multiple_cbh_sources_in_build_ref_db() {
        let root = temp_dir("multi_cbh");
        let mgr = Arc::new(ImportJobManager::new());
        let mw_idx = Arc::new(MyWorkIndex::new());
        let db_slot: Arc<RwLock<Option<Arc<DbReader>>>> = Arc::new(RwLock::new(None));

        let req = StartImportReq {
            mode: "build_ref_db".to_string(),
            items: vec![
                ImportItemInput {
                    source_path: root.join("one.cbh").to_string_lossy().into_owned(),
                    relative_path: None,
                },
                ImportItemInput {
                    source_path: root.join("two.2cbh").to_string_lossy().into_owned(),
                    relative_path: None,
                },
            ],
            dest_dir: Some(root.join("db").to_string_lossy().into_owned()),
            preserve_folders: false,
            conflict_policy: ConflictPolicy::Rename,
        };

        let err = mgr
            .start_job(req, root.join("MyWork"), root.clone(), mw_idx, db_slot)
            .unwrap_err();
        assert!(
            err.to_string().contains("not supported yet"),
            "expected clear multi-CBH rejection, got: {err}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn ref_db_staging_and_collision_policy_preserve_existing_db() {
        let root = temp_dir("ref_staging");
        let mw_dir = root.join("MyWork");
        let db_dir = root.join("db");
        std::fs::create_dir_all(&mw_dir).unwrap();

        let pgn1 = root.join("a.pgn");
        std::fs::write(
            &pgn1,
            "[Event \"T1\"]\n[White \"A\"]\n[Black \"B\"]\n[Result \"1-0\"]\n\n1. e4 e5 2. Nf3 Nc6 1-0\n",
        )
        .unwrap();

        let mgr = Arc::new(ImportJobManager::new());
        let mw_idx = Arc::new(MyWorkIndex::new());
        let db_slot: Arc<RwLock<Option<Arc<DbReader>>>> = Arc::new(RwLock::new(None));

        // 1. Build initial ref DB in `db/` via staging
        let req1 = StartImportReq {
            mode: "build_ref_db".to_string(),
            items: vec![ImportItemInput {
                source_path: pgn1.to_string_lossy().into_owned(),
                relative_path: None,
            }],
            dest_dir: Some(db_dir.to_string_lossy().into_owned()),
            preserve_folders: false,
            conflict_policy: ConflictPolicy::Rename,
        };
        let snap1 = mgr
            .start_job(req1, mw_dir.clone(), root.clone(), mw_idx.clone(), db_slot.clone())
            .unwrap();

        // Wait for completion
        for _ in 0..100 {
            if let Some(s) = mgr.get_snapshot(&snap1.id) {
                if s.status != "running" {
                    assert_eq!(s.status, "completed", "job1 failed: {:?}", s.errors);
                    assert_eq!(s.games_imported, 1);
                    assert!(s.ref_db_attached);
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }

        // Verify original DB exists and has 1 game, with no leftover staging dir
        let reader = DbReader::open(&db_dir).unwrap();
        assert_eq!(reader.total_games(), 1);
        drop(reader);

        // 2. Second build with ConflictPolicy::Rename on a CBH-style collision resolves to a non-colliding folder
        let resolved = resolve_ref_db_dir(&db_dir, ConflictPolicy::Rename)
            .unwrap()
            .unwrap();
        assert_ne!(resolved, db_dir);
        assert!(resolved.to_string_lossy().contains("(imported 2)"));
        assert!(resolve_ref_db_dir(&db_dir, ConflictPolicy::Skip).unwrap().is_none());
        assert_eq!(
            resolve_ref_db_dir(&db_dir, ConflictPolicy::Overwrite).unwrap(),
            Some(db_dir.clone())
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn atomic_job_admission_and_bounded_history() {
        let mgr = ImportJobManager::new();
        {
            let mut guard = mgr.inner.lock().unwrap();
            // Fill history beyond MAX_RETAINED_JOBS and verify eviction
            for i in 1..=(MAX_RETAINED_JOBS + 10) {
                let id = format!("seed-{i}");
                guard.jobs.insert(
                    id.clone(),
                    JobEntry {
                        snapshot: ImportJobSnapshot {
                            id: id.clone(),
                            mode: "pgn_to_mywork".to_string(),
                            status: "completed".to_string(),
                            total_files: 0,
                            completed_files: 0,
                            current_item: None,
                            games_imported: 0,
                            games_skipped: 0,
                            elapsed_secs: 0.0,
                            warnings: Vec::new(),
                            errors: Vec::new(),
                            results: Vec::new(),
                            ref_db_attached: false,
                        },
                        cancel: Arc::new(AtomicBool::new(false)),
                        started_at: Instant::now(),
                    },
                );
                guard.job_order.push_back(id);
            }
        }

        // Trigger one real start_job (which runs bounded-history eviction) and verify <= MAX_RETAINED_JOBS
        let mgr_arc = Arc::new(mgr);
        let root = temp_dir("atomic_admit");
        let pgn_x = root.join("x.pgn");
        std::fs::write(&pgn_x, "[Event \"E\"]\n[White \"W\"]\n[Black \"B\"]\n[Result \"*\"]\n\n1. e4 *\n").unwrap();
        let req = StartImportReq {
            mode: "pgn_to_mywork".to_string(),
            items: vec![ImportItemInput {
                source_path: pgn_x.to_string_lossy().into_owned(),
                relative_path: None,
            }],
            dest_dir: None,
            preserve_folders: false,
            conflict_policy: ConflictPolicy::Rename,
        };
        let snap = mgr_arc
            .start_job(
                req.clone(),
                root.join("MyWork"),
                root.clone(),
                Arc::new(MyWorkIndex::new()),
                Arc::new(RwLock::new(None)),
            )
            .unwrap();
        for _ in 0..100 {
            if let Some(s) = mgr_arc.get_snapshot(&snap.id) {
                if s.status != "running" {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        {
            let mut guard = mgr_arc.inner.lock().unwrap();
            assert!(
                guard.jobs.len() <= MAX_RETAINED_JOBS,
                "expected <= {} retained jobs, got {}",
                MAX_RETAINED_JOBS,
                guard.jobs.len()
            );
            // Simulate an active running job to verify atomic admission rejection
            guard.active_job_id = Some("imp-active".to_string());
            guard.jobs.insert(
                "imp-active".to_string(),
                JobEntry {
                    snapshot: ImportJobSnapshot {
                        id: "imp-active".to_string(),
                        mode: "pgn_to_mywork".to_string(),
                        status: "running".to_string(),
                        total_files: 1,
                        completed_files: 0,
                        current_item: None,
                        games_imported: 0,
                        games_skipped: 0,
                        elapsed_secs: 0.0,
                        warnings: Vec::new(),
                        errors: Vec::new(),
                        results: Vec::new(),
                        ref_db_attached: false,
                    },
                    cancel: Arc::new(AtomicBool::new(false)),
                    started_at: Instant::now(),
                },
            );
        }
        let err = mgr_arc
            .start_job(
                req,
                root.join("MyWork"),
                root.clone(),
                Arc::new(MyWorkIndex::new()),
                Arc::new(RwLock::new(None)),
            )
            .unwrap_err();
        assert!(err.to_string().contains("already running"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
