use anyhow::{anyhow, Context, Result};
use chess_cloud_core::{VastInstance, VastOffer};
use chrono::{DateTime, Duration, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tracing::{info, warn};

/// Vast.ai API root. `VAST_API_ROOT` overrides it so tests can use a local mock server.
fn api_root() -> String {
    std::env::var("VAST_API_ROOT").unwrap_or_else(|_| "https://console.vast.ai/api".to_string())
}

/// Boot allowance: the rented box starts its own timer only once it has booted.
pub const BOOT_GRACE_SECS: i64 = 5 * 60;
/// The box normally destroys itself first; the local timer is the backup.
pub const SYNC_GRACE_SECS: i64 = 2 * 60;

/// An instance rented by this app session.
#[derive(Debug, Clone, Default)]
pub struct ManagedInstance {
    /// When the local backup timer destroys it (`None` = manual mode, no timer).
    pub deadline: Option<DateTime<Utc>>,
    /// Session length to use again if the instance is stopped and restarted.
    pub minutes: u64,
    /// Stopped with "Stop (Save)": keep it on app close and ignore the timer.
    pub stopped: bool,
}

impl ManagedInstance {
    pub fn started(minutes: u64) -> Self {
        Self {
            deadline: (minutes > 0).then(|| {
                Utc::now() + Duration::seconds(minutes.min(1440) as i64 * 60 + BOOT_GRACE_SECS)
            }),
            minutes,
            stopped: false,
        }
    }

    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        !self.stopped && self.deadline.is_some_and(|d| d <= now)
    }
}
pub const DEFAULT_CLOUD_IMAGE: &str = "ghcr.io/awonder676/chess-cloud-engine:latest";

pub struct TunnelState {
    pub child: Option<Child>,
    pub ssh_host: Option<String>,
    pub ssh_port: Option<u16>,
    pub instance_id: Option<u64>,
    pub local_port: u16,
    /// Latest stderr error line from the background `ssh` process (e.g. Permission denied).
    pub last_error: Arc<Mutex<Option<String>>>,
    /// Instances launched from this desktop session that should be auto-destroyed on timeout or app close.
    pub managed_instances: HashMap<u64, ManagedInstance>,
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
            managed_instances: HashMap::new(),
            auto_destroy_on_exit: true,
        }
    }
}

impl TunnelState {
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
        .post(format!("{}/v0/bundles/", api_root()))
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
        .get(format!("{}/v1/instances/", api_root()))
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
    // Port 8787 is deliberately not published: the engine is only reachable through the SSH tunnel.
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
        .put(format!("{}/v0/asks/{offer_id}/", api_root()))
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
        .put(format!("{}/v0/instances/{instance_id}/", api_root()))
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

pub async fn destroy_instance(api_key: &str, instance_id: u64) -> Result<Value> {
    let client = Client::new();
    let resp = client
        .delete(format!("{}/v0/instances/{instance_id}/", api_root()))
        .bearer_auth(api_key)
        .send()
        .await
        .context("failed to destroy Vast.ai instance")?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        // Already gone, e.g. the box destroyed itself first.
        return Ok(json!({ "ok": true, "already_destroyed": true }));
    }
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        warn!(instance_id, %status, %text, "Vast.ai destroy returned error");
        return Err(anyhow!("Vast.ai destroy failed ({status}): {text}"));
    }
    Ok(resp.json::<Value>().await.unwrap_or_else(|_| json!({ "ok": true })))
}

/// Destroy every running instance this session rented. Returns the ids that could not be destroyed;
/// those stay tracked so the caller can warn the user and retry.
pub async fn destroy_managed(tunnel: &tokio::sync::Mutex<TunnelState>, api_key: &str) -> Vec<u64> {
    let ids: Vec<u64> = tunnel
        .lock()
        .await
        .managed_instances
        .iter()
        .filter(|(_, m)| !m.stopped)
        .map(|(id, _)| *id)
        .collect();
    let mut failed = Vec::new();
    for id in ids {
        match destroy_instance(api_key, id).await {
            Ok(_) => {
                info!(instance_id = id, "Destroyed rented Vast.ai instance");
                tunnel.lock().await.managed_instances.remove(&id);
            }
            Err(err) => {
                warn!(instance_id = id, error = %err, "Could not destroy rented Vast.ai instance");
                failed.push(id);
            }
        }
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_respects_manual_mode_and_stopped_instances() {
        let later = Utc::now() + Duration::hours(2);
        let mut m = ManagedInstance::started(60);
        assert!(!m.is_expired(Utc::now()));
        assert!(m.is_expired(later));
        m.stopped = true;
        assert!(!m.is_expired(later));
        assert!(!ManagedInstance::started(0).is_expired(later));
    }
}
