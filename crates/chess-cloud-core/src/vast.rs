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
    pub cpu_cores: Option<u32>,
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
    pub inet_up: Option<f64>,
    #[serde(default)]
    pub disk_bw: Option<f64>,
    #[serde(default)]
    pub cuda_max_good: Option<f64>,
}

impl VastOffer {
    pub fn ducats_per_min(&self) -> f64 {
        dollars_per_hour_to_ducats_per_min(self.dph_total)
    }

    /// Rough Stockfish NNUE MN/s range estimate based on CPU architecture & effective threads.
    pub fn estimated_sf_mnps_range(&self) -> (u32, u32) {
        let threads = self.cpu_cores_effective.max(1.0);
        let name = self.cpu_name.as_deref().unwrap_or("").to_ascii_lowercase();
        // Per-thread MN/s multipliers (low, high)
        let (lo, hi) = if name.contains("9995") || name.contains("9985") || name.contains("9654") || name.contains("9754") || name.contains("9554") || name.contains("9354") || name.contains("epyc 9") {
            (1.25, 1.85) // Zen 4/5 AVX-512 / VNNI512
        } else if name.contains("7995") || name.contains("7985") || name.contains("7975") || name.contains("7965") || name.contains("7950") || name.contains("9950") {
            (1.30, 1.90) // Zen 4/5 Threadripper/Ryzen
        } else if name.contains("5995") || name.contains("5975") || name.contains("5965") || name.contains("7763") || name.contains("7713") || name.contains("7b13") || name.contains("7c13") || name.contains("7j13") || name.contains("7y83") {
            (0.85, 1.25) // Zen 3 Milan / Threadripper PRO 5000
        } else if name.contains("3990") || name.contains("3970") || name.contains("7742") || name.contains("7662") || name.contains("7k62") || name.contains("7v12") || name.contains("7542") {
            (0.65, 0.95) // Zen 2 Rome / Threadripper 3000
        } else if name.contains("7551") || name.contains("epyc 7") {
            (0.45, 0.70) // Zen 1 Naples / older EPYC
        } else if name.contains("v4") || name.contains("v3") || name.contains("e5-") || name.contains("e7-") {
            (0.30, 0.50) // Broadwell/Haswell Xeon
        } else if name.contains("xeon") {
            (0.60, 0.95) // Modern Xeon
        } else {
            (0.60, 0.95)
        };
        // Slight sub-linear scaling above 64 threads
        let scale = if threads > 64.0 {
            64.0 + (threads - 64.0) * 0.72
        } else {
            threads
        };
        let min_v = (scale * lo).round().max(1.0) as u32;
        let max_v = (scale * hi).round().max(min_v as f64 + 1.0) as u32;
        (min_v, max_v)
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
