use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const DEFAULT_CONFIG_PATH: &str = "/etc/printbridge/config.toml";
pub const DEFAULT_STATE_PATH: &str = "/var/lib/printbridge/state.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PageSize {
    #[default]
    A4,
    Letter,
}

impl PageSize {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::A4 => "A4",
            Self::Letter => "Letter",
        }
    }

    pub fn bbox_dims(&self) -> (u32, u32) {
        match self {
            Self::A4 => (595, 842),
            Self::Letter => (612, 792),
        }
    }

    pub fn from_str_lossy(val: &str) -> Self {
        if val.trim().eq_ignore_ascii_case("letter") {
            Self::Letter
        } else {
            Self::A4
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub port: u16,
    pub bind_address: String,
    pub default_page_size: PageSize,
    pub fast_bbox: Option<bool>,
    pub watchdog_interval_secs: u64,
    pub runaway_cpu_threshold_pct: f32,
    pub runaway_duration_secs: u64,
    pub auto_install_drivers: bool,
    pub auto_enable_queues: bool,
    pub state_path: PathBuf,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            port: 9100,
            bind_address: "0.0.0.0".to_string(),
            default_page_size: PageSize::A4,
            fast_bbox: None,
            watchdog_interval_secs: 15,
            runaway_cpu_threshold_pct: 95.0,
            runaway_duration_secs: 180,
            auto_install_drivers: true,
            auto_enable_queues: true,
            state_path: PathBuf::from(DEFAULT_STATE_PATH),
        }
    }
}

impl AppConfig {
    pub fn load_or_default(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(raw) => toml::from_str::<AppConfig>(&raw).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let body = toml::to_string_pretty(self).context("failed to serialize config.toml")?;
        atomic_write(path, body.as_bytes())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PrinterStateRecord {
    pub queue_name: String,
    pub uuid: String,
    pub vendor_id: String,
    pub product_id: String,
    pub serial: String,
    pub make_model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StateStore {
    #[serde(default)]
    pub printers: HashMap<String, PrinterStateRecord>,
}

impl StateStore {
    pub fn load(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str::<StateStore>(&raw).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let body = serde_json::to_string_pretty(self).context("failed to serialize state.json")?;
        atomic_write(path, body.as_bytes())
    }

    pub fn get_or_create_uuid(
        &mut self,
        queue_name: &str,
        vendor_id: &str,
        product_id: &str,
        serial: &str,
        make_model: &str,
    ) -> String {
        if let Some(existing) = self.printers.get_mut(queue_name) {
            if Uuid::parse_str(&existing.uuid).is_ok() {
                if !make_model.is_empty() {
                    existing.make_model = make_model.to_string();
                }
                return existing.uuid.clone();
            }
        }

        let new_uuid = Uuid::new_v4().to_string();
        self.printers.insert(
            queue_name.to_string(),
            PrinterStateRecord {
                queue_name: queue_name.to_string(),
                uuid: new_uuid.clone(),
                vendor_id: vendor_id.to_string(),
                product_id: product_id.to_string(),
                serial: serial.to_string(),
                make_model: make_model.to_string(),
            },
        );
        new_uuid
    }
}

/// Atomically writes `content` to `path` using a sibling temporary file and rename.
pub fn atomic_write(path: &Path, content: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("printbridge"),
        Uuid::new_v4()
    );
    let tmp_path = path.with_file_name(tmp_name);
    fs::write(&tmp_path, content)
        .with_context(|| format!("failed to write temp file {}", tmp_path.display()))?;
    fs::rename(&tmp_path, path)
        .with_context(|| format!("failed to rename {} to {}", tmp_path.display(), path.display()))?;
    Ok(())
}

/// Validates a CUPS queue name strictly to prevent command injection or path traversal.
pub fn validate_queue_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 64 {
        bail!("queue name must be between 1 and 64 characters");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        bail!("queue name contains invalid characters: only [A-Za-z0-9_-] allowed");
    }
    if name.starts_with('-') {
        bail!("queue name cannot start with '-'");
    }
    Ok(())
}

/// Validates a CUPS job identifier strictly (e.g. `HP_LaserJet_M1005-42` or `42`).
pub fn validate_job_id(job_id: &str) -> Result<()> {
    if job_id.is_empty() || job_id.len() > 96 {
        bail!("job id must be between 1 and 96 characters");
    }
    if !job_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        bail!("job id contains invalid characters");
    }
    if job_id.starts_with('-') {
        bail!("job id cannot start with '-'");
    }
    Ok(())
}

/// Converts arbitrary manufacturer/model strings into a safe CUPS queue name.
pub fn sanitize_queue_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(48));
    let mut prev_underscore = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_underscore = false;
        } else if (ch == '-' || ch == '_' || ch.is_whitespace() || ch == '/')
            && !prev_underscore
            && !out.is_empty()
        {
            out.push('_');
            prev_underscore = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "PrintBridge_Printer".to_string()
    } else {
        trimmed
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SystemMetrics {
    pub cpu_usage_pct: f32,
    pub ram_used_mb: u64,
    pub ram_total_mb: u64,
    pub ram_usage_pct: f32,
    pub process_rss_mb: f32,
    pub temperature_c: Option<f32>,
    pub load_avg: String,
    pub uptime_secs: u64,
    pub hostname: String,
    pub arch: String,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CpuSample {
    pub total: u64,
    pub idle: u64,
}

pub fn read_cpu_sample() -> Option<CpuSample> {
    let stat = fs::read_to_string("/proc/stat").ok()?;
    let line = stat.lines().find(|l| l.starts_with("cpu "))?;
    let nums: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|s| s.parse::<u64>().ok())
        .collect();
    if nums.len() < 4 {
        return None;
    }
    let idle = nums[3] + nums.get(4).copied().unwrap_or(0);
    let total: u64 = nums.iter().sum();
    Some(CpuSample { total, idle })
}

pub fn compute_cpu_pct(prev: Option<CpuSample>, curr: Option<CpuSample>) -> f32 {
    match (prev, curr) {
        (Some(p), Some(c)) if c.total > p.total => {
            let total_delta = (c.total - p.total) as f32;
            let idle_delta = c.idle.saturating_sub(p.idle) as f32;
            ((1.0 - (idle_delta / total_delta)) * 100.0).clamp(0.0, 100.0)
        }
        _ => 0.0,
    }
}

pub fn read_system_metrics(prev_cpu: Option<CpuSample>) -> (SystemMetrics, Option<CpuSample>) {
    let curr_cpu = read_cpu_sample();
    let cpu_usage_pct = compute_cpu_pct(prev_cpu, curr_cpu);

    let (ram_total_mb, ram_used_mb, ram_usage_pct) = read_meminfo_mb().unwrap_or((0, 0, 0.0));
    let load_avg = fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| {
            let parts: Vec<&str> = s.split_whitespace().take(3).collect();
            if parts.len() == 3 {
                Some(parts.join(" "))
            } else {
                None
            }
        })
        .unwrap_or_else(|| "0.00 0.00 0.00".to_string());

    let uptime_secs = fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .map(|v| v as u64)
        .unwrap_or(0);

    let hostname = fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "printbridge".to_string());

    let process_rss_mb = read_process_rss_mb().unwrap_or(0.0);
    let temperature_c = read_sbc_temperature_c();

    (
        SystemMetrics {
            cpu_usage_pct: (cpu_usage_pct * 10.0).round() / 10.0,
            ram_used_mb,
            ram_total_mb,
            ram_usage_pct: (ram_usage_pct * 10.0).round() / 10.0,
            process_rss_mb: (process_rss_mb * 10.0).round() / 10.0,
            temperature_c: temperature_c.map(|t| (t * 10.0).round() / 10.0),
            load_avg,
            uptime_secs,
            hostname,
            arch: std::env::consts::ARCH.to_string(),
        },
        curr_cpu,
    )
}

pub fn read_process_rss_mb() -> Option<f32> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    parse_proc_status_rss_mb(&status)
}

pub fn parse_proc_status_rss_mb(content: &str) -> Option<f32> {
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: f32 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb / 1024.0);
        }
    }
    None
}

pub fn read_sbc_temperature_c() -> Option<f32> {
    for zone in [
        "/sys/class/thermal/thermal_zone0/temp",
        "/sys/class/hwmon/hwmon0/temp1_input",
    ] {
        if let Ok(raw) = fs::read_to_string(zone) {
            if let Ok(millideg) = raw.trim().parse::<f32>() {
                if millideg > 1000.0 {
                    return Some(millideg / 1000.0);
                } else if millideg > 0.0 {
                    return Some(millideg);
                }
            }
        }
    }
    None
}

pub fn read_meminfo_mb() -> Option<(u64, u64, f32)> {
    let content = fs::read_to_string("/proc/meminfo").ok()?;
    parse_meminfo_mb(&content)
}

pub fn parse_meminfo_mb(content: &str) -> Option<(u64, u64, f32)> {
    let mut total_kb: Option<u64> = None;
    let mut avail_kb: Option<u64> = None;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest.split_whitespace().next()?.parse().ok();
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest.split_whitespace().next()?.parse().ok();
        }
    }
    let total = total_kb?;
    let avail = avail_kb.unwrap_or(0).min(total);
    let used = total.saturating_sub(avail);
    let pct = if total > 0 {
        (used as f32 / total as f32) * 100.0
    } else {
        0.0
    };
    Some((total / 1024, used / 1024, pct))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn validates_and_sanitizes_queue_names() {
        assert_eq!(sanitize_queue_name("HP LaserJet M1005 MFP"), "HP_LaserJet_M1005_MFP");
        assert_eq!(sanitize_queue_name("  ///  "), "PrintBridge_Printer");
        assert!(validate_queue_name("HP_LaserJet_M1005").is_ok());
        assert!(validate_queue_name("../etc/passwd").is_err());
        assert!(validate_queue_name("queue;rm -rf /").is_err());
        assert!(validate_queue_name("-flag").is_err());
        assert!(validate_job_id("HP_M1005-12").is_ok());
        assert!(validate_job_id("12;id").is_err());
    }

    #[test]
    fn persists_deterministic_uuid_in_state_store() {
        let dir = TempDir::new().unwrap();
        let state_path = dir.path().join("state.json");

        let mut store = StateStore::load(&state_path);
        let first = store.get_or_create_uuid("HP_M1005", "03f0", "3b17", "ABC123", "HP M1005");
        store.save(&state_path).unwrap();

        let mut reloaded = StateStore::load(&state_path);
        let second = reloaded.get_or_create_uuid("HP_M1005", "03f0", "3b17", "ABC123", "HP M1005");
        assert_eq!(first, second);
        assert!(Uuid::parse_str(&first).is_ok());
    }

    #[test]
    fn parses_meminfo_correctly() {
        let sample = "MemTotal:        1024000 kB\nMemFree:          100000 kB\nMemAvailable:     512000 kB\n";
        let (total, used, pct) = parse_meminfo_mb(sample).unwrap();
        assert_eq!(total, 1000);
        assert_eq!(used, 500);
        assert!((pct - 50.0).abs() < 0.01);
    }
}
