mod airprint;
mod api;
mod config;
mod cups;
mod hardening;
mod network;
mod quirks;
mod usb;
mod watchdog;

use crate::airprint::{
    apply_cupsd_and_avahi_configs, remove_airprint_services, restart_printing_services,
    restore_cupsd_and_avahi_configs, sync_airprint_services, AVAHI_SERVICES_DIR,
};
use crate::api::{build_router, AppState, MockRuntime};
use crate::config::{AppConfig, PageSize, DEFAULT_CONFIG_PATH};
use crate::cups::{list_queues, provision_printer, purge_all_jobs};
use crate::hardening::{apply_all_hardening, revert_all_hardening, run_doctor, CheckStatus};
use crate::network::detect_network_info;
use crate::quirks::{DriverResolution, QuirkDatabase};
use crate::usb::{scan_connected_printers, spawn_hotplug_monitor, UsbHotplugEvent};
use crate::watchdog::{spawn_watchdog, WatchdogAlert};
use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, Mutex};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(
    name = "printbridge",
    version,
    about = "Universal USB print server, quirks engine, and AirPrint/IPP bridge"
)]
struct Cli {
    /// Path to configuration file
    #[arg(long, default_value = DEFAULT_CONFIG_PATH)]
    config: PathBuf,

    /// Emit JSON output for CLI inspection commands
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Run the background daemon, USB hotplug listener, watchdog, and Web UI/API
    Serve {
        /// Port to bind the Web UI and REST/SSE API
        #[arg(long)]
        port: Option<u16>,
        /// Simulate an HP LaserJet M1005 MFP (03f0:3b17), print jobs, and doctor checks for local UI preview
        #[arg(long)]
        mock: bool,
    },
    /// Scan connected USB printers and match against quirks.json
    Scan,
    /// Auto-provision printers, apply SBC hardening, and generate Avahi AirPrint XMLs
    Setup {
        /// Enable fast Ghostscript bbox wrapper unconditionally
        #[arg(long)]
        fast_bbox: bool,
        /// Default paper size (a4 or letter)
        #[arg(long)]
        page_size: Option<String>,
    },
    /// Run system health diagnostics and optionally auto-remediate issues
    Doctor {
        /// Automatically fix detected issues
        #[arg(long)]
        fix: bool,
    },
    /// Cancel all stuck print jobs and re-enable paused queues
    Purge,
    /// Generate a diagnostic .tar.gz archive for bug and printer support reports
    Bundle {
        /// Output archive path (defaults to /tmp/printbridge-bundle-<timestamp>.tar.gz)
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Revert Ghostscript diversion, Avahi XMLs, cupsd.conf, and disable printbridge.service
    Uninstall {
        /// Also remove /etc/printbridge/config.toml and /var/lib/printbridge/state.json
        #[arg(long)]
        purge_config: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let cli = Cli::parse();
    let mut config = AppConfig::load_or_default(&cli.config);
    let quirks = Arc::new(QuirkDatabase::load_embedded()?);

    match cli.command {
        Commands::Serve { port, mock } => {
            if let Some(p) = port {
                config.port = p;
            }
            run_serve(config, quirks, mock).await?;
        }
        Commands::Scan => {
            run_scan(&quirks, cli.json).await?;
        }
        Commands::Setup {
            fast_bbox,
            page_size,
        } => {
            if fast_bbox {
                config.fast_bbox = Some(true);
            }
            if let Some(ps) = page_size {
                config.default_page_size = PageSize::from_str_lossy(&ps);
            }
            run_setup(&config, &quirks, &cli.config, cli.json).await?;
        }
        Commands::Doctor { fix } => {
            run_doctor_cli(&config, fix, cli.json).await;
        }
        Commands::Purge => {
            let reenabled = purge_all_jobs().await?;
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "purged": true,
                        "reenabled_queues": reenabled
                    }))?
                );
            } else {
                println!(
                    "Purged all stuck jobs and re-enabled {} queue(s): {:?}",
                    reenabled.len(),
                    reenabled
                );
            }
        }
        Commands::Bundle { output } => {
            let archive = run_bundle(&config, &quirks, output).await?;
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "bundle": archive
                    }))?
                );
            } else {
                println!("Diagnostic bundle created: {}", archive.display());
            }
        }
        Commands::Uninstall { purge_config } => {
            run_uninstall(&config, &cli.config, purge_config, cli.json).await?;
        }
    }

    Ok(())
}

async fn run_serve(config: AppConfig, quirks: Arc<QuirkDatabase>, mock: bool) -> Result<()> {
    let (alert_tx, mut alert_rx) = broadcast::channel::<WatchdogAlert>(64);
    let alerts_history = Arc::new(Mutex::new(Vec::new()));
    let history_clone = alerts_history.clone();

    tokio::spawn(async move {
        while let Ok(alert) = alert_rx.recv().await {
            let mut guard = history_clone.lock().await;
            guard.insert(0, alert);
            guard.truncate(30);
        }
    });

    if !mock {
        // USB hotplug listener: auto-provision newly attached printers
        let (usb_tx, mut usb_rx) = broadcast::channel::<UsbHotplugEvent>(16);
        spawn_hotplug_monitor(usb_tx);

        let cfg_hotplug = config.clone();
        let quirks_hotplug = quirks.clone();
        let alert_tx_hotplug = alert_tx.clone();
        tokio::spawn(async move {
            while let Ok(UsbHotplugEvent::DevicesChanged { devices }) = usb_rx.recv().await {
                for dev in devices {
                    let res = quirks_hotplug.resolve(&dev);
                    match provision_printer(&dev, &res, &cfg_hotplug).await {
                        Ok(queue) => {
                            info!(%queue, vid_pid = %dev.vid_pid(), "hotplug provisioned USB printer");
                            let _ = alert_tx_hotplug.send(WatchdogAlert {
                                timestamp: chrono::Utc::now().to_rfc3339(),
                                severity: "info".to_string(),
                                message: format!("USB printer '{}' provisioned on queue '{}'", dev.display_name(), queue),
                            });
                        }
                        Err(err) => {
                            warn!(vid_pid = %dev.vid_pid(), %err, "hotplug provisioning skipped/failed");
                        }
                    }
                }
                let net = detect_network_info().await;
                let queues = list_queues(cfg_hotplug.default_page_size).await;
                if sync_airprint_services(
                    &queues,
                    net.primary_lan_ip.as_deref(),
                    &cfg_hotplug.state_path,
                    std::path::Path::new(AVAHI_SERVICES_DIR),
                )
                .is_ok()
                {
                    restart_printing_services().await;
                }
            }
        });

        // Self-healing watchdog
        spawn_watchdog(config.clone(), alert_tx.clone());
    } else {
        info!("starting PrintBridge in --mock preview mode (HP LaserJet M1005 MFP 03f0:3b17)");
    }

    let bind_addr = format!("{}:{}", config.bind_address, config.port);
    let state = AppState {
        config: Arc::new(Mutex::new(config)),
        quirks,
        prev_cpu: Arc::new(Mutex::new(None)),
        alert_tx,
        alerts_history,
        mock: if mock {
            Some(Arc::new(Mutex::new(MockRuntime::default())))
        } else {
            None
        },
    };

    let app = build_router(state);
    let listener = TcpListener::bind(&bind_addr).await?;
    info!("PrintBridge daemon listening on http://{bind_addr}");
    axum::serve(listener, app).await?;
    Ok(())
}

async fn run_scan(quirks: &QuirkDatabase, json: bool) -> Result<()> {
    let devices = scan_connected_printers().await;
    if json {
        let items: Vec<_> = devices
            .iter()
            .map(|d| {
                serde_json::json!({
                    "device": d,
                    "resolution": quirks.resolve(d)
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&items)?);
        return Ok(());
    }

    if devices.is_empty() {
        println!("No USB printers detected in /sys/bus/usb/devices.");
        return Ok(());
    }

    for dev in devices {
        println!(
            "Printer: {} [VID:PID {}] (Serial: {})",
            dev.display_name(),
            dev.vid_pid(),
            if dev.serial.is_empty() { "none" } else { &dev.serial }
        );
        println!("  Suggested Queue: {}", dev.suggested_queue_name);
        println!("  IPP-USB Capable: {}", dev.is_ipp_usb);
        match quirks.resolve(&dev) {
            DriverResolution::QuirkMatched { profile, match_type } => {
                println!(
                    "  Driver Strategy: QuirkMatched ({}) -> family={}, backend={}://, packages={:?}",
                    match_type, profile.driver_family, profile.preferred_backend, profile.apt_packages
                );
                if profile.requires_firmware {
                    println!(
                        "  Firmware Upload: {}",
                        profile.firmware_command.as_deref().unwrap_or("required")
                    );
                }
                if !profile.notes.is_empty() {
                    println!("  Notes: {}", profile.notes);
                }
            }
            DriverResolution::IppUsbDriverless {
                recommended_packages,
                ppd_target,
                notes,
            } => {
                println!(
                    "  Driver Strategy: IppUsbDriverless (ppd={}, packages={:?})",
                    ppd_target, recommended_packages
                );
                println!("  Notes: {notes}");
            }
            DriverResolution::PpdFallback {
                search_terms,
                notes,
            } => {
                println!("  Driver Strategy: PpdFallback (terms={:?})", search_terms);
                println!("  Notes: {notes}");
            }
        }
        println!();
    }

    Ok(())
}

async fn run_setup(
    config: &AppConfig,
    quirks: &QuirkDatabase,
    config_path: &std::path::Path,
    json: bool,
) -> Result<()> {
    let _ = config.save(config_path);
    let hardening_actions = apply_all_hardening(config).await?;
    let _ = apply_cupsd_and_avahi_configs();

    let devices = scan_connected_printers().await;
    let mut provisioned = Vec::new();
    let mut errors = Vec::new();
    for dev in &devices {
        let res = quirks.resolve(dev);
        match provision_printer(dev, &res, config).await {
            Ok(q) => provisioned.push(q),
            Err(err) => {
                error!(vid_pid = %dev.vid_pid(), %err, "failed to provision printer");
                errors.push(format!("{}: {err}", dev.display_name()));
            }
        }
    }

    let net = detect_network_info().await;
    let queues = list_queues(config.default_page_size).await;
    let airprint_files = sync_airprint_services(
        &queues,
        net.primary_lan_ip.as_deref(),
        &config.state_path,
        std::path::Path::new(AVAHI_SERVICES_DIR),
    )
    .unwrap_or_default();

    restart_printing_services().await;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "hardening": hardening_actions,
                "provisioned_queues": provisioned,
                "airprint_services": airprint_files,
                "errors": errors
            }))?
        );
    } else {
        println!("PrintBridge Setup Complete:");
        for act in &hardening_actions {
            println!("  [HARDENING] {act}");
        }
        for q in &provisioned {
            println!("  [QUEUE] Provisioned {q}");
        }
        for svc in &airprint_files {
            println!("  [AIRPRINT] Generated {svc}");
        }
        for err in &errors {
            println!("  [ERROR] {err}");
        }
    }

    Ok(())
}

async fn run_doctor_cli(config: &AppConfig, fix: bool, json: bool) {
    let checks = run_doctor(config, fix).await;
    if json {
        if let Ok(out) = serde_json::to_string_pretty(&checks) {
            println!("{out}");
        }
        return;
    }

    println!("PrintBridge System Doctor (fix={fix}):");
    for c in checks {
        let badge = match c.status {
            CheckStatus::Pass => "\x1b[32m[PASS]\x1b[0m",
            CheckStatus::Warn => "\x1b[33m[WARN]\x1b[0m",
            CheckStatus::Fail => "\x1b[31m[FAIL]\x1b[0m",
        };
        let fixed_note = if c.fixed { " (FIXED)" } else { "" };
        println!("  {badge} {}{fixed_note}: {}", c.name, c.detail);
    }
}

async fn run_bundle(
    config: &AppConfig,
    quirks: &QuirkDatabase,
    output: Option<PathBuf>,
) -> Result<PathBuf> {
    use tokio::process::Command;

    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let out_path = output.unwrap_or_else(|| {
        PathBuf::from(format!("/tmp/printbridge-bundle-{stamp}.tar.gz"))
    });
    let stage = std::env::temp_dir().join(format!("printbridge-stage-{stamp}"));
    std::fs::create_dir_all(&stage)?;

    let devices = scan_connected_printers().await;
    let scan_items: Vec<_> = devices
        .iter()
        .map(|d| {
            serde_json::json!({
                "device": d,
                "resolution": quirks.resolve(d)
            })
        })
        .collect();
    std::fs::write(
        stage.join("scan.json"),
        serde_json::to_string_pretty(&scan_items)?,
    )?;

    let checks = run_doctor(config, false).await;
    std::fs::write(
        stage.join("doctor.json"),
        serde_json::to_string_pretty(&checks)?,
    )?;

    let net = detect_network_info().await;
    std::fs::write(
        stage.join("network.json"),
        serde_json::to_string_pretty(&net)?,
    )?;

    let mut sys_report = String::new();
    for (label, bin, args) in [
        ("uname", "uname", &["-a"][..]),
        ("lsusb", "lsusb", &[][..]),
        ("lpstat_p", "lpstat", &["-p", "-l"][..]),
        ("lpstat_v", "lpstat", &["-v"][..]),
        ("lpinfo_v", "lpinfo", &["-v"][..]),
        ("journalctl", "journalctl", &["-u", "printbridge", "-n", "200", "--no-pager"][..]),
    ] {
        sys_report.push_str(&format!("=== {label} ===\n"));
        match Command::new(bin).args(args).output().await {
            Ok(out) => {
                sys_report.push_str(&String::from_utf8_lossy(&out.stdout));
                if !out.stderr.is_empty() {
                    sys_report.push_str(&String::from_utf8_lossy(&out.stderr));
                }
            }
            Err(err) => {
                sys_report.push_str(&format!("unavailable: {err}\n"));
            }
        }
        sys_report.push('\n');
    }
    std::fs::write(stage.join("system.txt"), sys_report)?;

    let status = Command::new("tar")
        .arg("-czf")
        .arg(&out_path)
        .arg("-C")
        .arg(&stage)
        .arg(".")
        .status()
        .await?;
    let _ = std::fs::remove_dir_all(&stage);

    if !status.success() {
        anyhow::bail!("tar failed to create diagnostic bundle");
    }
    Ok(out_path)
}

async fn run_uninstall(
    config: &AppConfig,
    config_path: &std::path::Path,
    purge_config: bool,
    json: bool,
) -> Result<()> {
    use tokio::process::Command;

    let mut actions = Vec::new();
    let _ = Command::new("systemctl")
        .args(["disable", "--now", "printbridge.service"])
        .status()
        .await;
    actions.push("Disabled printbridge.service (if present)".to_string());

    let mut hardening_reverted = revert_all_hardening().await.unwrap_or_default();
    actions.append(&mut hardening_reverted);

    let removed_services = remove_airprint_services(std::path::Path::new(AVAHI_SERVICES_DIR))
        .unwrap_or(0);
    actions.push(format!("Removed {removed_services} Avahi AirPrint service file(s)"));

    let mut restored = restore_cupsd_and_avahi_configs().unwrap_or_default();
    actions.append(&mut restored);

    if purge_config {
        if config_path.exists() && std::fs::remove_file(config_path).is_ok() {
            actions.push(format!("Removed {}", config_path.display()));
        }
        if config.state_path.exists() && std::fs::remove_file(&config.state_path).is_ok() {
            actions.push(format!("Removed {}", config.state_path.display()));
        }
    }

    restart_printing_services().await;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "uninstalled": true,
                "actions": actions
            }))?
        );
    } else {
        println!("PrintBridge Uninstall / Rollback Complete:");
        for act in actions {
            println!("  [REVERTED] {act}");
        }
    }
    Ok(())
}
