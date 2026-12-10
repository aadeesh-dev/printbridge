use serde::{Deserialize, Serialize};
use std::fs;
use std::net::Ipv4Addr;
use std::path::Path;
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NetworkInfo {
    pub primary_lan_ip: Option<String>,
    pub primary_iface: Option<String>,
    pub wifi_interfaces: Vec<String>,
    pub tailscale_ip: Option<String>,
    pub tailscale_fqdn: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OnboardingCommands {
    pub queue_name: String,
    pub make_model: String,
    pub local_ipp_url: Option<String>,
    pub tailscale_ipp_url: Option<String>,
    pub macos_local_cmd: Option<String>,
    pub macos_tailscale_cmd: Option<String>,
    pub windows_local_cmd: Option<String>,
    pub windows_tailscale_cmd: Option<String>,
    pub linux_local_cmd: Option<String>,
    pub linux_tailscale_cmd: Option<String>,
}

pub async fn detect_network_info() -> NetworkInfo {
    let wifi_interfaces = detect_wifi_interfaces(Path::new("/sys/class/net"));
    let (primary_iface, primary_lan_ip) = detect_primary_lan().await;
    let tailscale_ip = detect_tailscale_ip().await;
    let tailscale_fqdn = detect_tailscale_fqdn().await;

    NetworkInfo {
        primary_lan_ip,
        primary_iface,
        wifi_interfaces,
        tailscale_ip,
        tailscale_fqdn,
    }
}

pub fn detect_wifi_interfaces(sys_net_root: &Path) -> Vec<String> {
    let mut ifaces = Vec::new();
    let Ok(entries) = fs::read_dir(sys_net_root) else {
        return ifaces;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if entry.path().join("wireless").exists() || entry.path().join("phy80211").exists() {
            ifaces.push(name);
        }
    }
    ifaces.sort();
    ifaces
}

async fn detect_primary_lan() -> (Option<String>, Option<String>) {
    // Prefer kernel routing table for default egress interface
    if let Ok(out) = Command::new("ip")
        .args(["-4", "-o", "route", "get", "1.1.1.1"])
        .output()
        .await
    {
        if out.status.success() {
            let line = String::from_utf8_lossy(&out.stdout);
            if let Some((iface, ip)) = parse_ip_route_get(&line) {
                if !is_virtual_iface(&iface) {
                    return (Some(iface), Some(ip));
                }
            }
        }
    }

    // Fallback: parse `ip -4 -o addr show`
    if let Ok(out) = Command::new("ip")
        .args(["-4", "-o", "addr", "show"])
        .output()
        .await
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some((iface, ip)) = parse_ip_addr_list(&text) {
                return (Some(iface), Some(ip));
            }
        }
    }

    (None, None)
}

pub fn parse_ip_route_get(line: &str) -> Option<(String, String)> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let mut iface = None;
    let mut src = None;
    for pair in tokens.windows(2) {
        if pair[0] == "dev" {
            iface = Some(pair[1].to_string());
        } else if pair[0] == "src" && pair[1].parse::<Ipv4Addr>().is_ok() {
            src = Some(pair[1].to_string());
        }
    }
    match (iface, src) {
        (Some(i), Some(s)) => Some((i, s)),
        _ => None,
    }
}

pub fn parse_ip_addr_list(text: &str) -> Option<(String, String)> {
    for line in text.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 4 {
            continue;
        }
        let iface = tokens[1];
        if is_virtual_iface(iface) || iface == "lo" {
            continue;
        }
        if let Some(pos) = tokens.iter().position(|&t| t == "inet") {
            if let Some(cidr) = tokens.get(pos + 1) {
                let ip = cidr.split('/').next().unwrap_or("");
                if ip.parse::<Ipv4Addr>().is_ok() {
                    return Some((iface.to_string(), ip.to_string()));
                }
            }
        }
    }
    None
}

pub fn is_virtual_iface(iface: &str) -> bool {
    iface == "lo"
        || iface == "tailscale0"
        || iface == "docker0"
        || iface.starts_with("veth")
        || iface.starts_with("br-")
        || iface.starts_with("virbr")
        || iface.starts_with("wg")
}

async fn detect_tailscale_ip() -> Option<String> {
    if let Ok(out) = Command::new("tailscale").args(["ip", "-4"]).output().await {
        if out.status.success() {
            let ip = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            if ip.parse::<Ipv4Addr>().is_ok() {
                return Some(ip);
            }
        }
    }

    if let Ok(out) = Command::new("ip")
        .args(["-4", "-o", "addr", "show", "dev", "tailscale0"])
        .output()
        .await
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for token in text.split_whitespace() {
                let candidate = token.split('/').next().unwrap_or("");
                if let Ok(addr) = candidate.parse::<Ipv4Addr>() {
                    // Tailscale CGNAT range: 100.64.0.0/10
                    let octets = addr.octets();
                    if octets[0] == 100 && (64..=127).contains(&octets[1]) {
                        return Some(candidate.to_string());
                    }
                }
            }
        }
    }

    None
}

async fn detect_tailscale_fqdn() -> Option<String> {
    let out = Command::new("tailscale")
        .args(["status", "--json"])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let dns_name = val
        .get("Self")
        .and_then(|s| s.get("DNSName"))
        .and_then(|d| d.as_str())?;
    let trimmed = dns_name.trim_end_matches('.').to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

pub fn build_onboarding_commands(
    queue_name: &str,
    make_model: &str,
    net: &NetworkInfo,
) -> OnboardingCommands {
    let local_ipp_url = net
        .primary_lan_ip
        .as_ref()
        .map(|ip| format!("ipp://{ip}:631/printers/{queue_name}"));

    let ts_host = net
        .tailscale_fqdn
        .as_deref()
        .or(net.tailscale_ip.as_deref());
    let tailscale_ipp_url = ts_host.map(|host| format!("ipp://{host}:631/printers/{queue_name}"));

    let macos_local_cmd = local_ipp_url.as_ref().map(|url| {
        format!("lpadmin -p {queue_name} -E -v \"{url}\" -m everywhere")
    });
    let macos_tailscale_cmd = tailscale_ipp_url.as_ref().map(|url| {
        format!("lpadmin -p {queue_name}_Remote -E -v \"{url}\" -m everywhere")
    });

    let windows_local_cmd = local_ipp_url.as_ref().map(|url| {
        format!("Add-Printer -Name \"{make_model}\" -IppUrl \"{url}\"")
    });
    let windows_tailscale_cmd = tailscale_ipp_url.as_ref().map(|url| {
        format!("Add-Printer -Name \"{make_model} (Tailscale)\" -IppUrl \"{url}\"")
    });

    let linux_local_cmd = macos_local_cmd.clone();
    let linux_tailscale_cmd = macos_tailscale_cmd.clone();

    OnboardingCommands {
        queue_name: queue_name.to_string(),
        make_model: make_model.to_string(),
        local_ipp_url,
        tailscale_ipp_url,
        macos_local_cmd,
        macos_tailscale_cmd,
        windows_local_cmd,
        windows_tailscale_cmd,
        linux_local_cmd,
        linux_tailscale_cmd,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parses_ip_route_and_addr_outputs() {
        let route = "1.1.1.1 via 192.168.1.1 dev wlan0 src 192.168.1.42 uid 0";
        assert_eq!(
            parse_ip_route_get(route),
            Some(("wlan0".to_string(), "192.168.1.42".to_string()))
        );

        let addrs = "1: lo    inet 127.0.0.1/8 scope host lo\n2: tailscale0 inet 100.88.12.5/32 scope global tailscale0\n3: eth0 inet 192.168.50.10/24 brd 192.168.50.255 scope global eth0\n";
        assert_eq!(
            parse_ip_addr_list(addrs),
            Some(("eth0".to_string(), "192.168.50.10".to_string()))
        );
    }

    #[test]
    fn detects_wifi_sysfs_interfaces() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("eth0")).unwrap();
        fs::create_dir_all(dir.path().join("wlan0/wireless")).unwrap();
        assert_eq!(detect_wifi_interfaces(dir.path()), vec!["wlan0".to_string()]);
    }

    #[test]
    fn builds_onboarding_commands() {
        let net = NetworkInfo {
            primary_lan_ip: Some("192.168.1.50".to_string()),
            primary_iface: Some("wlan0".to_string()),
            wifi_interfaces: vec!["wlan0".to_string()],
            tailscale_ip: Some("100.77.10.2".to_string()),
            tailscale_fqdn: Some("pi-print.tailnet.ts.net".to_string()),
        };
        let cmds = build_onboarding_commands("HP_M1005", "HP LaserJet M1005", &net);
        assert_eq!(
            cmds.local_ipp_url.as_deref(),
            Some("ipp://192.168.1.50:631/printers/HP_M1005")
        );
        assert_eq!(
            cmds.tailscale_ipp_url.as_deref(),
            Some("ipp://pi-print.tailnet.ts.net:631/printers/HP_M1005")
        );
        assert!(cmds.windows_tailscale_cmd.unwrap().contains("Add-Printer -Name"));
    }
}
