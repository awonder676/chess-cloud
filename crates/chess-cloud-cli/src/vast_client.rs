use anyhow::{anyhow, Context, Result};
use chess_cloud_core::{VastInstance, VastOffer};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

const VAST_API_BASE: &str = "https://console.vast.ai/api/v0";

pub struct VastClient {
    http: Client,
    api_key: String,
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
pub struct CreateInstanceResponse {
    pub success: Option<bool>,
    pub new_contract: Option<u64>,
    pub msg: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SearchFilter {
    pub gpu: Option<String>,
    pub min_cpus: f64,
    pub min_ram_gb: f64,
    pub max_dph: Option<f64>,
    pub spot: bool,
    pub verified_only: bool,
    pub limit: usize,
}

impl VastClient {
    pub fn new(api_key: String) -> Result<Self> {
        if api_key.trim().is_empty() {
            return Err(anyhow!(
                "VAST_API_KEY is not set. Add it to .env or export VAST_API_KEY, \
                 or use `chess-cloud bridge ...` directly over a manual SSH tunnel."
            ));
        }
        Ok(Self {
            http: Client::new(),
            api_key,
        })
    }

    pub async fn search_offers(&self, filter: &SearchFilter) -> Result<Vec<VastOffer>> {
        let mut query = json!({
            "limit": filter.limit,
            "type": if filter.spot { "bid" } else { "on-demand" },
            "rentable": { "eq": true },
            "rented": { "eq": false },
            "num_gpus": { "eq": 1 },
            "cpu_cores_effective": { "gte": filter.min_cpus },
            "cpu_ram": { "gte": filter.min_ram_gb * 1024.0 },
            "order": [["dph_total", "asc"]]
        });

        if filter.verified_only {
            query["verified"] = json!({ "eq": true });
        }
        if let Some(ref gpu) = filter.gpu {
            query["gpu_name"] = json!({ "eq": gpu });
        }

        let resp = self
            .http
            .post(format!("{VAST_API_BASE}/bundles/"))
            .bearer_auth(&self.api_key)
            .json(&query)
            .send()
            .await
            .context("failed to query Vast.ai bundles API")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Vast.ai search failed ({status}): {text}"));
        }

        let parsed: BundlesResponse = resp.json().await.context("failed to parse Vast.ai offers")?;
        let mut offers = parsed.offers;
        if let Some(max_dph) = filter.max_dph {
            offers.retain(|o| o.dph_total <= max_dph);
        }
        Ok(offers)
    }

    pub async fn create_instance(
        &self,
        offer_id: u64,
        image: &str,
        disk_gb: f64,
        spot_bid: Option<f64>,
        auto_shutdown_minutes: u64,
        warning_lead_minutes: u64,
        bridge_token: Option<&str>,
    ) -> Result<CreateInstanceResponse> {
        let mut env_map: HashMap<String, String> = HashMap::new();
        // Port 8787 is deliberately not published: the engine is only reachable through the SSH tunnel.
        env_map.insert("BRIDGE_BIND".to_string(), "127.0.0.1:8787".to_string());
        env_map.insert(
            "AUTO_SHUTDOWN_MINUTES".to_string(),
            auto_shutdown_minutes.to_string(),
        );
        env_map.insert(
            "WARNING_LEAD_MINUTES".to_string(),
            warning_lead_minutes.to_string(),
        );
        if let Some(tok) = bridge_token {
            if !tok.is_empty() {
                env_map.insert("BRIDGE_TOKEN".to_string(), tok.to_string());
            }
        }

        let mut payload = json!({
            "client_id": "me",
            "image": image,
            "disk": disk_gb,
            "runtype": "ssh",
            "label": "chess-cloud-engine",
            "env": env_map,
            "onstart": "/opt/chess-cloud/entrypoint.sh &"
        });

        if let Some(bid) = spot_bid {
            payload["price"] = json!(bid);
        }

        let resp = self
            .http
            .put(format!("{VAST_API_BASE}/asks/{offer_id}/"))
            .bearer_auth(&self.api_key)
            .json(&payload)
            .send()
            .await
            .context("failed to create Vast.ai instance")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Vast.ai create instance failed ({status}): {text}"));
        }

        resp.json::<CreateInstanceResponse>()
            .await
            .context("failed to parse Vast.ai create instance response")
    }

    pub async fn list_instances(&self) -> Result<Vec<VastInstance>> {
        let resp = self
            .http
            .get("https://console.vast.ai/api/v1/instances/")
            .bearer_auth(&self.api_key)
            .send()
            .await
            .context("failed to list Vast.ai instances")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Vast.ai list instances failed ({status}): {text}"));
        }

        let parsed: InstancesResponse = resp
            .json()
            .await
            .context("failed to parse Vast.ai instances")?;
        Ok(parsed.instances)
    }

    pub async fn destroy_instance(&self, instance_id: u64) -> Result<Value> {
        let resp = self
            .http
            .delete(format!("{VAST_API_BASE}/instances/{instance_id}/"))
            .bearer_auth(&self.api_key)
            .send()
            .await
            .context("failed to destroy Vast.ai instance")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Vast.ai destroy failed ({status}): {text}"));
        }

        let val = resp.json::<Value>().await.unwrap_or_else(|_| json!({ "ok": true }));
        Ok(val)
    }
}
