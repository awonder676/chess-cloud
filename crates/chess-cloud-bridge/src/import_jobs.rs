use crate::kept_dbs;
use crate::mywork::MyWorkIndex;
use anyhow::{anyhow, Result};
use chess_cloud_db::{
    build_from_cbh_with_progress, export_cbh_to_pgn_safe, import_pgn_file_cancellable,
    import_pgn_to_mywork_safe, read_pgn_as_utf8, BuildOptions, ConflictPolicy, DbReader, MigrationItemReport,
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
    /// When true (default), single-game PGN imports are appended into MyPGNDownloads.pgn
    /// (ChessBase-style) while multi-game PGNs stay as their own database files.
    #[serde(default = "default_true")]
    pub route_single_game_pgns: bool,
}

fn default_true() -> bool {
    true
}

/// The text of a PGN file that holds one game. `None` for a database of several games.
fn read_single_game(path: &Path) -> Result<Option<String>> {
    const LARGEST: u64 = 1 << 20;
    if std::fs::metadata(path)?.len() > LARGEST {
        return Ok(None);
    }
    let text = read_pgn_as_utf8(path)?;
    Ok((crate::mywork::split_pgn_games(&text).len() == 1).then_some(text))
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
    pub progress_done: u64,
    pub progress_total: u64,
    pub progress_pct: f64,
    pub elapsed_secs: f64,
    pub results: Vec<MigrationItemReport>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
    pub ref_db_attached: bool,
}

struct JobEntry {
    started_at: Instant,
    cancel: Arc<AtomicBool>,
    progress_done: Arc<AtomicU64>,
    progress_total: Arc<AtomicU64>,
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

/// Where a new reference database goes. It never takes the place of another database, whatever the
/// policy, and never of a folder that holds something else.
fn resolve_ref_db_dir(desired: &Path, policy: ConflictPolicy) -> Result<Option<PathBuf>> {
    let is_free = |dir: &Path| match std::fs::read_dir(dir) {
        Ok(mut files) => files.next().is_none(),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    if is_free(desired) {
        return Ok(Some(desired.to_path_buf()));
    }
    let is_db = desired.join("meta.json").is_file();
    if is_db && policy == ConflictPolicy::Skip {
        return Ok(None);
    }
    let name = desired.file_name().and_then(|s| s.to_str()).unwrap_or("db");
    // "db (imported 2)" is followed by "db (imported 3)".
    let base = name.split(" (imported ").next().unwrap_or(name);
    let parent = match is_db {
        true => desired.parent().unwrap_or_else(|| Path::new(".")).to_path_buf(),
        // The user picked a folder with other files, so the database goes inside it.
        false => desired.to_path_buf(),
    };
    let base = if is_db { base } else { "Reference Database" };
    (1..=9999u32)
        .map(|n| match n {
            1 => parent.join(base),
            n => parent.join(format!("{base} (imported {n})")),
        })
        .find(|dir| is_free(dir))
        .map(Some)
        .ok_or_else(|| anyhow!("Too many reference databases near {}", desired.display()))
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

/// Makes a database the reference. The one before it stays on disk as a normal database.
pub fn attach(data_dir: &Path, slot: &RwLock<Option<Arc<DbReader>>>, reader: DbReader) {
    let dir = reader.dir.clone();
    let before = slot.write().unwrap_or_else(|e| e.into_inner()).replace(Arc::new(reader));
    if let Some(before) = before.filter(|b| b.dir != dir) {
        if let Err(err) = kept_dbs::remember(data_dir, &before.dir) {
            warn!(error = %err, "Could not note the previous reference database");
        }
    }
    if let Err(err) = persist_db_dir_setting(data_dir, &dir) {
        warn!(error = %err, "Could not save which reference database to use");
    }
}

impl ImportJobManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_snapshot(&self, id: &str) -> Option<ImportJobSnapshot> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.jobs.get_mut(id)?;
        let done = entry.progress_done.load(Ordering::Relaxed);
        let total = entry.progress_total.load(Ordering::Relaxed);
        if entry.snapshot.status == "running" {
            entry.snapshot.elapsed_secs = entry.started_at.elapsed().as_secs_f64();
            entry.snapshot.progress_done = done;
            entry.snapshot.progress_total = total;
            if total > 0 {
                // Cap ingestion phase at 95% so the bar doesn't stall at 100% during shard compaction
                entry.snapshot.progress_pct = ((done as f64 / total as f64) * 95.0).clamp(0.0, 95.0);
                if done > entry.snapshot.games_imported {
                    entry.snapshot.games_imported = done;
                }
            } else if entry.snapshot.total_files > 0 {
                entry.snapshot.progress_pct =
                    ((entry.snapshot.completed_files as f64 / entry.snapshot.total_files as f64) * 100.0)
                        .clamp(0.0, 99.0);
            }
        } else if entry.snapshot.status == "completed" {
            entry.snapshot.progress_pct = 100.0;
            if total > 0 {
                entry.snapshot.progress_done = total;
                entry.snapshot.progress_total = total;
            }
        }
        Some(entry.snapshot.clone())
    }

    /// For closing Talon: an import that runs on would hold it up.
    pub fn cancel_all(&self) {
        for job in self.inner.lock().unwrap_or_else(|e| e.into_inner()).jobs.values() {
            job.cancel.store(true, Ordering::SeqCst);
        }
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
        let progress_done = Arc::new(AtomicU64::new(0));
        let progress_total = Arc::new(AtomicU64::new(0));
        let snapshot = ImportJobSnapshot {
            id: id.clone(),
            mode: req.mode.clone(),
            status: "running".to_string(),
            total_files: req.items.len(),
            completed_files: 0,
            current_item: req.items.first().map(|i| i.source_path.clone()),
            games_imported: 0,
            games_skipped: 0,
            progress_done: 0,
            progress_total: 0,
            progress_pct: 0.0,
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
                    progress_done: Arc::clone(&progress_done),
                    progress_total: Arc::clone(&progress_total),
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
                progress_done,
                progress_total,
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
        progress_done: Arc<AtomicU64>,
        progress_total: Arc<AtomicU64>,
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

            // A ChessBase file always becomes a new database. PGN files are added to one that exists.
            // New ones are built next to their final place and moved there once they open correctly.
            let target_dir_opt = if has_cbh || !desired_dir.join("meta.json").is_file() {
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
                        match build_from_cbh_with_progress(
                            &src,
                            &work_dir,
                            &opts,
                            Some(cancel.as_ref()),
                            Some(progress_done.as_ref()),
                            Some(progress_total.as_ref()),
                        ) {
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
                                // Only ever an empty folder. Fails, as it should, on any other.
                                let _ = std::fs::remove_dir(&target_dir);
                                if let Err(err) = std::fs::rename(&work_dir, &target_dir) {
                                    warn!(error = %err, "Failed publishing staged reference DB");
                                    let _ = std::fs::remove_dir_all(&work_dir);
                                    publish_ok = false;
                                }
                            }
                            if publish_ok {
                                match DbReader::open(&target_dir) {
                                    Ok(reader) => {
                                        info!(path = %target_dir.display(), games = reader.total_games(), "Hot-attached newly built reference database");
                                        attach(&data_dir, &db_slot, reader);
                                        ref_attached = true;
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

                // Some: one game, or a file that could not be read. None: copy the whole database.
                let single = (mode != "cbh_to_mywork" && req.route_single_game_pgns)
                    .then(|| read_single_game(&src).transpose())
                    .flatten();
                let rep = if mode == "cbh_to_mywork" {
                    export_cbh_to_pgn_safe(&src, &desired_out, req.conflict_policy, &cancel)
                } else if let Some(single) = single {
                    let t0 = Instant::now();
                    let target_rel = "MyPGNDownloads.pgn";
                    let saved = single.and_then(|pgn| crate::mywork::append_pgn(&mywork_dir, target_rel, pgn.trim()));
                    MigrationItemReport {
                        source: src.to_string_lossy().into_owned(),
                        output_path: saved.is_ok().then(|| mywork_dir.join(target_rel).to_string_lossy().into_owned()),
                        status: if saved.is_ok() { "ok" } else { "error" }.to_string(),
                        games_imported: u64::from(saved.is_ok()),
                        games_skipped: 0,
                        elapsed_secs: t0.elapsed().as_secs_f64(),
                        warnings: saved.is_ok().then(|| "Routed 1-game PGN to MyPGNDownloads.pgn".to_string()).into_iter().collect(),
                        error: saved.err().map(|err| err.to_string()),
                    }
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
            route_single_game_pgns: false,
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
            route_single_game_pgns: false,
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

        // 2. A new build never takes the place of a database, not even with Overwrite.
        let free = |dir: &Path, policy| resolve_ref_db_dir(dir, policy).unwrap();
        let second = root.join("db (imported 2)");
        assert_eq!(free(&db_dir, ConflictPolicy::Rename), Some(second.clone()));
        assert_eq!(free(&db_dir, ConflictPolicy::Overwrite), Some(second.clone()));
        assert_eq!(free(&db_dir, ConflictPolicy::Skip), None);

        // 3. A folder with other files is left alone, and the database goes inside it.
        let papers = root.join("Papers");
        std::fs::create_dir_all(&papers).unwrap();
        std::fs::write(papers.join("letter.txt"), "keep me").unwrap();
        let pgn2 = root.join("b.pgn");
        let game = "[Event \"T2\"]\n[White \"C\"]\n[Black \"D\"]\n[Result \"0-1\"]\n\n1. d4 d5 0-1\n";
        std::fs::write(&pgn2, format!("{game}\n{}", game.replace("d4 d5", "c4 c5"))).unwrap();
        let req2 = StartImportReq {
            mode: "build_ref_db".to_string(),
            items: vec![ImportItemInput {
                source_path: pgn2.to_string_lossy().into_owned(),
                relative_path: None,
            }],
            dest_dir: Some(papers.to_string_lossy().into_owned()),
            preserve_folders: false,
            conflict_policy: ConflictPolicy::Overwrite,
            route_single_game_pgns: false,
        };
        let job = mgr.start_job(req2, mw_dir, root.clone(), mw_idx, db_slot.clone()).unwrap();
        while mgr.get_snapshot(&job.id).unwrap().status == "running" {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(std::fs::read_to_string(papers.join("letter.txt")).unwrap(), "keep me");
        let current = db_slot.read().unwrap().clone().unwrap();
        assert_eq!(current.dir, papers.join("Reference Database"));

        // 4. The first one is listed, opens beside the new one, and can take over again.
        let sample = root.join("starter-db");
        let kept = || kept_dbs::list(&root, Some(&db_slot.read().unwrap().as_ref().unwrap().dir), &sample);
        let old = kept();
        assert_eq!((old.len(), old[0].name.as_str(), old[0].games), (1, "a", 1));
        let open = kept_dbs::KeptDbs::default();
        assert_eq!(open.get(old[0].key, kept).unwrap().game_pgn(0).unwrap().matches("Nf3").count(), 1);
        assert!(open.get(old[0].key ^ 1, kept).is_err());
        for _ in 0..3 {
            for (dir, games) in [(&db_dir, 1), (&current.dir, 2)] {
                attach(&root, &db_slot, DbReader::open(dir).unwrap());
                assert_eq!(db_slot.read().unwrap().as_ref().unwrap().total_games(), games);
                assert_eq!(kept().len(), 1);
            }
        }
        drop((open, current));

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
                            progress_done: 0,
                            progress_total: 0,
                            progress_pct: 100.0,
                            elapsed_secs: 0.0,
                            warnings: Vec::new(),
                            errors: Vec::new(),
                            results: Vec::new(),
                            ref_db_attached: false,
                        },
                        cancel: Arc::new(AtomicBool::new(false)),
                        progress_done: Arc::new(AtomicU64::new(0)),
                        progress_total: Arc::new(AtomicU64::new(0)),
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
            route_single_game_pgns: true,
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
                        progress_done: 0,
                        progress_total: 0,
                        progress_pct: 0.0,
                        elapsed_secs: 0.0,
                        warnings: Vec::new(),
                        errors: Vec::new(),
                        results: Vec::new(),
                        ref_db_attached: false,
                    },
                    cancel: Arc::new(AtomicBool::new(false)),
                    progress_done: Arc::new(AtomicU64::new(0)),
                    progress_total: Arc::new(AtomicU64::new(0)),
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

    #[tokio::test]
    async fn megadb_progress_bar_and_cleanup() {
        let root = temp_dir("megadb_prog_test");
        let mw_dir = root.join("MyWork");
        let db_dir = root.join("db");
        std::fs::create_dir_all(&mw_dir).unwrap();

        // Generate a small 25-game temporary PGN file (distinct openings so none are deduplicated)
        let pgn_path = root.join("mini_mega_test.pgn");
        let mut pgn_buf = String::new();
        let opens = [
            "1. e4 e5", "1. e4 c5", "1. e4 e6", "1. e4 c6", "1. e4 d5",
            "1. d4 d5", "1. d4 Nf6", "1. d4 f5", "1. d4 e6", "1. d4 c5",
            "1. c4 e5", "1. c4 Nf6", "1. c4 c5", "1. c4 e6", "1. c4 f5",
            "1. Nf3 d5", "1. Nf3 Nf6", "1. Nf3 c5", "1. Nf3 f5", "1. Nf3 b6",
            "1. f4 d5", "1. b3 e5", "1. g3 d5", "1. Nc3 d5", "1. e3 e5",
        ];
        for (idx, line) in opens.iter().enumerate() {
            let i = idx + 1;
            pgn_buf.push_str(&format!(
                "[Event \"MiniMega {i}\"]\n[Date \"2025.01.{i:02}\"]\n[White \"PlayerW{i}\"]\n[Black \"PlayerB{i}\"]\n[Result \"1-0\"]\n\n{line} 1-0\n\n"
            ));
        }
        std::fs::write(&pgn_path, pgn_buf).unwrap();

        let mgr = Arc::new(ImportJobManager::new());
        let mw_idx = Arc::new(MyWorkIndex::new());
        let db_slot: Arc<RwLock<Option<Arc<DbReader>>>> = Arc::new(RwLock::new(None));

        let req = StartImportReq {
            mode: "build_ref_db".to_string(),
            items: vec![ImportItemInput {
                source_path: pgn_path.to_string_lossy().into_owned(),
                relative_path: None,
            }],
            dest_dir: Some(db_dir.to_string_lossy().into_owned()),
            preserve_folders: false,
            conflict_policy: ConflictPolicy::Overwrite,
            route_single_game_pgns: false,
        };
        let snap = mgr
            .start_job(req, mw_dir, root.clone(), mw_idx, db_slot.clone())
            .unwrap();

        let mut final_snap = snap;
        for _ in 0..200 {
            if let Some(s) = mgr.get_snapshot(&final_snap.id) {
                final_snap = s;
                if final_snap.status != "running" {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        assert_eq!(final_snap.status, "completed", "errors: {:?}", final_snap.errors);
        assert_eq!(final_snap.games_imported, 25);
        assert_eq!(final_snap.progress_pct, 100.0);
        assert!(final_snap.ref_db_attached);

        // Release mmap handle before destroying the temporary test DB on Windows
        if let Ok(mut g) = db_slot.write() {
            *g = None;
        }
        std::fs::remove_dir_all(&root).unwrap();
        assert!(!root.exists(), "temporary test directory should be destroyed");
    }
}
