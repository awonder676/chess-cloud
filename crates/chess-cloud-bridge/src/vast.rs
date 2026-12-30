use anyhow::{anyhow, Context, Result};
use chess_cloud_core::{VastInstance, VastOffer};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tracing::{info, warn};

const VAST_API_BASE: &str = "https://console.vast.ai/api/v0";
const VAST_API_V1: &str = "https://console.vast.ai/api/v1";
pub const DEFAULT_CLOUD_IMAGE: &str = "ghcr.io/awonder676/chess-cloud-engine:latest";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ManagedMode {
    Auto,
    Manual,
    StoppedSaved,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedInstanceRecord {
    pub id: u64,
    pub mode: ManagedMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub pending_destroy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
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

pub struct TunnelState {
    pub child: Option<Child>,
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
    pub auto_destroy_on_exit: bool,
}

impl Default for TunnelState {
    fn default() -> Self {
        Self {
            child: None,
            ssh_host: None,
            ssh_port: None,
            instance_id: None,
            local_port: 8788,
            last_error: Arc::new(Mutex::new(None)),
            managed: HashMap::new(),
            in_flight_ops: HashSet::new(),
            active_timers: HashSet::new(),
            auto_destroy_on_exit: true,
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
            .filter(|r| r.pending_destroy)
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
            rec.last_error = None;
            rec.updated_at = chrono::Utc::now();
            self.persist_ledger(data_dir);
        }
    }

    pub fn mark_started(&mut self, id: u64, default_minutes: u64, data_dir: &Path) {
        if let Some(rec) = self.managed.get_mut(&id) {
            if rec.mode == ManagedMode::StoppedSaved {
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
        let entry = self
            .managed
            .entry(id)
            .or_insert_with(|| ManagedInstanceRecord {
                id,
                mode: ManagedMode::Auto,
                deadline: None,
                pending_destroy: true,
                last_error: None,
                updated_at: chrono::Utc::now(),
            });
        entry.pending_destroy = true;
        entry.last_error = Some(err);
        entry.updated_at = chrono::Utc::now();
        self.persist_ledger(data_dir);
    }

    pub fn confirm_destroyed(&mut self, id: u64, data_dir: &Path) {
        if self.managed.remove(&id).is_some() {
            self.persist_ledger(data_dir);
        }
    }

    /// Instances eligible for automatic destruction on app exit:
    /// - `pending_destroy == true` (failed earlier cleanup)
    /// - `mode == Auto` (active auto-managed instances launched by Talon)
    /// Explicitly excludes `Manual` and `StoppedSaved` instances!
    pub fn exit_destroy_candidates(&self) -> Vec<u64> {
        if !self.auto_destroy_on_exit {
            return self
                .managed
                .values()
                .filter(|r| r.pending_destroy)
                .map(|r| r.id)
                .collect();
        }
        self.managed
            .values()
            .filter(|r| r.pending_destroy || r.mode == ManagedMode::Auto)
            .map(|r| r.id)
            .collect()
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

    pub async fn disconnect(&mut self) {
        if let Some(mut ch) = self.child.take() {
            let _ = ch.kill().await;
            let _ = ch.wait().await;
        }
        self.ssh_host = None;
        self.ssh_port = None;
        self.instance_id = None;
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
    ) -> Result<()> {
        self.disconnect().await;
        let mut cmd = Command::new("ssh");
        cmd.args([
            "-N",
            "-o",
            "ConnectTimeout=8",
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=3",
            "-o",
            "BatchMode=yes",
            "-L",
            &format!("{local_port}:127.0.0.1:8787"),
            "-p",
            &ssh_port.to_string(),
            &format!("root@{ssh_host}"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn ssh tunnel to root@{ssh_host}:{ssh_port}"))?;
        if let Some(stderr) = child.stderr.take() {
            let err_slot = Arc::clone(&self.last_error);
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
                    if let Ok(mut g) = err_slot.lock() {
                        *g = Some(trimmed.to_string());
                    }
                }
            });
        }
        info!(%ssh_host, ssh_port, local_port, "Started background Vast.ai SSH tunnel");
        self.child = Some(child);
        self.ssh_host = Some(ssh_host);
        self.ssh_port = Some(ssh_port);
        self.instance_id = instance_id;
        self.local_port = local_port;
        Ok(())
    }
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
    let path = api_key_file_path(mywork_dir);
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn save_api_key(mywork_dir: &Path, key: &str) -> Result<()> {
    let path = api_key_file_path(mywork_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let trimmed = key.trim();
    if trimmed.is_empty() {
        let _ = std::fs::remove_file(&path);
    } else {
        std::fs::write(&path, trimmed)?;
    }
    Ok(())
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

pub async fn rent_offer(
    api_key: &str,
    offer_id: u64,
    image: &str,
    disk_gb: f64,
    auto_shutdown_minutes: u64,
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
        "onstart": "/opt/chess-cloud/entrypoint.sh &"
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
        return Err(anyhow!("Vast.ai rent failed ({status}): {text}"));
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
}

impl Default for DestroyRetryConfig {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            base_backoff: Duration::from_millis(400),
            request_timeout: Duration::from_secs(8),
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

pub async fn destroy_instance_at(
    api_base: &str,
    api_key: &str,
    instance_id: u64,
    retry_cfg: DestroyRetryConfig,
) -> Result<DestroyOutcome> {
    let client = Client::builder()
        .timeout(retry_cfg.request_timeout)
        .build()
        .unwrap_or_else(|_| Client::new());
    let url = format!("{}/instances/{instance_id}/", api_base.trim_end_matches('/'));
    let attempts = retry_cfg.max_attempts.max(1);
    let mut last_err = String::new();

    for attempt in 1..=attempts {
        match client.delete(&url).bearer_auth(api_key).send().await {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    let val = resp.json::<Value>().await.unwrap_or_else(|_| json!({ "ok": true }));
                    return Ok(DestroyOutcome::Destroyed(val));
                }
                let text = resp.text().await.unwrap_or_default();
                if is_absent_response(status, &text) {
                    info!(instance_id, %status, "Vast.ai instance confirmed already absent");
                    return Ok(DestroyOutcome::AlreadyAbsent);
                }
                last_err = format!("Vast.ai destroy failed ({status}): {text}");
                warn!(instance_id, attempt, attempts, %status, %text, "Vast.ai destroy returned error");
                if !is_retryable_status(status) || attempt == attempts {
                    break;
                }
            }
            Err(err) => {
                last_err = format!("Vast.ai destroy request failed: {err}");
                warn!(instance_id, attempt, attempts, error = %err, "Vast.ai destroy network/timeout error");
                if attempt == attempts {
                    break;
                }
            }
        }
        let sleep_dur = retry_cfg
            .base_backoff
            .saturating_mul(1u32 << (attempt.saturating_sub(1).min(4)));
        tokio::time::sleep(sleep_dur).await;
    }

    Err(anyhow!("{last_err}"))
}

pub async fn destroy_instance(api_key: &str, instance_id: u64) -> Result<DestroyOutcome> {
    destroy_instance_at(VAST_API_BASE, api_key, instance_id, DestroyRetryConfig::default()).await
}

#[cfg(test)]
mod tests {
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

    fn fast_retry_cfg() -> DestroyRetryConfig {
        DestroyRetryConfig {
            max_attempts: 3,
            base_backoff: Duration::from_millis(25),
            request_timeout: Duration::from_millis(300),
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
    fn manual_and_stopped_saved_instances_are_preserved_on_exit() {
        let tmp = std::env::temp_dir().join(format!(
            "talon_vast_modes_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let mut ts = TunnelState::default();
        // 1: Auto-managed -> SHOULD be destroyed on exit
        ts.register_rented(
            1,
            Some(chrono::Utc::now() + chrono::Duration::minutes(60)),
            &tmp,
        );
        // 2: Manual mode -> MUST be preserved on exit
        ts.register_rented(2, None, &tmp);
        // 3: Stopped/Saved -> MUST be preserved on exit
        ts.register_rented(
            3,
            Some(chrono::Utc::now() + chrono::Duration::minutes(60)),
            &tmp,
        );
        ts.mark_stopped_saved(3, &tmp);

        let mut candidates = ts.exit_destroy_candidates();
        candidates.sort();
        assert_eq!(candidates, vec![1]);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
