use crate::airprint::{AVAHI_CONF_PATH, AVAHI_SERVICES_DIR, CUPSD_CONF_PATH};
use crate::config::{atomic_write, read_meminfo_mb, AppConfig, PageSize};
use crate::network::detect_network_info;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Instant;
use tokio::process::Command;
use tracing::{info, warn};

const GS_BIN: &str = "/usr/bin/gs";
const GS_REAL: &str = "/usr/bin/gs.real";
const USBLP_BLACKLIST_PATH: &str = "/etc/modprobe.d/blacklist-usblp.conf";
const WIFI_POWERSAVE_UNIT_PATH: &str = "/etc/systemd/system/printbridge-wifi-powersave.service";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub id: String,
    pub name: String,
    pub status: CheckStatus,
    pub detail: String,
    pub fixed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HardeningSummary {
    pub gs_bbox_fast_path: bool,
    pub usblp_unlinked: bool,
    pub usb_autosuspend_off: bool,
    pub wifi_powersave_off: bool,
    pub avahi_airprint_active: bool,
}

pub fn read_hardening_summary(wifi_interfaces: &[String]) -> HardeningSummary {
    let gs_bbox_fast_path = Path::new(GS_REAL).exists();
    let usblp_loaded = fs::read_to_string("/proc/modules")
        .map(|m| m.lines().any(|l| l.starts_with("usblp ")))
        .unwrap_or(false);
    let usblp_unlinked = !usblp_loaded && Path::new(USBLP_BLACKLIST_PATH).exists();

    let usb_autosuspend_off = fs::read_to_string("/sys/module/usbcore/parameters/autosuspend")
        .map(|s| s.trim() == "-1")
        .unwrap_or(false);

    let wifi_powersave_off =
        wifi_interfaces.is_empty() || Path::new(WIFI_POWERSAVE_UNIT_PATH).exists();

    let avahi_airprint_active = fs::read_dir(AVAHI_SERVICES_DIR)
        .ok()
        .map(|entries| {
            entries.flatten().any(|e| {
                let n = e.file_name().to_string_lossy().to_string();
                n.starts_with("PrintBridge-") && n.ends_with(".service")
            })
        })
        .unwrap_or(false);

    HardeningSummary {
        gs_bbox_fast_path,
        usblp_unlinked,
        usb_autosuspend_off,
        wifi_powersave_off,
        avahi_airprint_active,
    }
}

pub fn is_low_ram_or_arm() -> bool {
    let is_arm = matches!(std::env::consts::ARCH, "arm" | "aarch64");
    let low_ram = read_meminfo_mb()
        .map(|(total_mb, _, _)| total_mb <= 2048)
        .unwrap_or(false);
    is_arm || low_ram
}

pub fn should_enable_fast_bbox(config: &AppConfig) -> bool {
    config.fast_bbox.unwrap_or_else(is_low_ram_or_arm)
}

/// Generates a POSIX `/bin/sh` wrapper for `/usr/bin/gs` that intercepts `-sDEVICE=bbox`
/// and immediately emits exact PageSize bounding boxes while forwarding all rasterization
/// commands straight to `/usr/bin/gs.real`.
pub fn generate_gs_bbox_wrapper(page_size: PageSize) -> String {
    let (w, h) = page_size.bbox_dims();
    format!(
        r#"#!/bin/sh
# Managed by PrintBridge: fast Ghostscript bbox wrapper for ARM / low-RAM SBCs
for arg in "$@"; do
  case "$arg" in
    -sDEVICE=bbox)
      printf '%s\n' '%%BoundingBox: 0 0 {w} {h}' >&2
      printf '%s\n' '%%HiResBoundingBox: 0.000000 0.000000 {w}.000000 {h}.000000' >&2
      exit 0
      ;;
  esac
done
exec /usr/bin/gs.real "$@"
"#
    )
}

pub async fn install_gs_bbox_wrapper(page_size: PageSize) -> Result<bool> {
    if !Path::new(GS_BIN).exists() && !Path::new(GS_REAL).exists() {
        return Ok(false);
    }

    // Check if dpkg-divert is already active for /usr/bin/gs
    let diverted = Command::new("dpkg-divert")
        .args(["--list", GS_BIN])
        .output()
        .await
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(GS_REAL))
        .unwrap_or(false);

    if !diverted {
        if Path::new("/usr/bin/dpkg-divert").exists() {
            let status = Command::new("dpkg-divert")
                .args(["--add", "--rename", "--divert", GS_REAL, GS_BIN])
                .status()
                .await
                .context("failed to execute dpkg-divert")?;
            if !status.success() {
                warn!("dpkg-divert returned non-zero status");
            }
        } else if Path::new(GS_BIN).exists() && !Path::new(GS_REAL).exists() {
            fs::rename(GS_BIN, GS_REAL)?;
        }
    }

    let script = generate_gs_bbox_wrapper(page_size);
    atomic_write(Path::new(GS_BIN), script.as_bytes())?;
    let mut perms = fs::metadata(GS_BIN)?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(GS_BIN, perms)?;
    info!(page_size = page_size.as_str(), "installed fast Ghostscript bbox wrapper");
    Ok(true)
}

pub async fn remove_gs_bbox_wrapper() -> Result<bool> {
    if !Path::new(GS_REAL).exists() {
        return Ok(false);
    }
    if Path::new(GS_BIN).exists() {
        let _ = fs::remove_file(GS_BIN);
    }
    if Path::new("/usr/bin/dpkg-divert").exists() {
        let _ = Command::new("dpkg-divert")
            .args(["--remove", "--rename", GS_BIN])
            .status()
            .await;
    } else {
        fs::rename(GS_REAL, GS_BIN)?;
    }
    Ok(true)
}

pub async fn apply_usblp_blacklist() -> Result<()> {
    let body = "# Managed by PrintBridge: allow CUPS libusb backend exclusive USB access\nblacklist usblp\ninstall usblp /bin/true\n";
    atomic_write(Path::new(USBLP_BLACKLIST_PATH), body.as_bytes())?;
    let _ = Command::new("modprobe").args(["-r", "usblp"]).status().await;
    Ok(())
}

pub fn patch_boot_cmdline(existing: &str) -> String {
    let tokens: Vec<&str> = existing.split_whitespace().collect();
    if tokens.contains(&"usbcore.autosuspend=-1") {
        return existing.to_string();
    }
    let mut filtered: Vec<&str> = tokens
        .into_iter()
        .filter(|t| !t.starts_with("usbcore.autosuspend="))
        .collect();
    filtered.push("usbcore.autosuspend=-1");
    let mut out = filtered.join(" ");
    out.push('\n');
    out
}

pub fn disable_usb_autosuspend() -> Result<bool> {
    let mut modified = false;
    let param_path = Path::new("/sys/module/usbcore/parameters/autosuspend");
    if param_path.exists() && fs::write(param_path, "-1\n").is_ok() {
        modified = true;
    }

    if let Ok(entries) = fs::read_dir("/sys/bus/usb/devices") {
        for entry in entries.flatten() {
            let pwr = entry.path().join("power/control");
            if pwr.exists() {
                let _ = fs::write(pwr, "on\n");
            }
        }
    }

    for cmdline in ["/boot/firmware/cmdline.txt", "/boot/cmdline.txt"] {
        let p = Path::new(cmdline);
        if p.exists() {
            let current = fs::read_to_string(p)?;
            let patched = patch_boot_cmdline(&current);
            if patched != current {
                atomic_write(p, patched.as_bytes())?;
                modified = true;
            }
        }
    }
    Ok(modified)
}

pub async fn install_wifi_powersave_service(wifi_ifaces: &[String]) -> Result<bool> {
    if wifi_ifaces.is_empty() {
        return Ok(false);
    }
    let exec_lines: Vec<String> = wifi_ifaces
        .iter()
        .filter(|iface| iface.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .map(|iface| {
            format!(
                "ExecStart=/bin/sh -c 'if command -v iw >/dev/null 2>&1; then iw dev {iface} set power_save off || true; elif command -v iwconfig >/dev/null 2>&1; then iwconfig {iface} power off || true; fi'"
            )
        })
        .collect();

    if exec_lines.is_empty() {
        return Ok(false);
    }

    let unit = format!(
        "[Unit]\nDescription=PrintBridge Wi-Fi Power-Save Disable\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nType=oneshot\nRemainAfterExit=yes\n{}\n\n[Install]\nWantedBy=multi-user.target\n",
        exec_lines.join("\n")
    );

    atomic_write(Path::new(WIFI_POWERSAVE_UNIT_PATH), unit.as_bytes())?;
    let _ = Command::new("systemctl").args(["daemon-reload"]).status().await;
    let _ = Command::new("systemctl")
        .args(["enable", "--now", "printbridge-wifi-powersave.service"])
        .status()
        .await;
    Ok(true)
}

pub async fn revert_all_hardening() -> Result<Vec<String>> {
    let mut actions = Vec::new();
    if remove_gs_bbox_wrapper().await.unwrap_or(false) {
        actions.push("Reverted dpkg-divert Ghostscript wrapper (/usr/bin/gs)".to_string());
    }
    if Path::new(USBLP_BLACKLIST_PATH).exists() && fs::remove_file(USBLP_BLACKLIST_PATH).is_ok() {
        actions.push("Removed /etc/modprobe.d/blacklist-usblp.conf".to_string());
    }
    if Path::new(WIFI_POWERSAVE_UNIT_PATH).exists() {
        let _ = Command::new("systemctl")
            .args(["disable", "--now", "printbridge-wifi-powersave.service"])
            .status()
            .await;
        if fs::remove_file(WIFI_POWERSAVE_UNIT_PATH).is_ok() {
            let _ = Command::new("systemctl").args(["daemon-reload"]).status().await;
            actions.push("Removed printbridge-wifi-powersave.service".to_string());
        }
    }
    Ok(actions)
}

pub async fn apply_all_hardening(config: &AppConfig) -> Result<Vec<String>> {
    let mut actions = Vec::new();

    if apply_usblp_blacklist().await.is_ok() {
        actions.push("Blacklisted usblp kernel module".to_string());
    }
    if disable_usb_autosuspend().unwrap_or(false) {
        actions.push("Disabled USB autosuspend (live + boot cmdline)".to_string());
    }
    if should_enable_fast_bbox(config) && install_gs_bbox_wrapper(config.default_page_size).await.unwrap_or(false) {
        actions.push(format!(
            "Installed Ghostscript bbox fast-path wrapper ({})",
            config.default_page_size.as_str()
        ));
    }

    let net = detect_network_info().await;
    if install_wifi_powersave_service(&net.wifi_interfaces)
        .await
        .unwrap_or(false)
    {
        actions.push(format!(
            "Disabled Wi-Fi power_save on {:?}",
            net.wifi_interfaces
        ));
    }

    Ok(actions)
}

pub async fn run_doctor(config: &AppConfig, fix: bool) -> Vec<DoctorCheck> {
    let mut checks = Vec::new();
    let net = detect_network_info().await;

    // 1. usblp blacklist & loaded state
    let usblp_loaded = fs::read_to_string("/proc/modules")
        .map(|m| m.lines().any(|l| l.starts_with("usblp ")))
        .unwrap_or(false);
    let blacklist_exists = Path::new(USBLP_BLACKLIST_PATH).exists();
    if !usblp_loaded && blacklist_exists {
        checks.push(DoctorCheck {
            id: "usblp".to_string(),
            name: "Kernel usblp isolation".to_string(),
            status: CheckStatus::Pass,
            detail: "usblp is blacklisted and not loaded".to_string(),
            fixed: false,
        });
    } else if fix && apply_usblp_blacklist().await.is_ok() {
        checks.push(DoctorCheck {
            id: "usblp".to_string(),
            name: "Kernel usblp isolation".to_string(),
            status: CheckStatus::Pass,
            detail: "Blacklisted and unloaded usblp".to_string(),
            fixed: true,
        });
    } else {
        checks.push(DoctorCheck {
            id: "usblp".to_string(),
            name: "Kernel usblp isolation".to_string(),
            status: if usblp_loaded { CheckStatus::Fail } else { CheckStatus::Warn },
            detail: format!("usblp_loaded={usblp_loaded}, blacklist_file={blacklist_exists}"),
            fixed: false,
        });
    }

    // 2. USB autosuspend
    let autosuspend_val = fs::read_to_string("/sys/module/usbcore/parameters/autosuspend")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".to_string());
    if autosuspend_val == "-1" {
        checks.push(DoctorCheck {
            id: "usb_autosuspend".to_string(),
            name: "USB autosuspend lock".to_string(),
            status: CheckStatus::Pass,
            detail: "usbcore.autosuspend=-1".to_string(),
            fixed: false,
        });
    } else if fix && disable_usb_autosuspend().unwrap_or(false) {
        checks.push(DoctorCheck {
            id: "usb_autosuspend".to_string(),
            name: "USB autosuspend lock".to_string(),
            status: CheckStatus::Pass,
            detail: "Disabled USB autosuspend (-1)".to_string(),
            fixed: true,
        });
    } else {
        checks.push(DoctorCheck {
            id: "usb_autosuspend".to_string(),
            name: "USB autosuspend lock".to_string(),
            status: CheckStatus::Warn,
            detail: format!("Current autosuspend={autosuspend_val} (expected -1)"),
            fixed: false,
        });
    }

    // 3. Wi-Fi power_save
    if net.wifi_interfaces.is_empty() {
        checks.push(DoctorCheck {
            id: "wifi_powersave".to_string(),
            name: "Wi-Fi power-save lock".to_string(),
            status: CheckStatus::Pass,
            detail: "No wireless interfaces detected (wired/VM host)".to_string(),
            fixed: false,
        });
    } else {
        let mut ps_on = false;
        for iface in &net.wifi_interfaces {
            if let Ok(out) = Command::new("iw").args(["dev", iface, "get", "power_save"]).output().await {
                let txt = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
                if txt.contains("power save: on") {
                    ps_on = true;
                }
            }
        }
        if !ps_on && Path::new(WIFI_POWERSAVE_UNIT_PATH).exists() {
            checks.push(DoctorCheck {
                id: "wifi_powersave".to_string(),
                name: "Wi-Fi power-save lock".to_string(),
                status: CheckStatus::Pass,
                detail: format!("Power save disabled on {:?}", net.wifi_interfaces),
                fixed: false,
            });
        } else if fix && install_wifi_powersave_service(&net.wifi_interfaces).await.unwrap_or(false) {
            checks.push(DoctorCheck {
                id: "wifi_powersave".to_string(),
                name: "Wi-Fi power-save lock".to_string(),
                status: CheckStatus::Pass,
                detail: format!("Installed & enabled power-save lock on {:?}", net.wifi_interfaces),
                fixed: true,
            });
        } else {
            checks.push(DoctorCheck {
                id: "wifi_powersave".to_string(),
                name: "Wi-Fi power-save lock".to_string(),
                status: CheckStatus::Warn,
                detail: format!("Wi-Fi power_save may be enabled on {:?}", net.wifi_interfaces),
                fixed: false,
            });
        }
    }

    // 4. Ghostscript diversion & bbox latency benchmark
    let gs_diverted = Path::new(GS_REAL).exists();
    if gs_diverted {
        let start = Instant::now();
        let _ = Command::new(GS_BIN)
            .args(["-q", "-dNOPAUSE", "-dBATCH", "-sDEVICE=bbox", "-"])
            .stdin(std::process::Stdio::null())
            .output()
            .await;
        let elapsed_ms = start.elapsed().as_millis();
        checks.push(DoctorCheck {
            id: "gs_bbox".to_string(),
            name: "Ghostscript bbox fast-path".to_string(),
            status: CheckStatus::Pass,
            detail: format!("dpkg-divert active ({GS_REAL}); bbox probe took {elapsed_ms} ms"),
            fixed: false,
        });
    } else if fix && should_enable_fast_bbox(config) && install_gs_bbox_wrapper(config.default_page_size).await.unwrap_or(false) {
        checks.push(DoctorCheck {
            id: "gs_bbox".to_string(),
            name: "Ghostscript bbox fast-path".to_string(),
            status: CheckStatus::Pass,
            detail: "Installed dpkg-divert Ghostscript bbox wrapper".to_string(),
            fixed: true,
        });
    } else {
        checks.push(DoctorCheck {
            id: "gs_bbox".to_string(),
            name: "Ghostscript bbox fast-path".to_string(),
            status: if should_enable_fast_bbox(config) {
                CheckStatus::Warn
            } else {
                CheckStatus::Pass
            },
            detail: if Path::new(GS_BIN).exists() {
                "Ghostscript wrapper not installed".to_string()
            } else {
                "Ghostscript binary not present on this host".to_string()
            },
            fixed: false,
        });
    }

    // 5. CUPS cupsd.conf directives
    if let Ok(cupsd) = fs::read_to_string(CUPSD_CONF_PATH) {
        let has_alias = cupsd.contains("ServerAlias *");
        let has_proto = cupsd.contains("BrowseLocalProtocols none");
        let has_idle = cupsd.contains("IdleExitTimeout 0");
        if has_alias && has_proto && has_idle {
            checks.push(DoctorCheck {
                id: "cupsd_conf".to_string(),
                name: "CUPS 24/7 & AirPrint config".to_string(),
                status: CheckStatus::Pass,
                detail: "IdleExitTimeout 0, ServerAlias *, BrowseLocalProtocols none active".to_string(),
                fixed: false,
            });
        } else if fix && crate::airprint::apply_cupsd_and_avahi_configs().is_ok() {
            checks.push(DoctorCheck {
                id: "cupsd_conf".to_string(),
                name: "CUPS 24/7 & AirPrint config".to_string(),
                status: CheckStatus::Pass,
                detail: "Patched /etc/cups/cupsd.conf".to_string(),
                fixed: true,
            });
        } else {
            checks.push(DoctorCheck {
                id: "cupsd_conf".to_string(),
                name: "CUPS 24/7 & AirPrint config".to_string(),
                status: CheckStatus::Fail,
                detail: format!("ServerAlias={has_alias}, BrowseLocalProtocols_none={has_proto}, IdleExitTimeout_0={has_idle}"),
                fixed: false,
            });
        }
    } else {
        checks.push(DoctorCheck {
            id: "cupsd_conf".to_string(),
            name: "CUPS 24/7 & AirPrint config".to_string(),
            status: CheckStatus::Warn,
            detail: "/etc/cups/cupsd.conf not found (CUPS not installed)".to_string(),
            fixed: false,
        });
    }

    // 6. Avahi daemon & XML validation
    let avahi_conf_ok = fs::read_to_string(AVAHI_CONF_PATH)
        .map(|c| c.contains("use-ipv6=no") && c.contains("tailscale0"))
        .unwrap_or(false);
    let service_count = fs::read_dir(AVAHI_SERVICES_DIR)
        .ok()
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().to_string();
                    n.starts_with("PrintBridge-") && n.ends_with(".service")
                })
                .count()
        })
        .unwrap_or(0);
    checks.push(DoctorCheck {
        id: "avahi".to_string(),
        name: "Avahi AirPrint mDNS".to_string(),
        status: if avahi_conf_ok { CheckStatus::Pass } else { CheckStatus::Warn },
        detail: format!("avahi-daemon.conf_hardened={avahi_conf_ok}, active_airprint_services={service_count}"),
        fixed: false,
    });

    // 7. Tailscale VPN detection
    checks.push(DoctorCheck {
        id: "tailscale".to_string(),
        name: "Tailscale Mesh Bridge".to_string(),
        status: CheckStatus::Pass,
        detail: match (&net.tailscale_ip, &net.tailscale_fqdn) {
            (Some(ip), Some(fqdn)) => format!("Connected: {ip} ({fqdn})"),
            (Some(ip), None) => format!("Connected: {ip}"),
            _ => "Not connected (LAN-only mode)".to_string(),
        },
        fixed: false,
    });

    checks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_gs_bbox_wrapper_for_a4_and_letter() {
        let a4 = generate_gs_bbox_wrapper(PageSize::A4);
        assert!(a4.starts_with("#!/bin/sh"));
        assert!(a4.contains("-sDEVICE=bbox)"));
        assert!(a4.contains("0 0 595 842"));
        assert!(a4.contains("0.000000 0.000000 595.000000 842.000000"));
        assert!(a4.contains("exec /usr/bin/gs.real \"$@\""));

        let letter = generate_gs_bbox_wrapper(PageSize::Letter);
        assert!(letter.contains("0 0 612 792"));
        assert!(letter.contains("0.000000 0.000000 612.000000 792.000000"));
    }

    #[test]
    fn executes_generated_gs_wrapper_for_bbox() {
        use std::process::Command as StdCommand;
        let tmp = tempfile::TempDir::new().unwrap();
        let wrapper_path = tmp.path().join("gs");
        fs::write(&wrapper_path, generate_gs_bbox_wrapper(PageSize::A4)).unwrap();
        let mut perms = fs::metadata(&wrapper_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&wrapper_path, perms).unwrap();

        let out = StdCommand::new(&wrapper_path)
            .args(["-q", "-dNOPAUSE", "-dBATCH", "-sDEVICE=bbox", "input.pdf"])
            .output()
            .unwrap();
        assert!(out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("%%BoundingBox: 0 0 595 842"));
        assert!(stderr.contains("%%HiResBoundingBox: 0.000000 0.000000 595.000000 842.000000"));
    }

    #[test]
    fn patches_boot_cmdline_idempotently() {
        let orig = "console=serial0,115200 root=PARTUUID=1234 rootwait\n";
        let once = patch_boot_cmdline(orig);
        let twice = patch_boot_cmdline(&once);
        assert_eq!(once, twice);
        assert!(once.contains("usbcore.autosuspend=-1"));
        assert_eq!(once.lines().count(), 1);
    }
}
