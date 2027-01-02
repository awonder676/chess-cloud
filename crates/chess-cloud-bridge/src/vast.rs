use crate::box_guard::{self, Order, Signal};
use crate::host_keys::{self, HostKey, Trust};
use crate::key_store;
use crate::tunnel_watch::LinkNotice;
use anyhow::{anyhow, Context, Result};
use chess_cloud_core::{VastInstance, VastOffer};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tracing::{info, warn};

pub const VAST_API_BASE: &str = "https://console.vast.ai/api/v0";
const VAST_API_V1: &str = "https://console.vast.ai/api/v1";
pub const DEFAULT_CLOUD_IMAGE: &str = "ghcr.io/awonder676/chess-cloud-engine:latest";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ManagedMode {
    Auto,
    Manual,
    StoppedSaved,
}

/// What happens to a rental when Talon closes or its time limit runs out.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EndAction {
    /// Deletes the machine and its files. Nothing is charged afterwards.
    #[default]
    Destroy,
    /// Keeps the files. The provider still charges for storage.
    Stop,
}

/// Reads the choice from the desktop settings. Destroying is the default, because nothing else
/// ends all charges.
pub fn on_close_action(data_dir: &Path) -> EndAction {
    setting(data_dir, "cloud_on_close").unwrap_or_default()
}

fn setting<T: serde::de::DeserializeOwned>(data_dir: &Path, name: &str) -> Option<T> {
    let text = std::fs::read_to_string(data_dir.join("desktop_settings.json")).ok()?;
    let all: Value = serde_json::from_str(&text).ok()?;
    serde_json::from_value(all.get(name)?.clone()).ok()
}

/// Minutes without contact after which a box ends itself.
pub const SILENCE_CHOICES: [u64; 4] = [3, 5, 10, 30];
pub const DEFAULT_SILENCE: u64 = SILENCE_CHOICES[0];

pub fn silence_minutes(data_dir: &Path) -> u64 {
    setting(data_dir, "cloud_silence_minutes")
        .filter(|minutes| SILENCE_CHOICES.contains(minutes))
        .unwrap_or(DEFAULT_SILENCE)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedInstanceRecord {
    pub id: u64,
    pub mode: ManagedMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub pending_destroy: bool,
    /// Due to be stopped, and the provider has not confirmed it yet.
    #[serde(default)]
    pub pending_stop: bool,
    /// Whether it stays on when Talon closes. Missing on rentals from versions that left every
    /// rental without a time limit on: those are not touched until the user has been asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leave_on: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

impl ManagedInstanceRecord {
    pub fn ends_on_close(&self) -> bool {
        self.mode != ManagedMode::StoppedSaved
            && match self.leave_on {
                Some(leave_on) => !leave_on,
                None => self.mode == ManagedMode::Auto,
            }
    }

    /// What the box itself does when it no longer hears from Talon.
    pub fn order(&self, chosen: EndAction) -> Order {
        let undecided = self.leave_on.is_none() && self.mode == ManagedMode::Manual;
        if self.leave_on == Some(true) || undecided {
            Order::Stay
        } else {
            Order::End(chosen)
        }
    }

    /// The action already owed to this rental, if any.
    pub fn due(&self, now: chrono::DateTime<chrono::Utc>, chosen: EndAction) -> Option<EndAction> {
        if self.pending_destroy {
            Some(EndAction::Destroy)
        } else if self.pending_stop {
            Some(EndAction::Stop)
        } else {
            let expired = self.deadline.map_or(true, |deadline| now >= deadline);
            (self.mode == ManagedMode::Auto && expired).then_some(chosen)
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LifecycleLedger {
    #[serde(default)]
    pub instances: Vec<ManagedInstanceRecord>,
}

pub fn lifecycle_ledger_path(data_dir: &Path) -> PathBuf {
    data_dir.join("vast_lifecycle.json")
}

pub fn load_lifecycle_ledger(data_dir: &Path) -> LifecycleLedger {
    let path = lifecycle_ledger_path(data_dir);
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<LifecycleLedger>(&s).ok())
        .unwrap_or_default()
}

pub fn save_lifecycle_ledger(data_dir: &Path, ledger: &LifecycleLedger) -> Result<()> {
    let path = lifecycle_ledger_path(data_dir);
    if ledger.instances.is_empty() {
        let _ = std::fs::remove_file(&path);
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = data_dir.join(format!(".vast_lifecycle.tmp.{}", std::process::id()));
    let body = serde_json::to_string_pretty(ledger)?;
    std::fs::write(&tmp, body)?;
    if let Err(err) = std::fs::rename(&tmp, &path) {
        // Windows fallback if destination exists
        let _ = std::fs::remove_file(&path);
        std::fs::rename(&tmp, &path).map_err(|_| err)?;
    }
    Ok(())
}

/// Builds the `ssh` command for a host, its port, the local port and the key a rented box must have.
pub type MakeSsh = Arc<dyn Fn(&str, u16, u16, Option<&Trust>) -> Command + Send + Sync>;

pub struct TunnelState {
    pub child: Option<Child>,
    /// Changes with every connect and disconnect, so a late retry cannot revive an old tunnel.
    pub generation: u64,
    /// Set while a dropped connection is being reopened, or once that was given up.
    pub notice: Option<LinkNotice>,
    pub make_ssh: MakeSsh,
    /// Where the keys of rented boxes are kept. None for a server that was not rented.
    pub keys_dir: Option<PathBuf>,
    /// Set for good once the box showed a key that is not its own.
    pub wrong_key: Arc<AtomicBool>,
    pub ssh_host: Option<String>,
    pub ssh_port: Option<u16>,
    pub instance_id: Option<u64>,
    pub local_port: u16,
    /// Latest stderr error line from the background `ssh` process (e.g. Permission denied).
    pub last_error: Arc<Mutex<Option<String>>>,
    /// Instances launched from this desktop session with their lifecycle mode, deadline, and cleanup status.
    pub managed: HashMap<u64, ManagedInstanceRecord>,
    /// Set of instance IDs currently undergoing a lifecycle mutation (destroy/stop) to prevent duplicate races.
    pub in_flight_ops: HashSet<u64>,
    /// Set of instance IDs that already have a local background timer task running.
    pub active_timers: HashSet<u64>,
    /// Sent to the connected box every few seconds.
    pub signal: watch::Sender<Signal>,
    /// Whether the connected box can end itself. None until it has said so.
    pub guarded: Arc<Mutex<Option<bool>>>,
    /// Rentals that turned out to be gone since Talon started.
    pub ended: Vec<u64>,
}

impl Default for TunnelState {
    fn default() -> Self {
        Self {
            child: None,
            generation: 0,
            notice: None,
            make_ssh: Arc::new(ssh_command),
            keys_dir: None,
            wrong_key: Arc::default(),
            ssh_host: None,
            ssh_port: None,
            instance_id: None,
            local_port: 8788,
            last_error: Arc::new(Mutex::new(None)),
            managed: HashMap::new(),
            in_flight_ops: HashSet::new(),
            active_timers: HashSet::new(),
            signal: watch::Sender::default(),
            guarded: Arc::default(),
            ended: Vec::new(),
        }
    }
}

impl TunnelState {
    pub fn persist_ledger(&self, data_dir: &Path) {
        let mut instances: Vec<ManagedInstanceRecord> = self.managed.values().cloned().collect();
        instances.sort_by_key(|r| r.id);
        let ledger = LifecycleLedger { instances };
        if let Err(err) = save_lifecycle_ledger(data_dir, &ledger) {
            warn!(error = %err, "Failed to persist Vast.ai lifecycle ledger");
        }
    }

    pub fn pending_cleanup_records(&self) -> Vec<ManagedInstanceRecord> {
        let mut out: Vec<ManagedInstanceRecord> = self
            .managed
            .values()
            .filter(|r| r.pending_destroy || r.pending_stop)
            .cloned()
            .collect();
        out.sort_by_key(|r| r.id);
        out
    }

    pub fn register_rented(
        &mut self,
        id: u64,
        deadline: Option<chrono::DateTime<chrono::Utc>>,
        data_dir: &Path,
    ) {
        let mode = if deadline.is_some() {
            ManagedMode::Auto
        } else {
            ManagedMode::Manual
        };
        self.managed.insert(
            id,
            ManagedInstanceRecord {
                id,
                mode,
                deadline,
                pending_destroy: false,
                pending_stop: false,
                leave_on: Some(false),
                last_error: None,
                updated_at: chrono::Utc::now(),
            },
        );
        self.persist_ledger(data_dir);
    }

    pub fn mark_stopped_saved(&mut self, id: u64, data_dir: &Path) {
        if let Some(rec) = self.managed.get_mut(&id) {
            rec.mode = ManagedMode::StoppedSaved;
            rec.deadline = None;
            rec.pending_destroy = false;
            rec.pending_stop = false;
            rec.last_error = None;
            rec.updated_at = chrono::Utc::now();
            self.persist_ledger(data_dir);
        }
    }

    pub fn mark_started(&mut self, id: u64, default_minutes: u64, data_dir: &Path) {
        if let Some(rec) = self.managed.get_mut(&id) {
            if rec.mode == ManagedMode::StoppedSaved || rec.pending_stop {
                rec.pending_stop = false;
                rec.mode = ManagedMode::Auto;
                rec.deadline = Some(
                    chrono::Utc::now() + chrono::Duration::minutes(default_minutes.clamp(5, 720) as i64),
                );
                rec.pending_destroy = false;
                rec.last_error = None;
                rec.updated_at = chrono::Utc::now();
                self.persist_ledger(data_dir);
            }
        }
    }

    pub fn mark_destroy_failed(&mut self, id: u64, err: String, data_dir: &Path) {
        self.mark_end_failed(id, EndAction::Destroy, err, data_dir);
    }

    pub fn mark_end_failed(&mut self, id: u64, action: EndAction, err: String, data_dir: &Path) {
        let entry = self
            .managed
            .entry(id)
            .or_insert_with(|| ManagedInstanceRecord {
                id,
                mode: ManagedMode::Auto,
                deadline: None,
                pending_destroy: false,
                pending_stop: false,
                leave_on: None,
                last_error: None,
                updated_at: chrono::Utc::now(),
            });
        entry.pending_destroy |= action == EndAction::Destroy;
        entry.pending_stop = action == EndAction::Stop;
        entry.last_error = Some(err);
        entry.updated_at = chrono::Utc::now();
        self.persist_ledger(data_dir);
    }

    pub fn confirm_destroyed(&mut self, id: u64, data_dir: &Path) {
        host_keys::forget(data_dir, id);
        if self.managed.remove(&id).is_some() {
            self.persist_ledger(data_dir);
        }
    }

    /// The rental ended without Talon, for example by itself.
    pub fn confirm_gone(&mut self, id: u64, data_dir: &Path) {
        self.confirm_destroyed(id, data_dir);
        if !self.ended.contains(&id) {
            self.ended.push(id);
        }
    }

    /// Found stopped. It counts as saved only if stopping is the choice: a box that stopped
    /// because it could not destroy itself still has to be destroyed.
    pub fn stopped_itself(&mut self, id: u64, data_dir: &Path) {
        let saved = self.managed.get(&id).is_some_and(|r| r.mode == ManagedMode::StoppedSaved || r.pending_destroy);
        if !saved && !self.in_flight_ops.contains(&id) && on_close_action(data_dir) == EndAction::Stop {
            self.mark_stopped_saved(id, data_dir);
        }
    }

    /// Tells the connected box at once what to do without Talon. Call it after every change.
    pub fn update_signal(&mut self) {
        let record = self.instance_id.and_then(|id| self.managed.get(&id));
        let order = match (&self.keys_dir, record) {
            (Some(dir), Some(record)) => record.order(on_close_action(dir)),
            _ => Order::Keep,
        };
        let minutes = self.keys_dir.as_deref().map_or(DEFAULT_SILENCE, silence_minutes);
        let signal = Signal { order, silence: Duration::from_secs(60 * minutes) };
        self.signal.send_if_modified(|old| std::mem::replace(old, signal) != signal);
    }

    /// Writes down which rentals must end now that Talon is closing, and returns them.
    pub fn mark_due_on_close(&mut self, chosen: EndAction, data_dir: &Path) -> Vec<(u64, EndAction)> {
        let now = chrono::Utc::now();
        let mut due = Vec::new();
        for rec in self.managed.values_mut() {
            let ends = rec.ends_on_close().then_some(chosen);
            let Some(action) = rec.due(now, chosen).or(ends) else {
                continue;
            };
            rec.pending_destroy = action == EndAction::Destroy;
            rec.pending_stop = action == EndAction::Stop;
            due.push((rec.id, action));
        }
        if !due.is_empty() {
            self.persist_ledger(data_dir);
        }
        due
    }

    pub fn last_error_string(&self) -> Option<String> {
        self.last_error.lock().ok().and_then(|g| g.clone())
    }

    pub fn is_running(&mut self) -> bool {
        if let Some(ref mut ch) = self.child {
            match ch.try_wait() {
                Ok(None) => return true,
                _ => {
                    self.child = None;
                }
            }
        }
        false
    }

    /// Ends only the `ssh` process.
    pub async fn close_ssh(&mut self) {
        if let Some(mut ch) = self.child.take() {
            let _ = ch.kill().await;
            let _ = ch.wait().await;
        }
    }

    /// Closes the tunnel on purpose: nothing reopens it.
    pub async fn disconnect(&mut self) {
        self.generation += 1;
        self.notice = None;
        self.close_ssh().await;
        self.ssh_host = None;
        self.ssh_port = None;
        self.instance_id = None;
        self.keys_dir = None;
        self.wrong_key = Arc::default(); // A late message of the old ssh must not count.
        self.guarded = Arc::default();
        if let Ok(mut g) = self.last_error.lock() {
            *g = None;
        }
    }

    pub async fn connect(
        &mut self,
        ssh_host: String,
        ssh_port: u16,
        instance_id: Option<u64>,
        local_port: u16,
        data_dir: &Path,
    ) -> Result<()> {
        self.disconnect().await;
        self.keys_dir = instance_id.map(|_| data_dir.to_path_buf());
        self.ssh_host = Some(ssh_host);
        self.ssh_port = Some(ssh_port);
        self.instance_id = instance_id;
        self.local_port = local_port;
        let opened = self.open_ssh().await;
        if opened.is_err() {
            self.disconnect().await;
        }
        opened
    }

    /// Starts `ssh` to the box that was connected last, in place of the one before.
    pub async fn open_ssh(&mut self) -> Result<()> {
        self.close_ssh().await;
        let (Some(ssh_host), Some(ssh_port)) = (self.ssh_host.clone(), self.ssh_port) else {
            return Err(anyhow!("no cloud box is connected"));
        };
        let local_port = self.local_port;
        let trust = match (&self.keys_dir, self.instance_id) {
            (Some(dir), Some(id)) => Some(Trust::of(dir, id)?),
            _ => None,
        };
        let mut cmd = (self.make_ssh)(&ssh_host, ssh_port, local_port, trust.as_ref());
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        if trust.is_some() {
            cmd.stdin(Stdio::piped()).stdout(Stdio::piped()); // See box_guard.
        }
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn ssh tunnel to root@{ssh_host}:{ssh_port}"))?;
        self.update_signal();
        if let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) {
            tokio::spawn(box_guard::feed(stdin, self.signal.subscribe(), box_guard::BEAT));
            tokio::spawn(box_guard::listen(stdout, self.guarded.clone()));
        }
        if let Some(stderr) = child.stderr.take() {
            let err_slot = Arc::clone(&self.last_error);
            let wrong_key = Arc::clone(&self.wrong_key);
            // For a rented box, one plain message replaces the long warning about its key.
            let mut key_warning = false;
            let host_label = format!("{ssh_host}:{ssh_port}");
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    // Skip benign host-key acceptance notices
                    if trimmed.starts_with("Warning: Permanently added") {
                        continue;
                    }
                    warn!(%host_label, ssh_stderr = %trimmed, "Vast.ai SSH tunnel stderr");
                    let mut text = trimmed;
                    if let Some(trust) = &trust {
                        key_warning |= trimmed.starts_with("@@@@") || trimmed.contains("host key is known");
                        if trimmed.starts_with("Host key verification failed") {
                            let (message, is_final) = trust.refused();
                            wrong_key.fetch_or(is_final, Ordering::SeqCst);
                            text = message;
                        } else if key_warning {
                            continue;
                        }
                    }
                    if let Ok(mut g) = err_slot.lock() {
                        *g = Some(text.to_string());
                    }
                }
            });
        }
        info!(%ssh_host, ssh_port, local_port, "Started background Vast.ai SSH tunnel");
        self.child = Some(child);
        Ok(())
    }
}

fn ssh_command(ssh_host: &str, ssh_port: u16, local_port: u16, trust: Option<&Trust>) -> Command {
    let mut cmd = Command::new("ssh");
    let options = trust.map_or_else(|| vec!["StrictHostKeyChecking=accept-new".into()], Trust::ssh_options);
    for option in options {
        cmd.args(["-o", &option]);
    }
    if trust.is_none() {
        cmd.arg("-N");
    }
    cmd.args([
        "-o",
        "ConnectTimeout=8",
        "-o",
        "ExitOnForwardFailure=yes",
        // Notices a dead connection in about 15 seconds.
        "-o",
        "ServerAliveInterval=5",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "BatchMode=yes",
        "-L",
        &format!("127.0.0.1:{local_port}:127.0.0.1:8787"), // Only this computer can use it.
        "-p",
        &ssh_port.to_string(),
        &format!("root@{ssh_host}"),
    ]);
    if trust.is_some() {
        cmd.arg(box_guard::remote_command());
    }
    cmd
}

pub fn api_key_file_path(mywork_dir: &Path) -> PathBuf {
    mywork_dir
        .parent()
        .unwrap_or_else(|| Path::new("data"))
        .join(".vast_api_key")
}

pub fn load_api_key(env_key: Option<&str>, mywork_dir: &Path) -> Option<String> {
    if let Some(k) = env_key {
        let t = k.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    // None if another person or PC saved it. Talon then asks for the key.
    key_store::load(&api_key_file_path(mywork_dir))
}

/// Encrypts a key that an earlier version saved as plain text.
pub fn protect_saved_api_key(mywork_dir: &Path) {
    let Ok(text) = std::fs::read_to_string(api_key_file_path(mywork_dir)) else { return };
    let key = text.trim();
    if cfg!(windows) && !key.is_empty() && !key.starts_with(key_store::PREFIX) {
        if let Err(e) = save_api_key(mywork_dir, key) {
            tracing::warn!("could not encrypt the saved Vast key: {e:#}");
        }
    }
}

pub fn save_api_key(mywork_dir: &Path, key: &str) -> Result<()> {
    let path = api_key_file_path(mywork_dir);
    let trimmed = key.trim();
    if trimmed.is_empty() {
        let _ = std::fs::remove_file(&path);
        return Ok(());
    }
    key_store::save(&path, trimmed)
}

pub fn mask_api_key(key: &str) -> String {
    let t = key.trim();
    if t.len() <= 8 {
        return "••••".to_string();
    }
    format!("{}••••{}", &t[..4], &t[t.len() - 4..])
}

#[derive(Debug, Deserialize)]
struct BundlesResponse {
    #[serde(default)]
    offers: Vec<VastOffer>,
}

#[derive(Debug, Deserialize)]
struct InstancesResponse {
    #[serde(default)]
    instances: Vec<VastInstance>,
}

#[derive(Debug, Deserialize)]
pub struct OfferSearchParams {
    #[serde(default = "default_min_cpus")]
    pub min_cpus: f64,
    #[serde(default = "default_max_dph")]
    pub max_dph: f64,
    #[serde(default = "default_min_down")]
    pub min_down_mbps: f64,
    #[serde(default = "default_min_disk_bw")]
    pub min_disk_bw: f64,
    #[serde(default = "default_true")]
    pub verified_only: bool,
    #[serde(default = "default_sort_by")]
    pub sort_by: String,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

fn default_min_cpus() -> f64 { 16.0 }
fn default_max_dph() -> f64 { 0.80 }
fn default_min_down() -> f64 { 500.0 }
fn default_min_disk_bw() -> f64 { 1000.0 }
fn default_true() -> bool { true }
fn default_sort_by() -> String { "best".to_string() }
fn default_limit() -> usize { 120 }

#[derive(Debug, Serialize)]
pub struct EnrichedOffer {
    pub id: u64,
    pub machine_id: Option<u64>,
    pub gpu_name: String,
    pub num_gpus: u32,
    pub gpu_ram_gb: f64,
    pub cpu_name: String,
    pub cpu_cores: Option<u32>,
    pub cpu_cores_effective: f64,
    pub cpu_ram_gb: f64,
    pub dph_total: f64,
    pub ducats_per_min: f64,
    pub reliability: f64,
    pub geolocation: String,
    pub verified: bool,
    pub inet_down: f64,
    pub inet_up: f64,
    pub disk_bw: f64,
    pub est_sf_min: u32,
    pub est_sf_max: u32,
    pub pareto: bool,
    pub score: f64,
}

fn closeness_score(geo: &str) -> f64 {
    let g = geo.to_ascii_uppercase();
    if g.ends_with(", US") || g.contains("UNITED STATES") {
        1.0
    } else if g.ends_with(", CA") || g.contains("CANADA") {
        0.92
    } else if g.ends_with(", MX") {
        0.82
    } else if g.ends_with(", GB") || g.ends_with(", UK") || g.ends_with(", IE") || g.ends_with(", IS") {
        0.72
    } else if g.ends_with(", NL") || g.ends_with(", DE") || g.ends_with(", FR") || g.ends_with(", BE") || g.ends_with(", NO") || g.ends_with(", SE") || g.ends_with(", CH") || g.ends_with(", ES") {
        0.65
    } else if g.ends_with(", PL") || g.ends_with(", SK") || g.ends_with(", CZ") || g.ends_with(", FI") || g.ends_with(", RO") || g.ends_with(", IT") || g.ends_with(", AT") {
        0.55
    } else {
        0.35
    }
}

fn boot_score(inet_down: f64, disk_bw: f64) -> f64 {
    let d_norm = (inet_down.max(0.0) / 3000.0).min(1.0);
    let k_norm = (disk_bw.max(0.0) / 4500.0).min(1.0);
    let slow_disk_penalty = if disk_bw < 800.0 { 0.6 } else { 1.0 };
    (0.45 * d_norm + 0.55 * k_norm) * slow_disk_penalty
}

pub async fn search_offers(api_key: &str, params: &OfferSearchParams) -> Result<Vec<EnrichedOffer>> {
    let client = Client::new();
    let api_order = match params.sort_by.as_str() {
        "speed" => json!([["cpu_cores_effective", "desc"]]),
        "boot" => json!([["inet_down", "desc"]]),
        _ => json!([["dph_total", "asc"]]),
    };
    let fetch_limit = if params.sort_by == "best" {
        120
    } else {
        params.limit.clamp(10, 150)
    };
    let mut query = json!({
        "limit": fetch_limit,
        "type": "on-demand",
        "rentable": { "eq": true },
        "rented": { "eq": false },
        "num_gpus": { "eq": 1 },
        "cpu_cores_effective": { "gte": params.min_cpus.max(1.0) },
        "dph_total": { "lte": params.max_dph.max(0.05) },
        "order": api_order
    });
    if params.verified_only {
        query["verified"] = json!({ "eq": true });
    }
    if params.min_down_mbps > 0.0 {
        query["inet_down"] = json!({ "gte": params.min_down_mbps });
    }
    if params.min_disk_bw > 0.0 {
        query["disk_bw"] = json!({ "gte": params.min_disk_bw });
    }

    let resp = client
        .post(format!("{VAST_API_BASE}/bundles/"))
        .bearer_auth(api_key)
        .json(&query)
        .send()
        .await
        .context("failed to query Vast.ai marketplace")?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(anyhow!("Vast.ai search failed ({status}): {text}"));
    }

    let parsed: BundlesResponse = resp.json().await.context("failed to parse Vast.ai offers")?;
    let mut out: Vec<EnrichedOffer> = parsed
        .offers
        .into_iter()
        .map(|o| {
            let (est_sf_min, est_sf_max) = o.estimated_sf_mnps_range();
            let ducats_per_min = o.ducats_per_min();
            let cpu_ram_gb = o.cpu_ram_gb();
            let gpu_ram_gb = o.gpu_ram_gb();
            EnrichedOffer {
                id: o.id,
                machine_id: o.machine_id,
                gpu_name: o.gpu_name,
                num_gpus: o.num_gpus,
                gpu_ram_gb,
                cpu_name: o.cpu_name.unwrap_or_else(|| "Unknown CPU".to_string()),
                cpu_cores: o.cpu_cores,
                cpu_cores_effective: o.cpu_cores_effective,
                cpu_ram_gb,
                dph_total: o.dph_total,
                ducats_per_min,
                reliability: o.reliability2.unwrap_or(0.0) * 100.0,
                geolocation: o.geolocation.unwrap_or_else(|| "—".to_string()),
                verified: o.verified,
                inet_down: o.inet_down.unwrap_or(0.0),
                inet_up: o.inet_up.unwrap_or(0.0),
                disk_bw: o.disk_bw.unwrap_or(0.0),
                est_sf_min,
                est_sf_max,
                pareto: false,
                score: 0.0,
            }
        })
        .collect();

    // Compute 4D Pareto frontier (Speed, -Cost, Closeness, BootSpeed) & composite chess score
    let metrics: Vec<(f64, f64, f64, f64)> = out
        .iter()
        .map(|o| {
            let sf_mid = 0.5 * (o.est_sf_min as f64 + o.est_sf_max as f64);
            let neg_cost = -o.dph_total;
            let close = closeness_score(&o.geolocation);
            let boot = boot_score(o.inet_down, o.disk_bw);
            (sf_mid, neg_cost, close, boot)
        })
        .collect();

    let max_sf = metrics.iter().map(|m| m.0).fold(1.0_f64, f64::max);
    let max_val = out
        .iter()
        .zip(metrics.iter())
        .map(|(o, m)| m.0 / o.dph_total.max(0.05))
        .fold(1.0_f64, f64::max);

    for i in 0..out.len() {
        let a = metrics[i];
        let mut dominated = false;
        for (j, &b) in metrics.iter().enumerate() {
            if i == j {
                continue;
            }
            let ge_all = b.0 >= a.0 && b.1 >= a.1 && b.2 >= a.2 && b.3 >= a.3;
            let gt_any = b.0 > a.0 || b.1 > a.1 || b.2 > a.2 || b.3 > a.3;
            if ge_all && gt_any {
                dominated = true;
                break;
            }
        }
        out[i].pareto = !dominated;
        let sf_norm = a.0 / max_sf;
        let val_norm = (a.0 / out[i].dph_total.max(0.05)) / max_val;
        let rel_bonus = if out[i].reliability >= 99.5 { 1.0 } else { 0.85 };
        out[i].score =
            (0.35 * val_norm + 0.25 * sf_norm + 0.25 * a.3 + 0.15 * a.2) * rel_bonus * 100.0;
    }

    match params.sort_by.as_str() {
        "best" => {
            out.sort_by(|a, b| {
                b.pareto
                    .cmp(&a.pareto)
                    .then_with(|| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal))
            });
            out.truncate(10);
        }
        "speed" => {
            out.sort_by(|a, b| b.est_sf_max.cmp(&a.est_sf_max).then_with(|| a.dph_total.partial_cmp(&b.dph_total).unwrap_or(std::cmp::Ordering::Equal)));
        }
        "value" => {
            out.sort_by(|a, b| {
                let va = (a.est_sf_min as f64 + a.est_sf_max as f64) / a.dph_total.max(0.05);
                let vb = (b.est_sf_min as f64 + b.est_sf_max as f64) / b.dph_total.max(0.05);
                vb.partial_cmp(&va).unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        "boot" => {
            out.sort_by(|a, b| {
                boot_score(b.inet_down, b.disk_bw)
                    .partial_cmp(&boot_score(a.inet_down, a.disk_bw))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        "closest" => {
            out.sort_by(|a, b| {
                closeness_score(&b.geolocation)
                    .partial_cmp(&closeness_score(&a.geolocation))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.dph_total.partial_cmp(&b.dph_total).unwrap_or(std::cmp::Ordering::Equal))
            });
        }
        _ => {
            out.sort_by(|a, b| a.dph_total.partial_cmp(&b.dph_total).unwrap_or(std::cmp::Ordering::Equal));
        }
    }
    Ok(out)
}

pub async fn list_instances(api_key: &str) -> Result<Vec<VastInstance>> {
    let client = Client::new();
    let resp = client
        .get(format!("{VAST_API_V1}/instances/"))
        .bearer_auth(api_key)
        .send()
        .await
        .context("failed to list Vast.ai instances")?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(anyhow!("Vast.ai list instances failed ({status}): {text}"));
    }
    let parsed: InstancesResponse = resp.json().await.context("failed to parse instances")?;
    Ok(parsed.instances)
}

/// True only if the provider clearly says that it has no such rental. The list alone is not
/// enough to forget something that may cost money.
pub async fn is_gone(api_base: &str, api_key: &str, id: u64) -> bool {
    let Ok(client) = Client::builder().timeout(Duration::from_secs(8)).build() else { return false };
    let request = client.get(format!("{api_base}/instances/{id}/")).bearer_auth(api_key);
    let Ok(resp) = request.send().await else { return false };
    let (status, text) = (resp.status(), resp.text().await.unwrap_or_default());
    let body: Value = serde_json::from_str(&text).unwrap_or_default();
    status.is_success() && body.get("instances").is_some_and(Value::is_null)
}

pub async fn rent_offer(
    api_key: &str,
    offer_id: u64,
    image: &str,
    disk_gb: f64,
    auto_shutdown_minutes: u64,
    host_key: &HostKey,
    without_talon: EndAction,
) -> Result<Value> {
    let client = Client::new();
    let mut env_map: HashMap<String, String> = HashMap::new();
    // Bind strictly to container loopback — never expose port 8787 publicly; only SSH tunnel can reach it.
    env_map.insert("BRIDGE_BIND".to_string(), "127.0.0.1:8787".to_string());
    env_map.insert("AUTO_SHUTDOWN_MINUTES".to_string(), auto_shutdown_minutes.to_string());
    env_map.insert("WARNING_LEAD_MINUTES".to_string(), "5".to_string());

    let payload = json!({
        "client_id": "me",
        "image": image,
        "disk": disk_gb.clamp(8.0, 64.0),
        "runtype": "ssh",
        "label": "chess-cloud-engine",
        "env": env_map,
        "onstart": host_key.onstart(&format!(
            "{}/opt/chess-cloud/entrypoint.sh &",
            box_guard::onstart(without_talon)
        ))
    });

    let resp = client
        .put(format!("{VAST_API_BASE}/asks/{offer_id}/"))
        .bearer_auth(api_key)
        .json(&payload)
        .send()
        .await
        .context("failed to rent Vast.ai instance")?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(anyhow!("Vast.ai rent failed ({status}): {}", host_key.redact(&text)));
    }
    let val = resp.json::<Value>().await.unwrap_or_else(|_| json!({ "ok": true }));
    Ok(val)
}

pub async fn set_instance_state(api_key: &str, instance_id: u64, state: &str) -> Result<Value> {
    let client = Client::new();
    let resp = client
        .put(format!("{VAST_API_BASE}/instances/{instance_id}/"))
        .bearer_auth(api_key)
        .json(&json!({ "state": state }))
        .send()
        .await
        .context("failed to change Vast.ai instance state")?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(anyhow!("Vast.ai state change failed ({status}): {text}"));
    }
    Ok(resp.json::<Value>().await.unwrap_or_else(|_| json!({ "ok": true })))
}

#[derive(Debug, Clone, Copy)]
pub struct DestroyRetryConfig {
    pub max_attempts: usize,
    pub base_backoff: Duration,
    pub request_timeout: Duration,
    /// The provider accepts one such request every few seconds.
    pub rate_limit_wait: Duration,
}

/// No new attempt starts after this, so closing Talon has a known limit.
const END_BUDGET: Duration = Duration::from_secs(20);

impl Default for DestroyRetryConfig {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            base_backoff: Duration::from_millis(400),
            request_timeout: Duration::from_secs(8),
            rate_limit_wait: Duration::from_millis(3200),
        }
    }
}

#[derive(Debug, Clone)]
pub enum DestroyOutcome {
    Destroyed(Value),
    AlreadyAbsent,
}

fn is_absent_response(status: reqwest::StatusCode, body: &str) -> bool {
    if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
        return true;
    }
    let lower = body.to_ascii_lowercase();
    lower.contains("no_such_instance") || lower.contains("instance not found")
}

fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status.is_server_error()
}

/// Stops or destroys an instance, with retries. `Destroyed` then means that it worked.
pub async fn end_instance_at(
    api_base: &str,
    api_key: &str,
    instance_id: u64,
    action: EndAction,
    retry_cfg: DestroyRetryConfig,
) -> Result<DestroyOutcome> {
    let client = Client::builder()
        .timeout(retry_cfg.request_timeout)
        .build()
        .unwrap_or_else(|_| Client::new());
    let url = format!("{}/instances/{instance_id}/", api_base.trim_end_matches('/'));
    let attempts = retry_cfg.max_attempts.max(1);
    let mut last_err: String;

    let started = std::time::Instant::now();
    let mut attempt = 0usize;
    loop {
        attempt += 1;
        let mut rate_limited = false;
        let request = match action {
            EndAction::Destroy => client.delete(&url),
            EndAction::Stop => client.put(&url).json(&json!({ "state": "stopped" })),
        };
        match request.bearer_auth(api_key).send().await {
            Ok(resp) => {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                let val = serde_json::from_str::<Value>(&text).unwrap_or_else(|_| json!({ "ok": true }));
                if status.is_success() && val["success"] != false {
                    return Ok(DestroyOutcome::Destroyed(val));
                }
                if is_absent_response(status, &text) {
                    info!(instance_id, %status, "Vast.ai instance confirmed already absent");
                    return Ok(DestroyOutcome::AlreadyAbsent);
                }
                last_err = format!("Vast.ai did not accept the request ({status}): {text}");
                warn!(instance_id, attempt, attempts, %status, %text, "Vast.ai returned an error");
                rate_limited = status == reqwest::StatusCode::TOO_MANY_REQUESTS;
                if !is_retryable_status(status) {
                    break;
                }
            }
            Err(err) => {
                last_err = format!("Vast.ai could not be reached: {err}");
                warn!(instance_id, attempt, attempts, error = %err, "Vast.ai network/timeout error");
            }
        }
        let sleep_dur = if rate_limited {
            attempt -= 1; // Several rentals ending together have to take turns.
            retry_cfg.rate_limit_wait
        } else {
            retry_cfg.base_backoff.saturating_mul(1u32 << (attempt.saturating_sub(1).min(4)))
        };
        if attempt >= attempts || started.elapsed() + sleep_dur > END_BUDGET {
            break;
        }
        tokio::time::sleep(sleep_dur).await;
    }

    Err(anyhow!("{last_err}"))
}

pub async fn destroy_instance(api_key: &str, instance_id: u64) -> Result<DestroyOutcome> {
    end_instance_at(VAST_API_BASE, api_key, instance_id, EndAction::Destroy, DestroyRetryConfig::default()).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn saved_key_is_encrypted_and_a_plain_one_is_converted() {
        let root = std::env::temp_dir().join(format!("talon-key-{}", std::process::id()));
        let mywork = root.join("MyWork");
        let file = super::api_key_file_path(&mywork);
        std::fs::create_dir_all(&mywork).unwrap();
        let load = || super::load_api_key(None, &mywork);

        std::fs::write(&file, "test-key-123\n").unwrap();
        assert_eq!(load().as_deref(), Some("test-key-123"));
        super::protect_saved_api_key(&mywork);
        assert_eq!(load().as_deref(), Some("test-key-123"));
        #[cfg(windows)]
        assert!(!std::fs::read_to_string(&file).unwrap().contains("test-key"));

        // From another PC or damaged: ask for the key again, and keep the file.
        for bad in ["dpapi:", "dpapi:00ff00ff", "dpapi:not hex"] {
            std::fs::write(&file, bad).unwrap();
            super::protect_saved_api_key(&mywork);
            assert_eq!(load(), None);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), bad);
        }
        super::save_api_key(&mywork, "new-key").unwrap();
        assert_eq!(load().as_deref(), Some("new-key"));
        super::save_api_key(&mywork, "").unwrap();
        assert!(!file.exists());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1, "a leftover file");
        std::fs::remove_dir_all(&root).unwrap();
    }

    use super::*;
    use axum::http::StatusCode;
    use axum::routing::delete;
    use axum::Router;
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn spawn_mock_provider(app: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), handle)
    }

    async fn destroy_instance_at(base: &str, key: &str, id: u64, cfg: DestroyRetryConfig) -> Result<DestroyOutcome> {
        end_instance_at(base, key, id, EndAction::Destroy, cfg).await
    }

    fn fast_retry_cfg() -> DestroyRetryConfig {
        DestroyRetryConfig {
            max_attempts: 3,
            base_backoff: Duration::from_millis(25),
            request_timeout: Duration::from_millis(300),
            rate_limit_wait: Duration::from_millis(50),
        }
    }

    #[tokio::test]
    async fn destroy_retries_transient_500_and_confirms_on_success() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let att = attempts.clone();
        let app = Router::new().route(
            "/instances/{id}/",
            delete(move || {
                let att = att.clone();
                async move {
                    let n = att.fetch_add(1, Ordering::SeqCst) + 1;
                    if n < 3 {
                        (StatusCode::INTERNAL_SERVER_ERROR, "temporary outage").into_response()
                    } else {
                        (StatusCode::OK, r#"{"success":true}"#).into_response()
                    }
                }
            }),
        );
        use axum::response::IntoResponse;
        let (base, srv) = spawn_mock_provider(app).await;

        let res = destroy_instance_at(&base, "mock-key", 42, fast_retry_cfg()).await;
        assert!(matches!(res, Ok(DestroyOutcome::Destroyed(_))));
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        srv.abort();
    }

    #[tokio::test]
    async fn destroy_treats_404_as_confirmed_absent() {
        let app = Router::new().route(
            "/instances/{id}/",
            delete(|| async { (StatusCode::NOT_FOUND, "no_such_instance") }),
        );
        let (base, srv) = spawn_mock_provider(app).await;

        let res = destroy_instance_at(&base, "mock-key", 99, fast_retry_cfg()).await;
        assert!(matches!(res, Ok(DestroyOutcome::AlreadyAbsent)));
        srv.abort();
    }

    #[tokio::test]
    async fn failed_destroy_retains_tracking_in_ledger_and_reconciles_later() {
        let tmp = std::env::temp_dir().join(format!(
            "talon_vast_ledger_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        // Provider always fails initially
        let fail_app = Router::new().route(
            "/instances/{id}/",
            delete(|| async { (StatusCode::BAD_GATEWAY, "provider down") }),
        );
        let (fail_base, fail_srv) = spawn_mock_provider(fail_app).await;

        let mut ts = TunnelState::default();
        ts.register_rented(
            777,
            Some(chrono::Utc::now() + chrono::Duration::minutes(60)),
            &tmp,
        );
        let err = destroy_instance_at(&fail_base, "mock-key", 777, fast_retry_cfg())
            .await
            .unwrap_err();
        ts.mark_destroy_failed(777, err.to_string(), &tmp);
        fail_srv.abort();

        // Instance MUST remain tracked & persisted on disk!
        assert!(ts.managed.contains_key(&777));
        assert_eq!(ts.pending_cleanup_records().len(), 1);
        let reloaded = load_lifecycle_ledger(&tmp);
        assert_eq!(reloaded.instances.len(), 1);
        assert!(reloaded.instances[0].pending_destroy);

        // Next startup: provider recovers -> reconciliation confirms destroy and removes ledger file!
        let ok_app = Router::new().route(
            "/instances/{id}/",
            delete(|| async { (StatusCode::OK, r#"{"ok":true}"#) }),
        );
        let (ok_base, ok_srv) = spawn_mock_provider(ok_app).await;
        let outcome = destroy_instance_at(&ok_base, "mock-key", 777, fast_retry_cfg()).await;
        assert!(outcome.is_ok());
        ts.confirm_destroyed(777, &tmp);
        ok_srv.abort();

        assert!(ts.managed.is_empty());
        assert!(!lifecycle_ledger_path(&tmp).exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn closing_ends_every_rental_except_those_kept_on_purpose() {
        let tmp = std::env::temp_dir().join(format!(
            "talon_vast_modes_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        // From an earlier version: 4 had a time limit, 5 was left on without one.
        std::fs::write(
            lifecycle_ledger_path(&tmp),
            r#"{"instances":[
              {"id":4,"mode":"auto","deadline":"2099-01-01T00:00:00Z","pending_destroy":false,"updated_at":"2026-01-01T00:00:00Z"},
              {"id":5,"mode":"manual","pending_destroy":false,"updated_at":"2026-01-01T00:00:00Z"}]}"#,
        )
        .unwrap();
        let mut ts = TunnelState::default();
        for rec in load_lifecycle_ledger(&tmp).instances {
            ts.managed.insert(rec.id, rec);
        }
        ts.register_rented(
            1,
            Some(chrono::Utc::now() + chrono::Duration::minutes(60)),
            &tmp,
        );
        // 2: no time limit -> ends on close too
        ts.register_rented(2, None, &tmp);
        // 6: the user chose to leave it on
        ts.register_rented(6, None, &tmp);
        ts.managed.get_mut(&6).unwrap().leave_on = Some(true);
        // 3: Stopped/Saved -> MUST be preserved on exit
        ts.register_rented(
            3,
            Some(chrono::Utc::now() + chrono::Duration::minutes(60)),
            &tmp,
        );
        ts.mark_stopped_saved(3, &tmp);

        let mut due = ts.mark_due_on_close(EndAction::Stop, &tmp);
        due.sort_by_key(|(id, _)| *id);
        assert_eq!(due, [1, 2, 4].map(|id| (id, EndAction::Stop)));
        // Written down at once, so a cut-short close is finished by the next start.
        let saved = load_lifecycle_ledger(&tmp).instances;
        assert_eq!(saved.iter().filter(|r| r.pending_stop).map(|r| r.id).collect::<Vec<_>>(), [1, 2, 4]);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn the_box_is_told_what_the_person_chose() {
        let tmp = std::env::temp_dir().join(format!("vast_order_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let choose = |text: &str| std::fs::write(tmp.join("desktop_settings.json"), text).unwrap();
        let (destroy, stop) = (Order::End(EndAction::Destroy), Order::End(EndAction::Stop));

        let mut ts = TunnelState::default();
        let heard = ts.signal.subscribe();
        let told = |ts: &mut TunnelState| {
            ts.update_signal();
            heard.borrow().order
        };
        ts.instance_id = Some(1);
        ts.keys_dir = Some(tmp.clone());
        assert_eq!(told(&mut ts), Order::Keep); // Rented elsewhere.
        ts.register_rented(1, Some(chrono::Utc::now()), &tmp);
        assert_eq!(told(&mut ts), destroy);
        choose(r#"{"cloud_on_close":"stop"}"#);
        assert_eq!(told(&mut ts), stop);
        for (saved, minutes) in [("", 3), (r#","cloud_silence_minutes":10"#, 10), (r#","cloud_silence_minutes":0"#, 3)] {
            choose(&format!(r#"{{"cloud_on_close":"stop"{saved}}}"#));
            assert_eq!(told(&mut ts), stop);
            assert_eq!(ts.signal.borrow().silence, Duration::from_secs(60 * minutes));
        }
        // Manual only takes the time limit away.
        ts.managed.get_mut(&1).unwrap().mode = ManagedMode::Manual;
        assert_eq!(told(&mut ts), stop);
        ts.managed.get_mut(&1).unwrap().leave_on = Some(true);
        assert_eq!(told(&mut ts), Order::Stay);
        // Not decided yet, from an older version.
        ts.managed.get_mut(&1).unwrap().leave_on = None;
        assert_eq!(told(&mut ts), Order::Stay);
        // A server typed in by hand, connected after a rental.
        (ts.instance_id, ts.keys_dir) = (None, None);
        assert_eq!(told(&mut ts), Order::Keep);
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn only_a_rented_box_gets_a_command() {
        let args = |trust: Option<&Trust>| -> Vec<String> {
            let cmd = ssh_command("box", 2222, 8788, trust);
            cmd.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect()
        };
        let manual = args(None);
        assert!(manual.contains(&"-N".into()));
        assert_eq!(manual.last().unwrap(), "root@box");
        let trust = Trust::of(&std::env::temp_dir(), 7).unwrap();
        let rented = args(Some(&trust));
        assert!(!rented.contains(&"-N".into()));
        assert_eq!(rented[rented.len() - 2..], ["root@box".to_string(), box_guard::remote_command()]);
        let _ = std::fs::remove_file(std::env::temp_dir().join("cloud_known_hosts"));
    }
}
