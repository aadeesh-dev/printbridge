use crate::config::{atomic_write, validate_queue_name, StateStore};
use crate::cups::PrinterQueueInfo;
use anyhow::{Context, Result};
use std::fs;
use std::path::Path;
use tokio::process::Command;
use tracing::info;

pub const CUPSD_CONF_PATH: &str = "/etc/cups/cupsd.conf";
pub const AVAHI_CONF_PATH: &str = "/etc/avahi/avahi-daemon.conf";
pub const AVAHI_SERVICES_DIR: &str = "/etc/avahi/services";

fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Renders a strict iOS/iPadOS AirPrint-compliant Avahi `.service` XML definition.
pub fn render_airprint_service_xml(
    queue: &PrinterQueueInfo,
    primary_lan_ip: Option<&str>,
    uuid: &str,
) -> String {
    let make_model = if queue.make_model.is_empty() {
        queue.name.replace('_', " ")
    } else {
        queue.make_model.clone()
    };

    let host_ip = primary_lan_ip.unwrap_or("localhost");
    let admin_url = format!("http://{host_ip}:631/printers/{}", queue.name);
    let rp = format!("printers/{}", queue.name);
    let product = format!("({make_model})");

    let rs_flag = if queue.capabilities.max_dpi >= 600 {
        "RS600"
    } else {
        "RS300"
    };
    let urf_value = format!("W8,SRGB24,CP1,{rs_flag}");

    let paper_max = if queue
        .capabilities
        .supported_page_sizes
        .iter()
        .any(|p| p.eq_ignore_ascii_case("Legal"))
    {
        "legal-A4"
    } else {
        "isoC-A4"
    };

    let color_flag = if queue.capabilities.color_supported {
        "T"
    } else {
        "F"
    };
    let duplex_flag = if queue.capabilities.duplex_supported {
        "T"
    } else {
        "F"
    };

    let txt_records = [
        "txtvers=1".to_string(),
        "qtotal=1".to_string(),
        format!("rp={rp}"),
        format!("ty={make_model}"),
        format!("adminurl={admin_url}"),
        "note=PrintBridge Server".to_string(),
        "priority=0".to_string(),
        format!("product={product}"),
        "pdl=application/octet-stream,application/pdf,application/postscript,image/jpeg,image/png,image/pwg-raster,image/urf".to_string(),
        format!("URF={urf_value}"),
        format!("PaperMax={paper_max}"),
        format!("UUID={uuid}"),
        "TLS=1.2".to_string(),
        format!("Color={color_flag}"),
        format!("Duplex={duplex_flag}"),
        "Copies=T".to_string(),
    ];

    let mut xml = String::new();
    xml.push_str("<?xml version=\"1.0\" standalone='no'?>\n");
    xml.push_str("<!DOCTYPE service-group SYSTEM \"avahi-service.dtd\">\n");
    xml.push_str("<!-- Managed by PrintBridge: AirPrint / IPP Everywhere Bridge -->\n");
    xml.push_str("<service-group>\n");
    xml.push_str(&format!(
        "  <name replace-wildcards=\"yes\">{} @ %h</name>\n",
        xml_escape(&make_model)
    ));
    xml.push_str("  <service>\n");
    xml.push_str("    <type>_ipp._tcp</type>\n");
    xml.push_str("    <subtype>_universal._sub._ipp._tcp</subtype>\n");
    xml.push_str("    <port>631</port>\n");
    for record in txt_records {
        xml.push_str(&format!(
            "    <txt-record>{}</txt-record>\n",
            xml_escape(&record)
        ));
    }
    xml.push_str("  </service>\n");
    xml.push_str("</service-group>\n");
    xml
}

pub fn sync_airprint_services(
    queues: &[PrinterQueueInfo],
    primary_lan_ip: Option<&str>,
    state_path: &Path,
    services_dir: &Path,
) -> Result<Vec<String>> {
    let mut state = StateStore::load(state_path);
    fs::create_dir_all(services_dir)
        .with_context(|| format!("failed to create {}", services_dir.display()))?;

    let mut generated = Vec::new();
    let mut expected_filenames = Vec::new();

    for queue in queues {
        validate_queue_name(&queue.name)?;
        let uuid = state.get_or_create_uuid(
            &queue.name,
            "",
            "",
            "",
            &queue.make_model,
        );
        let xml = render_airprint_service_xml(queue, primary_lan_ip, &uuid);
        let filename = format!("PrintBridge-{}.service", queue.name);
        let dest = services_dir.join(&filename);
        atomic_write(&dest, xml.as_bytes())?;
        expected_filenames.push(filename);
        generated.push(dest.to_string_lossy().to_string());
    }

    // Remove stale PrintBridge-*.service files for unplugged/deleted queues
    if let Ok(entries) = fs::read_dir(services_dir) {
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().to_string();
            if fname.starts_with("PrintBridge-")
                && fname.ends_with(".service")
                && !expected_filenames.contains(&fname)
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    state.save(state_path)?;
    Ok(generated)
}

/// Idempotently patches `/etc/cups/cupsd.conf` for 24/7 availability, LAN + Tailscale
/// access, and mDNS delegation to Avahi (`BrowseLocalProtocols none`).
pub fn patch_cupsd_conf(existing: &str) -> String {
    let mut lines: Vec<String> = existing.lines().map(ToString::to_string).collect();

    let directives = [
        ("IdleExitTimeout", "IdleExitTimeout 0"),
        ("ServerAlias", "ServerAlias *"),
        ("Browsing", "Browsing On"),
        ("BrowseLocalProtocols", "BrowseLocalProtocols none"),
        ("DefaultShared", "DefaultShared Yes"),
    ];

    for (key, full_line) in directives {
        let mut found = false;
        for line in &mut lines {
            let trimmed = line.trim();
            if trimmed.starts_with('#') {
                continue;
            }
            if trimmed
                .split_whitespace()
                .next()
                .is_some_and(|k| k.eq_ignore_ascii_case(key))
            {
                *line = full_line.to_string();
                found = true;
            }
        }
        if !found {
            lines.insert(0, full_line.to_string());
        }
    }

    // Replace `Listen localhost:631` with `Port 631` so LAN + Tailscale can reach IPP
    let mut has_port_or_listen_all = false;
    for line in &mut lines {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("Listen localhost:631")
            || trimmed.eq_ignore_ascii_case("Listen 127.0.0.1:631")
        {
            *line = "Port 631".to_string();
            has_port_or_listen_all = true;
        } else if trimmed.eq_ignore_ascii_case("Port 631")
            || trimmed.eq_ignore_ascii_case("Listen *:631")
            || trimmed.eq_ignore_ascii_case("Listen 0.0.0.0:631")
        {
            has_port_or_listen_all = true;
        }
    }
    if !has_port_or_listen_all {
        lines.insert(0, "Port 631".to_string());
    }

    // Ensure `<Location />` and `<Location /admin>` allow @LOCAL and Tailscale 100.64.0.0/10
    let mut out_lines = Vec::with_capacity(lines.len() + 8);
    let mut in_target_location = false;
    let mut has_local = false;
    let mut has_tailscale = false;

    for line in lines {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("<Location />")
            || trimmed.eq_ignore_ascii_case("<Location /admin>")
        {
            in_target_location = true;
            has_local = false;
            has_tailscale = false;
            out_lines.push(line);
            continue;
        }

        if in_target_location {
            if trimmed.eq_ignore_ascii_case("</Location>") {
                if !has_local {
                    out_lines.push("  Allow @LOCAL".to_string());
                }
                if !has_tailscale {
                    out_lines.push("  Allow 100.64.0.0/10".to_string());
                }
                in_target_location = false;
            } else {
                if trimmed.contains("@LOCAL") {
                    has_local = true;
                }
                if trimmed.contains("100.64.0.0/10") {
                    has_tailscale = true;
                }
            }
        }
        out_lines.push(line);
    }

    let mut result = out_lines.join("\n");
    if !result.ends_with('\n') {
        result.push('\n');
    }
    result
}

/// Idempotently patches `/etc/avahi/avahi-daemon.conf` to disable IPv6 mDNS noise and
/// prevent broadcasting virtual interfaces (tailscale0, docker0, veth*, br-*).
pub fn patch_avahi_conf(existing: &str) -> String {
    let mut lines: Vec<String> = existing.lines().map(ToString::to_string).collect();
    let mut in_server = false;
    let mut has_server = false;
    let mut set_ipv6 = false;
    let mut set_deny = false;

    let mut out = Vec::with_capacity(lines.len() + 4);
    for line in lines.drain(..) {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_server {
                if !set_ipv6 {
                    out.push("use-ipv6=no".to_string());
                    set_ipv6 = true;
                }
                if !set_deny {
                    out.push("deny-interfaces=tailscale0,docker0,veth*,br-*".to_string());
                    set_deny = true;
                }
            }
            in_server = trimmed.eq_ignore_ascii_case("[server]");
            if in_server {
                has_server = true;
            }
            out.push(line);
            continue;
        }

        if in_server && !trimmed.starts_with('#') {
            if trimmed.starts_with("use-ipv6=") {
                out.push("use-ipv6=no".to_string());
                set_ipv6 = true;
                continue;
            }
            if trimmed.starts_with("deny-interfaces=") {
                out.push("deny-interfaces=tailscale0,docker0,veth*,br-*".to_string());
                set_deny = true;
                continue;
            }
        }
        out.push(line);
    }

    if in_server {
        if !set_ipv6 {
            out.push("use-ipv6=no".to_string());
        }
        if !set_deny {
            out.push("deny-interfaces=tailscale0,docker0,veth*,br-*".to_string());
        }
    } else if !has_server {
        out.push("[server]".to_string());
        out.push("use-ipv6=no".to_string());
        out.push("deny-interfaces=tailscale0,docker0,veth*,br-*".to_string());
    }

    let mut result = out.join("\n");
    if !result.ends_with('\n') {
        result.push('\n');
    }
    result
}

pub fn apply_cupsd_and_avahi_configs() -> Result<()> {
    if Path::new(CUPSD_CONF_PATH).exists() {
        let backup_path = Path::new("/etc/cups/cupsd.conf.printbridge.bak");
        if !backup_path.exists() {
            let _ = fs::copy(CUPSD_CONF_PATH, backup_path);
        }
        let current = fs::read_to_string(CUPSD_CONF_PATH)?;
        let patched = patch_cupsd_conf(&current);
        if patched != current {
            atomic_write(Path::new(CUPSD_CONF_PATH), patched.as_bytes())?;
            info!("updated /etc/cups/cupsd.conf");
        }
    }
    if Path::new(AVAHI_CONF_PATH).exists() {
        let backup_path = Path::new("/etc/avahi/avahi-daemon.conf.printbridge.bak");
        if !backup_path.exists() {
            let _ = fs::copy(AVAHI_CONF_PATH, backup_path);
        }
        let current = fs::read_to_string(AVAHI_CONF_PATH)?;
        let patched = patch_avahi_conf(&current);
        if patched != current {
            atomic_write(Path::new(AVAHI_CONF_PATH), patched.as_bytes())?;
            info!("updated /etc/avahi/avahi-daemon.conf");
        }
    }
    Ok(())
}

pub fn remove_airprint_services(services_dir: &Path) -> Result<usize> {
    let mut removed = 0usize;
    if let Ok(entries) = fs::read_dir(services_dir) {
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().to_string();
            if fname.starts_with("PrintBridge-")
                && fname.ends_with(".service")
                && fs::remove_file(entry.path()).is_ok()
            {
                removed += 1;
            }
        }
    }
    Ok(removed)
}

pub fn restore_cupsd_and_avahi_configs() -> Result<Vec<String>> {
    let mut restored = Vec::new();
    let cups_bak = Path::new("/etc/cups/cupsd.conf.printbridge.bak");
    if cups_bak.exists() {
        fs::rename(cups_bak, CUPSD_CONF_PATH)?;
        restored.push("Restored /etc/cups/cupsd.conf from backup".to_string());
    }
    let avahi_bak = Path::new("/etc/avahi/avahi-daemon.conf.printbridge.bak");
    if avahi_bak.exists() {
        fs::rename(avahi_bak, AVAHI_CONF_PATH)?;
        restored.push("Restored /etc/avahi/avahi-daemon.conf from backup".to_string());
    }
    Ok(restored)
}

pub async fn restart_printing_services() {
    let _ = Command::new("systemctl")
        .args(["restart", "cups", "avahi-daemon"])
        .status()
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PageSize;
    use crate::cups::{PrinterCapabilities, QueueState};
    use tempfile::TempDir;

    #[test]
    fn generates_airprint_xml_with_mandatory_txt_records() {
        let queue = PrinterQueueInfo {
            name: "HP_LaserJet_M1005".to_string(),
            state: QueueState::Idle,
            state_reason: String::new(),
            device_uri: "usb://HP/LaserJet%20M1005?serial=123".to_string(),
            make_model: "HP LaserJet M1005 & Co".to_string(),
            accepting_jobs: true,
            capabilities: PrinterCapabilities {
                color_supported: false,
                duplex_supported: false,
                default_page_size: PageSize::A4,
                supported_page_sizes: vec!["A4".to_string(), "Letter".to_string()],
                max_dpi: 600,
            },
        };
        let xml = render_airprint_service_xml(
            &queue,
            Some("192.168.1.45"),
            "11111111-2222-4333-8444-555555555555",
        );

        assert!(xml.contains("<type>_ipp._tcp</type>"));
        assert!(xml.contains("<subtype>_universal._sub._ipp._tcp</subtype>"));
        assert!(xml.contains("<port>631</port>"));
        assert!(xml.contains("txtvers=1"));
        assert!(xml.contains("rp=printers/HP_LaserJet_M1005"));
        assert!(xml.contains("adminurl=http://192.168.1.45:631/printers/HP_LaserJet_M1005"));
        assert!(xml.contains("URF=W8,SRGB24,CP1,RS600"));
        assert!(xml.contains("PaperMax=isoC-A4"));
        assert!(xml.contains("UUID=11111111-2222-4333-8444-555555555555"));
        assert!(xml.contains("TLS=1.2"));
        assert!(xml.contains("Color=F"));
        assert!(xml.contains("Duplex=F"));
        assert!(xml.contains("Copies=T"));
        assert!(xml.contains("HP LaserJet M1005 &amp; Co"));
    }

    #[test]
    fn patches_cupsd_conf_idempotently() {
        let raw = "\
LogLevel warn
Listen localhost:631
Browsing On
BrowseLocalProtocols dnssd
<Location />
  Order allow,deny
</Location>
<Location /admin>
  Order allow,deny
</Location>
";
        let once = patch_cupsd_conf(raw);
        let twice = patch_cupsd_conf(&once);
        assert_eq!(once, twice);
        assert!(once.contains("IdleExitTimeout 0"));
        assert!(once.contains("ServerAlias *"));
        assert!(once.contains("BrowseLocalProtocols none"));
        assert!(once.contains("Port 631"));
        assert!(once.contains("Allow @LOCAL"));
        assert!(once.contains("Allow 100.64.0.0/10"));
    }

    #[test]
    fn patches_avahi_conf_idempotently() {
        let raw = "[server]\nhost-name=pi\nuse-ipv6=yes\n[publish]\n";
        let once = patch_avahi_conf(raw);
        let twice = patch_avahi_conf(&once);
        assert_eq!(once, twice);
        assert!(once.contains("use-ipv6=no"));
        assert!(once.contains("deny-interfaces=tailscale0,docker0,veth*,br-*"));
    }

    #[test]
    fn syncs_airprint_files_and_cleans_stale() {
        let dir = TempDir::new().unwrap();
        let state = dir.path().join("state.json");
        let svc_dir = dir.path().join("services");
        fs::create_dir_all(&svc_dir).unwrap();
        fs::write(svc_dir.join("PrintBridge-OldQueue.service"), "stale").unwrap();

        let q = PrinterQueueInfo {
            name: "Canon_LBP2900".to_string(),
            state: QueueState::Idle,
            state_reason: String::new(),
            device_uri: "usb://Canon/LBP2900".to_string(),
            make_model: "Canon LBP2900".to_string(),
            accepting_jobs: true,
            capabilities: PrinterCapabilities::default(),
        };

        let files = sync_airprint_services(&[q], Some("10.0.0.5"), &state, &svc_dir).unwrap();
        assert_eq!(files.len(), 1);
        assert!(svc_dir.join("PrintBridge-Canon_LBP2900.service").exists());
        assert!(!svc_dir.join("PrintBridge-OldQueue.service").exists());
    }
}
