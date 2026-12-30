use crate::mywork::MyWorkIndex;
use anyhow::{anyhow, Result};
use chess_cloud_db::{
    build_from_cbh, export_cbh_to_pgn_safe, import_pgn_file, import_pgn_to_mywork_safe,
    BuildOptions, ConflictPolicy, DbReader, MigrationItemReport,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;
use tracing::{info, warn};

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
pub struct ImportJobManager {
    jobs: Mutex<HashMap<String, JobEntry>>,
    active_job_id: Mutex<Option<String>>,
    seq: AtomicU64,
}

impl ImportJobManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_snapshot(&self, id: &str) -> Option<ImportJobSnapshot> {
        let mut guard = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.get_mut(id)?;
        if entry.snapshot.status == "running" {
            entry.snapshot.elapsed_secs = entry.started_at.elapsed().as_secs_f64();
        }
        Some(entry.snapshot.clone())
    }

    pub fn cancel_job(&self, id: &str) -> bool {
        let guard = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get(id) {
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
        {
            let active = self.active_job_id.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref cur_id) = *active {
                let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
                if jobs.get(cur_id).map(|j| j.snapshot.status == "running").unwrap_or(false) {
                    return Err(anyhow!(
                        "Another import job ({cur_id}) is already running. Wait for it to finish or cancel it first."
                    ));
                }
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

        {
            let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            jobs.insert(
                id.clone(),
                JobEntry {
                    started_at: Instant::now(),
                    cancel: Arc::clone(&cancel),
                    snapshot: snapshot.clone(),
                },
            );
            *self.active_job_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.clone());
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
            let out_dir = req
                .dest_dir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| data_dir.join("db"));

            let threads = std::thread::available_parallelism()
                .map(|n| n.get().saturating_sub(2).clamp(1, 8))
                .unwrap_or(4);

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
                    match build_from_cbh(&src, &out_dir, &opts) {
                        Ok(stats) => MigrationItemReport {
                            source: item.source_path.clone(),
                            output_path: Some(out_dir.to_string_lossy().into_owned()),
                            status: "ok".to_string(),
                            games_imported: stats.games_indexed,
                            games_skipped: stats.skipped_deleted_or_setup + stats.failures,
                            elapsed_secs: stats.elapsed_secs,
                            warnings: Vec::new(),
                            error: None,
                        },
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
                    match import_pgn_file(&src, &out_dir, 40, 0, Some(&label)) {
                        Ok(stats) => MigrationItemReport {
                            source: item.source_path.clone(),
                            output_path: Some(out_dir.to_string_lossy().into_owned()),
                            status: "ok".to_string(),
                            games_imported: stats.games_added,
                            games_skipped: stats.duplicates_skipped + stats.parse_errors,
                            elapsed_secs: stats.elapsed_secs,
                            warnings: Vec::new(),
                            error: None,
                        },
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

            if !cancel.load(Ordering::SeqCst) && out_dir.join("meta.json").is_file() {
                match DbReader::open(&out_dir) {
                    Ok(reader) => {
                        info!(path = %out_dir.display(), games = reader.total_games(), "Hot-attached newly built reference database");
                        if let Ok(mut guard) = db_slot.write() {
                            *guard = Some(Arc::new(reader));
                        }
                        ref_attached = true;
                        let _ = persist_db_dir_setting(&data_dir, &out_dir);
                    }
                    Err(err) => {
                        warn!(error = %err, "Failed hot-attaching built reference database");
                    }
                }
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

        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = jobs.get_mut(job_id) {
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
        let mut active = self.active_job_id.lock().unwrap_or_else(|e| e.into_inner());
        if active.as_deref() == Some(job_id) {
            *active = None;
        }
    }

    fn update_current(&self, job_id: &str, item: Option<String>) {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = jobs.get_mut(job_id) {
            entry.snapshot.current_item = item;
            entry.snapshot.elapsed_secs = entry.started_at.elapsed().as_secs_f64();
        }
    }

    fn record_item_report(&self, job_id: &str, rep: MigrationItemReport) {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = jobs.get_mut(job_id) {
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
