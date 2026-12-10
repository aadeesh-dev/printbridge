use crate::config::{validate_job_id, validate_queue_name, AppConfig, PageSize};
use crate::quirks::DriverResolution;
use crate::usb::UsbPrinterDevice;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use tokio::process::Command;
use tracing::{info, warn};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QueueState {
    Idle,
    Printing,
    Paused,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrinterCapabilities {
    pub color_supported: bool,
    pub duplex_supported: bool,
    pub default_page_size: PageSize,
    pub supported_page_sizes: Vec<String>,
    pub max_dpi: u32,
}

impl Default for PrinterCapabilities {
    fn default() -> Self {
        Self {
            color_supported: false,
            duplex_supported: false,
            default_page_size: PageSize::A4,
            supported_page_sizes: vec!["A4".to_string(), "Letter".to_string()],
            max_dpi: 600,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrinterQueueInfo {
    pub name: String,
    pub state: QueueState,
    pub state_reason: String,
    pub device_uri: String,
    pub make_model: String,
    pub accepting_jobs: bool,
    pub capabilities: PrinterCapabilities,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrintJobInfo {
    pub id: String,
    pub queue: String,
    pub user: String,
    pub size_bytes: u64,
    pub title: String,
    pub state: String,
    pub submitted_at: String,
}

pub async fn list_queues(default_page_size: PageSize) -> Vec<PrinterQueueInfo> {
    let lpstat_p = Command::new("lpstat")
        .args(["-p", "-l"])
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();

    let lpstat_v = Command::new("lpstat")
        .args(["-v"])
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();

    let lpstat_a = Command::new("lpstat")
        .args(["-a"])
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();

    let mut queues = parse_lpstat_queues(&lpstat_p, &lpstat_v, &lpstat_a);
    for q in &mut queues {
        q.capabilities = detect_capabilities(&q.name, default_page_size).await;
        if let Some(make_model) = read_ppd_make_model(&q.name).await {
            q.make_model = make_model;
        } else if q.make_model.is_empty() {
            q.make_model = q.name.replace('_', " ");
        }
    }
    queues
}

pub fn parse_lpstat_queues(lpstat_p: &str, lpstat_v: &str, lpstat_a: &str) -> Vec<PrinterQueueInfo> {
    let mut uri_map: HashMap<String, String> = HashMap::new();
    for line in lpstat_v.lines() {
        // device for HP_M1005: usb://HP/LaserJet%20M1005?serial=...
        if let Some(rest) = line.strip_prefix("device for ") {
            if let Some((q, uri)) = rest.split_once(':') {
                uri_map.insert(q.trim().to_string(), uri.trim().to_string());
            }
        }
    }

    let mut accept_map: HashMap<String, bool> = HashMap::new();
    for line in lpstat_a.lines() {
        let mut parts = line.split_whitespace();
        if let Some(q) = parts.next() {
            let accepting =
                line.contains("accepting requests") && !line.contains("not accepting requests");
            accept_map.insert(q.to_string(), accepting);
        }
    }

    let mut queues = Vec::new();
    let mut current: Option<PrinterQueueInfo> = None;

    for line in lpstat_p.lines() {
        if let Some(rest) = line.strip_prefix("printer ") {
            if let Some(prev) = current.take() {
                queues.push(prev);
            }
            let name = rest.split_whitespace().next().unwrap_or("").to_string();
            if name.is_empty() {
                continue;
            }
            let lower = rest.to_ascii_lowercase();
            let state = if lower.contains("disabled") || lower.contains("paused") {
                QueueState::Paused
            } else if lower.contains("now printing") {
                QueueState::Printing
            } else if lower.contains("is idle") {
                QueueState::Idle
            } else {
                QueueState::Unknown
            };
            current = Some(PrinterQueueInfo {
                device_uri: uri_map.get(&name).cloned().unwrap_or_default(),
                accepting_jobs: accept_map.get(&name).copied().unwrap_or(true),
                name,
                state,
                state_reason: String::new(),
                make_model: String::new(),
                capabilities: PrinterCapabilities::default(),
            });
        } else if let Some(ref mut q) = current {
            let trimmed = line.trim();
            if let Some(reason) = trimmed.strip_prefix("Alerts:") {
                let r = reason.trim();
                if r != "none" && !r.is_empty() {
                    q.state_reason = r.to_string();
                }
            } else if let Some(desc) = trimmed.strip_prefix("Description:") {
                let d = desc.trim();
                if !d.is_empty() {
                    q.make_model = d.to_string();
                }
            }
        }
    }
    if let Some(last) = current.take() {
        queues.push(last);
    }

    // If lpstat -p was empty but -v had entries, synthesize entries
    if queues.is_empty() {
        for (name, uri) in uri_map {
            queues.push(PrinterQueueInfo {
                accepting_jobs: accept_map.get(&name).copied().unwrap_or(true),
                name,
                state: QueueState::Unknown,
                state_reason: String::new(),
                device_uri: uri,
                make_model: String::new(),
                capabilities: PrinterCapabilities::default(),
            });
        }
    }

    queues
}

async fn read_ppd_make_model(queue_name: &str) -> Option<String> {
    if validate_queue_name(queue_name).is_err() {
        return None;
    }
    let ppd_path = format!("/etc/cups/ppd/{queue_name}.ppd");
    let content = tokio::fs::read_to_string(&ppd_path).await.ok()?;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("*NickName:") {
            return Some(rest.trim().trim_matches('"').to_string());
        }
    }
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("*ModelName:") {
            return Some(rest.trim().trim_matches('"').to_string());
        }
    }
    None
}

pub async fn detect_capabilities(queue_name: &str, default_page_size: PageSize) -> PrinterCapabilities {
    if validate_queue_name(queue_name).is_err() {
        return PrinterCapabilities {
            default_page_size,
            ..Default::default()
        };
    }

    let Ok(out) = Command::new("lpoptions")
        .args(["-p", queue_name, "-l"])
        .output()
        .await
    else {
        return PrinterCapabilities {
            default_page_size,
            ..Default::default()
        };
    };

    if !out.status.success() {
        return PrinterCapabilities {
            default_page_size,
            ..Default::default()
        };
    }

    let text = String::from_utf8_lossy(&out.stdout);
    parse_lpoptions_capabilities(&text, default_page_size)
}

pub fn parse_lpoptions_capabilities(text: &str, fallback_page_size: PageSize) -> PrinterCapabilities {
    let mut caps = PrinterCapabilities {
        default_page_size: fallback_page_size,
        ..Default::default()
    };

    for line in text.lines() {
        let Some((key_part, values_part)) = line.split_once(':') else {
            continue;
        };
        let key_lower = key_part.to_ascii_lowercase();
        let tokens: Vec<&str> = values_part.split_whitespace().collect();

        if key_lower.starts_with("duplex/") {
            let has_duplex_mode = tokens.iter().any(|t| {
                let clean = t.trim_start_matches('*');
                clean.eq_ignore_ascii_case("DuplexNoTumble")
                    || clean.eq_ignore_ascii_case("DuplexTumble")
                    || clean.eq_ignore_ascii_case("two-sided-long-edge")
            });
            caps.duplex_supported = has_duplex_mode;
        } else if key_lower.starts_with("pagesize/") || key_lower.starts_with("media/") {
            let mut sizes = Vec::new();
            for tok in &tokens {
                if let Some(stripped) = tok.strip_prefix('*') {
                    caps.default_page_size = PageSize::from_str_lossy(stripped);
                    sizes.push(stripped.to_string());
                } else {
                    sizes.push((*tok).to_string());
                }
            }
            if !sizes.is_empty() {
                caps.supported_page_sizes = sizes;
            }
        } else if key_lower.starts_with("colormodel/") || key_lower.starts_with("print-color-mode/") {
            let has_color = tokens.iter().any(|t| {
                let clean = t.trim_start_matches('*').to_ascii_lowercase();
                clean.contains("rgb") || clean.contains("cmyk") || clean == "color"
            });
            caps.color_supported = has_color;
        } else if key_lower.starts_with("resolution/") {
            let mut max_dpi = 300u32;
            for tok in &tokens {
                let clean = tok.trim_start_matches('*');
                if let Some(num_str) = clean.split(|c: char| !c.is_ascii_digit()).find(|s| !s.is_empty()) {
                    if let Ok(dpi) = num_str.parse::<u32>() {
                        if (150..=4800).contains(&dpi) && dpi > max_dpi {
                            max_dpi = dpi;
                        }
                    }
                }
            }
            caps.max_dpi = max_dpi;
        }
    }

    caps
}

pub async fn list_jobs() -> Vec<PrintJobInfo> {
    let mut jobs = Vec::new();
    let Ok(out) = Command::new("lpstat")
        .args(["-W", "not-completed", "-o"])
        .output()
        .await
    else {
        return jobs;
    };
    if !out.status.success() {
        return jobs;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    jobs.extend(parse_lpstat_jobs(&stdout, "active"));
    jobs
}

pub fn parse_lpstat_jobs(text: &str, default_state: &str) -> Vec<PrintJobInfo> {
    let mut jobs = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Example: HP_LaserJet_M1005-42   pi   102400   Thu 10 Dec 2026 11:30:00 PM IST
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() < 4 {
            continue;
        }
        let id = parts[0].to_string();
        let queue = id
            .rsplit_once('-')
            .map(|(q, _)| q.to_string())
            .unwrap_or_else(|| id.clone());
        let user = parts[1].to_string();
        let size_bytes = parts[2].parse::<u64>().unwrap_or(0);
        let submitted_at = parts[3..].join(" ");
        jobs.push(PrintJobInfo {
            id,
            queue,
            user,
            size_bytes,
            title: "Print Job".to_string(),
            state: default_state.to_string(),
            submitted_at,
        });
    }
    jobs
}

pub async fn enable_queue(queue_name: &str) -> Result<()> {
    validate_queue_name(queue_name)?;
    let _ = Command::new("cupsaccept").arg(queue_name).status().await;
    let status = Command::new("cupsenable")
        .arg(queue_name)
        .status()
        .await
        .context("failed to execute cupsenable")?;
    if !status.success() {
        bail!("cupsenable exited with non-zero status for {queue_name}");
    }
    Ok(())
}

pub async fn print_test_page(queue_name: &str) -> Result<String> {
    validate_queue_name(queue_name)?;
    let test_ps = "/usr/share/cups/data/testprint";
    let fallback_ps = "/usr/share/cups/data/default-testpage.pdf";
    let file_to_print = if Path::new(test_ps).exists() {
        test_ps
    } else if Path::new(fallback_ps).exists() {
        fallback_ps
    } else {
        // Generate minimal valid PostScript test page in /tmp
        let custom = "/tmp/printbridge-testpage.ps";
        let ps_body = format!(
            "%!PS-Adobe-3.0\n/Helvetica findfont 18 scalefont setfont\n72 720 moveto\n(PrintBridge Test Page - Queue: {queue_name}) show\nshowpage\n"
        );
        tokio::fs::write(custom, ps_body.as_bytes()).await?;
        custom
    };

    let out = Command::new("lp")
        .args(["-d", queue_name, "-t", "PrintBridge Test Page", file_to_print])
        .output()
        .await
        .context("failed to run lp")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("lp failed: {stderr}");
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub async fn cancel_job(job_id: &str) -> Result<()> {
    validate_job_id(job_id)?;
    let out = Command::new("cancel")
        .arg(job_id)
        .output()
        .await
        .context("failed to execute cancel")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("cancel {job_id} failed: {stderr}");
    }
    Ok(())
}

pub async fn purge_all_jobs() -> Result<Vec<String>> {
    let cancel_out = Command::new("cancel")
        .args(["-a", "-x"])
        .output()
        .await
        .context("failed to execute cancel -a -x")?;
    if !cancel_out.status.success() {
        let stderr = String::from_utf8_lossy(&cancel_out.stderr);
        warn!(%stderr, "cancel -a -x returned non-zero status");
    }

    let queues = list_queues(PageSize::A4).await;
    let mut reenabled = Vec::new();
    for q in queues {
        if enable_queue(&q.name).await.is_ok() {
            reenabled.push(q.name);
        }
    }
    Ok(reenabled)
}

/// Discovers available CUPS backend URIs via `lpinfo -v`, filtering out broken HPLIP `hp:/` URIs
/// when requested by a quirk profile.
pub async fn discover_backend_uri(
    device: &UsbPrinterDevice,
    avoid_backends: &[String],
    prefer_ipp_usb: bool,
) -> Option<String> {
    let out = Command::new("lpinfo").args(["-v"]).output().await.ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut candidates = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let _class = parts.next();
        if let Some(uri) = parts.next() {
            candidates.push(uri.to_string());
        }
    }

    if prefer_ipp_usb {
        if let Some(ipp) = candidates
            .iter()
            .find(|u| u.starts_with("ipp://localhost:60000") || u.starts_with("ipp://127.0.0.1:60000"))
        {
            return Some(ipp.clone());
        }
    }

    let filtered: Vec<&String> = candidates
        .iter()
        .filter(|uri| !avoid_backends.iter().any(|bad| uri.starts_with(bad)))
        .collect();

    // Exact serial match on `usb://` backend
    if !device.serial.is_empty() {
        if let Some(uri) = filtered
            .iter()
            .find(|u| u.starts_with("usb://") && u.contains(&device.serial))
        {
            return Some((*uri).clone());
        }
    }

    // Model substring match on `usb://` backend
    let prod_compact = device.product.replace(' ', "%20");
    if !prod_compact.is_empty() {
        if let Some(uri) = filtered
            .iter()
            .find(|u| u.starts_with("usb://") && u.to_ascii_lowercase().contains(&prod_compact.to_ascii_lowercase()))
        {
            return Some((*uri).clone());
        }
    }

    filtered.into_iter().find(|u| u.starts_with("usb://")).cloned()
}

pub async fn find_matching_ppd(patterns: &[String]) -> Option<String> {
    let out = Command::new("lpinfo").args(["-m"]).output().await.ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for pat in patterns {
        let pat_low = pat.to_ascii_lowercase();
        for line in text.lines() {
            if line.to_ascii_lowercase().contains(&pat_low) {
                if let Some(ppd) = line.split_whitespace().next() {
                    return Some(ppd.to_string());
                }
            }
        }
    }
    None
}

/// Provisions a detected USB printer into CUPS using its resolved driver strategy.
pub async fn provision_printer(
    device: &UsbPrinterDevice,
    resolution: &DriverResolution,
    config: &AppConfig,
) -> Result<String> {
    let queue_name = device.suggested_queue_name.clone();
    validate_queue_name(&queue_name)?;

    match resolution {
        DriverResolution::IppUsbDriverless {
            recommended_packages,
            ppd_target,
            ..
        } => {
            if config.auto_install_drivers {
                ensure_apt_packages(recommended_packages).await;
                let _ = Command::new("systemctl")
                    .args(["enable", "--now", "ipp-usb"])
                    .status()
                    .await;
            }
            let uri = discover_backend_uri(device, &[], true)
                .await
                .unwrap_or_else(|| "ipp://localhost:60000/ipp/print".to_string());
            run_lpadmin(&queue_name, &uri, ppd_target, &device.display_name(), config.default_page_size).await?;
        }
        DriverResolution::QuirkMatched { profile, .. } => {
            if config.auto_install_drivers && !profile.apt_packages.is_empty() {
                ensure_apt_packages(&profile.apt_packages).await;
            }
            if profile.requires_firmware {
                if let Some(ref fw_cmd) = profile.firmware_command {
                    upload_firmware_if_present(fw_cmd).await;
                }
            }
            let uri = discover_backend_uri(device, &profile.avoid_backends, false)
                .await
                .unwrap_or_else(|| {
                    if device.serial.is_empty() {
                        format!("usb://{}/{}", profile.manufacturer, profile.model.replace(' ', "%20"))
                    } else {
                        format!(
                            "usb://{}/{}?serial={}",
                            profile.manufacturer,
                            profile.model.replace(' ', "%20"),
                            device.serial
                        )
                    }
                });

            let ppd = find_matching_ppd(&profile.ppd_patterns)
                .await
                .unwrap_or_else(|| "everywhere".to_string());
            run_lpadmin(&queue_name, &uri, &ppd, &device.display_name(), config.default_page_size).await?;
        }
        DriverResolution::PpdFallback { search_terms, .. } => {
            let uri = discover_backend_uri(device, &[], false)
                .await
                .context("could not locate USB backend URI for unknown printer")?;
            let ppd = find_matching_ppd(search_terms)
                .await
                .unwrap_or_else(|| "everywhere".to_string());
            run_lpadmin(&queue_name, &uri, &ppd, &device.display_name(), config.default_page_size).await?;
        }
    }

    let _ = enable_queue(&queue_name).await;
    Ok(queue_name)
}

async fn run_lpadmin(
    queue_name: &str,
    device_uri: &str,
    ppd_model: &str,
    description: &str,
    page_size: PageSize,
) -> Result<()> {
    info!(queue = queue_name, uri = device_uri, model = ppd_model, "provisioning CUPS queue");
    let out = Command::new("lpadmin")
        .args([
            "-p",
            queue_name,
            "-E",
            "-v",
            device_uri,
            "-m",
            ppd_model,
            "-D",
            description,
            "-L",
            "PrintBridge Server",
            "-o",
            "printer-is-shared=true",
            "-o",
            "printer-error-policy=retry-job",
            "-o",
            "pdftops-renderer-default=pdftops",
            "-o",
            &format!("PageSize={}", page_size.as_str()),
        ])
        .output()
        .await
        .context("failed to execute lpadmin")?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("lpadmin failed for {queue_name}: {stderr}");
    }
    Ok(())
}

async fn ensure_apt_packages(packages: &[String]) {
    if packages.is_empty() || Path::new("/usr/bin/apt-get").not_exists_or_false() {
        return;
    }
    // Check if all packages are already installed via dpkg-query
    let mut missing = Vec::new();
    for pkg in packages {
        if !pkg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_')
        {
            continue;
        }
        let ok = Command::new("dpkg-query")
            .args(["-W", "-f=${Status}", pkg])
            .output()
            .await
            .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("install ok installed"))
            .unwrap_or(false);
        if !ok {
            missing.push(pkg.clone());
        }
    }
    if missing.is_empty() {
        return;
    }
    info!(?missing, "installing required printer driver packages via apt-get");
    let _ = Command::new("apt-get").args(["update", "-qq"]).status().await;
    let mut args = vec!["install", "-y", "--no-install-recommends"];
    for pkg in &missing {
        args.push(pkg.as_str());
    }
    let _ = Command::new("apt-get")
        .env("DEBIAN_FRONTEND", "noninteractive")
        .args(&args)
        .status()
        .await;
}

trait PathExt {
    fn not_exists_or_false(&self) -> bool;
}
impl PathExt for Path {
    fn not_exists_or_false(&self) -> bool {
        !self.exists()
    }
}

async fn upload_firmware_if_present(fw_cmd: &str) {
    // Expected format: "arm2hpdl /usr/share/foo2zjs/firmware/sihp1020.img"
    let mut parts = fw_cmd.split_whitespace();
    let Some(bin) = parts.next() else {
        return;
    };
    let Some(img_path) = parts.next() else {
        return;
    };
    if bin != "arm2hpdl" || !Path::new(img_path).exists() {
        return;
    }
    let Ok(out) = Command::new("arm2hpdl").arg(img_path).output().await else {
        return;
    };
    if !out.status.success() || out.stdout.is_empty() {
        return;
    }
    // Write firmware blob to active /dev/usb/lp* device nodes safely
    for idx in 0..4 {
        let lp_node = format!("/dev/usb/lp{idx}");
        if Path::new(&lp_node).exists() {
            if let Err(err) = tokio::fs::write(&lp_node, &out.stdout).await {
                warn!(path = %lp_node, %err, "failed to upload firmware to USB lp device");
            } else {
                info!(path = %lp_node, firmware = img_path, "uploaded printer firmware via arm2hpdl");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lpstat_queues_and_jobs() {
        let p = "printer HP_M1005 is idle.  enabled since Thu 10 Dec 2026\n\tDescription: HP LaserJet M1005\n\tAlerts: none\nprinter Canon_LBP2900 disabled since Thu 10 Dec 2026\n\tAlerts: usb-offline\n";
        let v = "device for HP_M1005: usb://HP/LaserJet%20M1005?serial=123\ndevice for Canon_LBP2900: usb://Canon/LBP2900\n";
        let a = "HP_M1005 accepting requests since Thu 10 Dec 2026\nCanon_LBP2900 not accepting requests since Thu 10 Dec 2026\n";

        let queues = parse_lpstat_queues(p, v, a);
        assert_eq!(queues.len(), 2);
        assert_eq!(queues[0].name, "HP_M1005");
        assert_eq!(queues[0].state, QueueState::Idle);
        assert!(queues[0].accepting_jobs);
        assert_eq!(queues[1].state, QueueState::Paused);
        assert!(!queues[1].accepting_jobs);
        assert_eq!(queues[1].state_reason, "usb-offline");

        let jobs_out = "HP_M1005-42   pi   102400   Thu 10 Dec 2026 11:30:00 PM IST\n";
        let jobs = parse_lpstat_jobs(jobs_out, "active");
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, "HP_M1005-42");
        assert_eq!(jobs[0].queue, "HP_M1005");
        assert_eq!(jobs[0].size_bytes, 102400);
    }

    #[test]
    fn parses_lpoptions_capabilities() {
        let lpoptions_out = "\
PageSize/Media Size: *A4 Letter Legal\n\
Duplex/2-Sided Printing: *None DuplexNoTumble DuplexTumble\n\
ColorModel/Color Mode: *Gray RGB\n\
Resolution/Output Resolution: *600dpi 1200dpi\n";
        let caps = parse_lpoptions_capabilities(lpoptions_out, PageSize::Letter);
        assert_eq!(caps.default_page_size, PageSize::A4);
        assert!(caps.duplex_supported);
        assert!(caps.color_supported);
        assert_eq!(caps.max_dpi, 1200);
        assert!(caps.supported_page_sizes.contains(&"Letter".to_string()));
    }
}
