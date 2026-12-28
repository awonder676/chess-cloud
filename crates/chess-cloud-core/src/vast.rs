use serde::{Deserialize, Serialize};

/// Convert Vast.ai hourly USD cost (`$/hr`) to equivalent ChessBase Ducats/min (`$/hr ÷ 6`).
///
/// Rationale: 100 ChessBase Ducats ≈ $10 ($0.10/Ducat), so 1 Ducat/min = $6.00/hr.
pub fn dollars_per_hour_to_ducats_per_min(dph: f64) -> f64 {
    dph / 6.0
}

/// A Vast.ai marketplace machine offer returned by `POST /api/v0/bundles/`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VastOffer {
    pub id: u64,
    #[serde(default)]
    pub machine_id: Option<u64>,
    #[serde(default)]
    pub gpu_name: String,
    #[serde(default)]
    pub num_gpus: u32,
    #[serde(default)]
    pub gpu_ram: f64,
    #[serde(default)]
    pub cpu_name: Option<String>,
    #[serde(default)]
    pub cpu_cores_effective: f64,
    #[serde(default)]
    pub cpu_ram: f64,
    #[serde(default)]
    pub dph_total: f64,
    #[serde(default)]
    pub min_bid: Option<f64>,
    #[serde(default)]
    pub reliability2: Option<f64>,
    #[serde(default)]
    pub dlperf: Option<f64>,
    #[serde(default)]
    pub geolocation: Option<String>,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub inet_down: Option<f64>,
    #[serde(default)]
    pub cuda_max_good: Option<f64>,
}

impl VastOffer {
    pub fn ducats_per_min(&self) -> f64 {
        dollars_per_hour_to_ducats_per_min(self.dph_total)
    }

    /// CPU RAM in GB (Vast.ai returns MB in `cpu_ram` on some endpoints and GB on others).
    pub fn cpu_ram_gb(&self) -> f64 {
        if self.cpu_ram > 1024.0 {
            self.cpu_ram / 1024.0
        } else {
            self.cpu_ram
        }
    }

    /// GPU VRAM in GB.
    pub fn gpu_ram_gb(&self) -> f64 {
        if self.gpu_ram > 256.0 {
            self.gpu_ram / 1024.0
        } else {
            self.gpu_ram
        }
    }
}

/// An active Vast.ai instance returned by `GET /api/v0/instances/`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VastInstance {
    pub id: u64,
    #[serde(default)]
    pub actual_status: Option<String>,
    #[serde(default)]
    pub intended_status: Option<String>,
    #[serde(default)]
    pub gpu_name: String,
    #[serde(default)]
    pub num_gpus: u32,
    #[serde(default)]
    pub cpu_cores_effective: f64,
    #[serde(default)]
    pub cpu_ram: f64,
    #[serde(default)]
    pub dph_total: f64,
    #[serde(default)]
    pub ssh_host: Option<String>,
    #[serde(default)]
    pub ssh_port: Option<u16>,
    #[serde(default)]
    pub public_ipaddr: Option<String>,
    #[serde(default)]
    pub start_date: Option<f64>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub image_uuid: Option<String>,
}

impl VastInstance {
    pub fn ducats_per_min(&self) -> f64 {
        dollars_per_hour_to_ducats_per_min(self.dph_total)
    }

    pub fn ssh_tunnel_command(&self, local_port: u16, remote_port: u16) -> Option<String> {
        let host = self.ssh_host.as_deref()?;
        let port = self.ssh_port?;
        Some(format!(
            "ssh -N -L {local_port}:127.0.0.1:{remote_port} root@{host} -p {port}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ducats_conversion_matches_spec() {
        assert!((dollars_per_hour_to_ducats_per_min(0.60) - 0.10).abs() < 1e-9);
        assert!((dollars_per_hour_to_ducats_per_min(1.20) - 0.20).abs() < 1e-9);
    }
}
