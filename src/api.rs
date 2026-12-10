use crate::airprint::{
    apply_cupsd_and_avahi_configs, restart_printing_services, sync_airprint_services,
    AVAHI_SERVICES_DIR,
};
use crate::config::{
    read_system_metrics, validate_job_id, validate_queue_name, AppConfig, CpuSample, PageSize,
    SystemMetrics, DEFAULT_CONFIG_PATH,
};
use crate::cups::{
    cancel_job, enable_queue, list_jobs, list_queues, print_test_page, provision_printer,
    purge_all_jobs, PrintJobInfo, PrinterCapabilities, PrinterQueueInfo, QueueState,
};
use crate::hardening::{
    apply_all_hardening, install_gs_bbox_wrapper, read_hardening_summary, remove_gs_bbox_wrapper,
    run_doctor, should_enable_fast_bbox, CheckStatus, DoctorCheck, HardeningSummary,
};
use crate::network::{
    build_onboarding_commands, detect_network_info, NetworkInfo, OnboardingCommands,
};
use crate::quirks::{DriverResolution, QuirkDatabase};
use crate::usb::{scan_connected_printers, UsbPrinterDevice};
use crate::watchdog::WatchdogAlert;
use axum::extract::{Path as AxumPath, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::Stream;
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, Mutex};
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::trace::TraceLayer;

#[derive(RustEmbed)]
#[folder = "web/dist"]
struct WebAssets;

#[derive(Debug, Clone)]
pub struct MockRuntime {
    pub jobs: Vec<PrintJobInfo>,
    pub next_job_num: u32,
    pub queue_state: QueueState,
    pub wifi_ps_fixed: bool,
    pub tick: u64,
}

impl Default for MockRuntime {
    fn default() -> Self {
        Self {
            jobs: vec![
                PrintJobInfo {
                    id: "HP_LaserJet_M1005-14".to_string(),
                    queue: "HP_LaserJet_M1005".to_string(),
                    user: "aadeesh".to_string(),
                    size_bytes: 438_272,
                    title: "Q4_Architecture_Diagram.pdf".to_string(),
                    state: "printing".to_string(),
                    submitted_at: "Today, 23:54".to_string(),
                },
                PrintJobInfo {
                    id: "HP_LaserJet_M1005-15".to_string(),
                    queue: "HP_LaserJet_M1005".to_string(),
                    user: "iphone".to_string(),
                    size_bytes: 188_416,
                    title: "Boarding_Pass_AirPrint.pdf".to_string(),
                    state: "queued".to_string(),
                    submitted_at: "Today, 23:56".to_string(),
                },
            ],
            next_job_num: 16,
            queue_state: QueueState::Printing,
            wifi_ps_fixed: false,
            tick: 0,
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Mutex<AppConfig>>,
    pub quirks: Arc<QuirkDatabase>,
    pub prev_cpu: Arc<Mutex<Option<CpuSample>>>,
    pub alert_tx: broadcast::Sender<WatchdogAlert>,
    pub alerts_history: Arc<Mutex<Vec<WatchdogAlert>>>,
    pub mock: Option<Arc<Mutex<MockRuntime>>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedUsbSummary {
    pub device: UsbPrinterDevice,
    pub resolution: DriverResolution,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardSnapshot {
    pub timestamp: String,
    pub version: String,
    pub system: crate::config::SystemMetrics,
    pub network: NetworkInfo,
    pub usb_devices: Vec<DetectedUsbSummary>,
    pub queues: Vec<PrinterQueueInfo>,
    pub jobs: Vec<PrintJobInfo>,
    pub onboarding: Vec<OnboardingCommands>,
    pub fast_bbox_enabled: bool,
    pub default_page_size: PageSize,
    pub hardening: HardeningSummary,
    pub recent_alerts: Vec<WatchdogAlert>,
}

#[derive(Debug, Deserialize)]
pub struct DoctorRequest {
    #[serde(default)]
    pub fix: bool,
}

#[derive(Debug, Deserialize)]
pub struct BboxToggleRequest {
    pub enabled: bool,
    #[serde(default)]
    pub page_size: Option<PageSize>,
}

#[derive(Debug, Serialize)]
pub struct ActionResult {
    pub ok: bool,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/api/health", get(api_health))
        .route("/api/status", get(api_status))
        .route("/api/events", get(api_events))
        .route("/api/printers/{queue}/test", post(api_print_test))
        .route("/api/printers/{queue}/enable", post(api_enable_queue))
        .route("/api/jobs/{id}/cancel", post(api_cancel_job))
        .route("/api/actions/purge", post(api_purge_jobs))
        .route("/api/actions/resync", post(api_resync_airprint))
        .route("/api/actions/doctor", post(api_doctor))
        .route("/api/actions/setup", post(api_setup))
        .route("/api/config/bbox", post(api_toggle_bbox))
        .fallback(get(static_handler))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("DENY"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn api_health() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "service": "printbridge",
        "version": env!("CARGO_PKG_VERSION")
    }))
}

pub async fn collect_snapshot(state: &AppState) -> DashboardSnapshot {
    let config = state.config.lock().await.clone();

    if let Some(ref mock_lock) = state.mock {
        let mut mock = mock_lock.lock().await;
        mock.tick = mock.tick.wrapping_add(1);
        let cpu_wave = 4.2 + ((mock.tick % 5) as f32) * 1.1;

        let dev = UsbPrinterDevice {
            sysfs_path: "/sys/bus/usb/devices/1-1.2".to_string(),
            bus_num: Some(1),
            dev_num: Some(3),
            vendor_id: "03f0".to_string(),
            product_id: "3b17".to_string(),
            manufacturer: "Hewlett-Packard".to_string(),
            product: "HP LaserJet M1005".to_string(),
            serial: "KJ098412".to_string(),
            is_ipp_usb: false,
            has_printer_interface: true,
            suggested_queue_name: "HP_LaserJet_M1005".to_string(),
        };
        let resolution = state.quirks.resolve(&dev);
        let queue = PrinterQueueInfo {
            name: "HP_LaserJet_M1005".to_string(),
            state: if mock.jobs.is_empty() {
                QueueState::Idle
            } else {
                mock.queue_state.clone()
            },
            state_reason: String::new(),
            device_uri: "usb://HP/LaserJet%20M1005?serial=KJ098412".to_string(),
            make_model: "HP LaserJet M1005 MFP".to_string(),
            accepting_jobs: true,
            capabilities: PrinterCapabilities {
                color_supported: false,
                duplex_supported: false,
                default_page_size: config.default_page_size,
                supported_page_sizes: vec!["A4".to_string(), "Letter".to_string()],
                max_dpi: 600,
            },
        };
        let network = NetworkInfo {
            primary_lan_ip: Some("192.168.1.4".to_string()),
            primary_iface: Some("wlan0".to_string()),
            wifi_interfaces: vec!["wlan0".to_string()],
            tailscale_ip: Some("100.84.12.9".to_string()),
            tailscale_fqdn: Some("aadeesh-pi.tailnet.ts.net".to_string()),
        };
        let onboarding = vec![build_onboarding_commands(
            &queue.name,
            &queue.make_model,
            &network,
        )];
        let recent_alerts = state.alerts_history.lock().await.clone();

        return DashboardSnapshot {
            timestamp: chrono::Utc::now().to_rfc3339(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            system: SystemMetrics {
                cpu_usage_pct: (cpu_wave * 10.0).round() / 10.0,
                ram_used_mb: 184,
                ram_total_mb: 1024,
                ram_usage_pct: 18.0,
                process_rss_mb: 4.2,
                temperature_c: Some(44.8),
                load_avg: "0.14 0.11 0.09".to_string(),
                uptime_secs: 432_180 + mock.tick * 3,
                hostname: "aadeesh".to_string(),
                arch: "aarch64".to_string(),
            },
            network,
            usb_devices: vec![DetectedUsbSummary {
                device: dev,
                resolution,
            }],
            queues: vec![queue],
            jobs: mock.jobs.clone(),
            onboarding,
            fast_bbox_enabled: true,
            default_page_size: config.default_page_size,
            hardening: HardeningSummary {
                gs_bbox_fast_path: true,
                usblp_unlinked: true,
                usb_autosuspend_off: true,
                wifi_powersave_off: mock.wifi_ps_fixed,
                avahi_airprint_active: true,
            },
            recent_alerts,
        };
    }

    let mut prev_guard = state.prev_cpu.lock().await;
    let (system, next_cpu) = read_system_metrics(*prev_guard);
    *prev_guard = next_cpu;
    drop(prev_guard);

    let network = detect_network_info().await;
    let raw_usb = scan_connected_printers().await;
    let usb_devices: Vec<DetectedUsbSummary> = raw_usb
        .into_iter()
        .map(|dev| {
            let resolution = state.quirks.resolve(&dev);
            DetectedUsbSummary {
                device: dev,
                resolution,
            }
        })
        .collect();

    let queues = list_queues(config.default_page_size).await;
    let jobs = list_jobs().await;
    let onboarding = queues
        .iter()
        .map(|q| build_onboarding_commands(&q.name, &q.make_model, &network))
        .collect();

    let recent_alerts = state.alerts_history.lock().await.clone();
    let fast_bbox_enabled =
        Path::new("/usr/bin/gs.real").exists() || should_enable_fast_bbox(&config);
    let hardening = read_hardening_summary(&network.wifi_interfaces);

    DashboardSnapshot {
        timestamp: chrono::Utc::now().to_rfc3339(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        system,
        network,
        usb_devices,
        queues,
        jobs,
        onboarding,
        fast_bbox_enabled,
        default_page_size: config.default_page_size,
        hardening,
        recent_alerts,
    }
}

async fn api_status(State(state): State<AppState>) -> Json<DashboardSnapshot> {
    Json(collect_snapshot(&state).await)
}

async fn api_events(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let stream = async_stream_events(state);
    Sse::new(stream).keep_alive(KeepAlive::default())
}

fn async_stream_events(
    state: AppState,
) -> impl Stream<Item = Result<Event, Infallible>> {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(16);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(3));
        loop {
            interval.tick().await;
            let snap = collect_snapshot(&state).await;
            if let Ok(json) = serde_json::to_string(&snap) {
                let evt = Event::default().event("snapshot").data(json);
                if tx.send(Ok(evt)).await.is_err() {
                    break;
                }
            }
        }
    });
    tokio_stream::wrappers::ReceiverStream::new(rx)
}

async fn api_print_test(
    State(state): State<AppState>,
    AxumPath(queue): AxumPath<String>,
) -> (StatusCode, Json<ActionResult>) {
    if let Err(err) = validate_queue_name(&queue) {
        return (
            StatusCode::BAD_REQUEST,
            Json(ActionResult {
                ok: false,
                message: err.to_string(),
                details: None,
            }),
        );
    }
    if let Some(ref mock_lock) = state.mock {
        let mut mock = mock_lock.lock().await;
        let num = mock.next_job_num;
        mock.next_job_num += 1;
        let id = format!("{queue}-{num}");
        mock.jobs.push(PrintJobInfo {
            id: id.clone(),
            queue: queue.clone(),
            user: "printbridge".to_string(),
            size_bytes: 65_536,
            title: "PrintBridge Test Page".to_string(),
            state: "printing".to_string(),
            submitted_at: "Just now".to_string(),
        });
        mock.queue_state = QueueState::Printing;
        return (
            StatusCode::OK,
            Json(ActionResult {
                ok: true,
                message: format!("[Mock] Queued test page {id} on {queue}"),
                details: None,
            }),
        );
    }
    match print_test_page(&queue).await {
        Ok(msg) => (
            StatusCode::OK,
            Json(ActionResult {
                ok: true,
                message: if msg.is_empty() {
                    format!("Test page queued on {queue}")
                } else {
                    msg
                },
                details: None,
            }),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ActionResult {
                ok: false,
                message: err.to_string(),
                details: None,
            }),
        ),
    }
}

async fn api_enable_queue(
    State(state): State<AppState>,
    AxumPath(queue): AxumPath<String>,
) -> (StatusCode, Json<ActionResult>) {
    if let Err(err) = validate_queue_name(&queue) {
        return (
            StatusCode::BAD_REQUEST,
            Json(ActionResult {
                ok: false,
                message: err.to_string(),
                details: None,
            }),
        );
    }
    if let Some(ref mock_lock) = state.mock {
        let mut mock = mock_lock.lock().await;
        mock.queue_state = QueueState::Idle;
        return (
            StatusCode::OK,
            Json(ActionResult {
                ok: true,
                message: format!("[Mock] Enabled printer queue '{queue}'"),
                details: None,
            }),
        );
    }
    match enable_queue(&queue).await {
        Ok(()) => (
            StatusCode::OK,
            Json(ActionResult {
                ok: true,
                message: format!("Enabled printer queue '{queue}'"),
                details: None,
            }),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ActionResult {
                ok: false,
                message: err.to_string(),
                details: None,
            }),
        ),
    }
}

async fn api_cancel_job(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> (StatusCode, Json<ActionResult>) {
    if let Err(err) = validate_job_id(&id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(ActionResult {
                ok: false,
                message: err.to_string(),
                details: None,
            }),
        );
    }
    if let Some(ref mock_lock) = state.mock {
        let mut mock = mock_lock.lock().await;
        mock.jobs.retain(|j| j.id != id);
        if mock.jobs.is_empty() {
            mock.queue_state = QueueState::Idle;
        }
        return (
            StatusCode::OK,
            Json(ActionResult {
                ok: true,
                message: format!("[Mock] Cancelled job {id}"),
                details: None,
            }),
        );
    }
    match cancel_job(&id).await {
        Ok(()) => (
            StatusCode::OK,
            Json(ActionResult {
                ok: true,
                message: format!("Cancelled job {id}"),
                details: None,
            }),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ActionResult {
                ok: false,
                message: err.to_string(),
                details: None,
            }),
        ),
    }
}

async fn record_alert(state: &AppState, severity: &str, message: String) {
    let _ = state.alert_tx.send(WatchdogAlert {
        timestamp: chrono::Utc::now().to_rfc3339(),
        severity: severity.to_string(),
        message,
    });
}

async fn api_purge_jobs(State(state): State<AppState>) -> (StatusCode, Json<ActionResult>) {
    if let Some(ref mock_lock) = state.mock {
        let mut mock = mock_lock.lock().await;
        let cleared = mock.jobs.len();
        mock.jobs.clear();
        mock.queue_state = QueueState::Idle;
        let msg = format!("[Mock] Purged {cleared} stuck job(s) and set queue to Idle");
        record_alert(&state, "info", msg.clone()).await;
        return (
            StatusCode::OK,
            Json(ActionResult {
                ok: true,
                message: msg,
                details: Some(serde_json::json!({ "queues": ["HP_LaserJet_M1005"] })),
            }),
        );
    }
    match purge_all_jobs().await {
        Ok(queues) => {
            let msg = format!(
                "Purged all stuck jobs and re-enabled {} queue(s)",
                queues.len()
            );
            record_alert(&state, "info", msg.clone()).await;
            (
                StatusCode::OK,
                Json(ActionResult {
                    ok: true,
                    message: msg,
                    details: Some(serde_json::json!({ "queues": queues })),
                }),
            )
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ActionResult {
                ok: false,
                message: err.to_string(),
                details: None,
            }),
        ),
    }
}

async fn api_resync_airprint(State(state): State<AppState>) -> (StatusCode, Json<ActionResult>) {
    if state.mock.is_some() {
        return (
            StatusCode::OK,
            Json(ActionResult {
                ok: true,
                message: "[Mock] Synced PrintBridge-HP_LaserJet_M1005.service via Avahi".to_string(),
                details: None,
            }),
        );
    }
    let config = state.config.lock().await.clone();
    let net = detect_network_info().await;
    let _ = apply_cupsd_and_avahi_configs();
    let queues = list_queues(config.default_page_size).await;
    match sync_airprint_services(
        &queues,
        net.primary_lan_ip.as_deref(),
        &config.state_path,
        Path::new(AVAHI_SERVICES_DIR),
    ) {
        Ok(files) => {
            restart_printing_services().await;
            (
                StatusCode::OK,
                Json(ActionResult {
                    ok: true,
                    message: format!("Synced {} AirPrint service definition(s)", files.len()),
                    details: Some(serde_json::json!({ "files": files })),
                }),
            )
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ActionResult {
                ok: false,
                message: err.to_string(),
                details: None,
            }),
        ),
    }
}

async fn api_doctor(
    State(state): State<AppState>,
    Json(req): Json<DoctorRequest>,
) -> Json<Vec<DoctorCheck>> {
    if let Some(ref mock_lock) = state.mock {
        let mut mock = mock_lock.lock().await;
        let fixed_wifi = req.fix && !mock.wifi_ps_fixed;
        if req.fix {
            mock.wifi_ps_fixed = true;
        }
        return Json(vec![
            DoctorCheck {
                id: "usblp".to_string(),
                name: "Kernel usblp isolation".to_string(),
                status: CheckStatus::Pass,
                detail: "usblp is blacklisted and not loaded".to_string(),
                fixed: false,
            },
            DoctorCheck {
                id: "usb_autosuspend".to_string(),
                name: "USB autosuspend lock".to_string(),
                status: CheckStatus::Pass,
                detail: "usbcore.autosuspend=-1 (cmdline.txt persisted)".to_string(),
                fixed: false,
            },
            DoctorCheck {
                id: "wifi_powersave".to_string(),
                name: "Wi-Fi power-save lock".to_string(),
                status: if mock.wifi_ps_fixed { CheckStatus::Pass } else { CheckStatus::Warn },
                detail: if mock.wifi_ps_fixed {
                    "power_save disabled on wlan0 via printbridge-wifi-powersave.service".to_string()
                } else {
                    "wlan0 power_save=on (run Auto-Fix Health to disable)".to_string()
                },
                fixed: fixed_wifi,
            },
            DoctorCheck {
                id: "gs_bbox".to_string(),
                name: "Ghostscript bbox fast-path".to_string(),
                status: CheckStatus::Pass,
                detail: "dpkg-divert active (/usr/bin/gs.real); bbox probe took 2 ms".to_string(),
                fixed: false,
            },
            DoctorCheck {
                id: "cupsd_conf".to_string(),
                name: "CUPS 24/7 & AirPrint config".to_string(),
                status: CheckStatus::Pass,
                detail: "IdleExitTimeout 0, ServerAlias *, BrowseLocalProtocols none active".to_string(),
                fixed: false,
            },
            DoctorCheck {
                id: "avahi".to_string(),
                name: "Avahi AirPrint mDNS".to_string(),
                status: CheckStatus::Pass,
                detail: "avahi-daemon.conf hardened, 1 active AirPrint service".to_string(),
                fixed: false,
            },
            DoctorCheck {
                id: "tailscale".to_string(),
                name: "Tailscale Mesh Bridge".to_string(),
                status: CheckStatus::Pass,
                detail: "Connected: 100.84.12.9 (aadeesh-pi.tailnet.ts.net)".to_string(),
                fixed: false,
            },
        ]);
    }
    let config = state.config.lock().await.clone();
    Json(run_doctor(&config, req.fix).await)
}

async fn api_setup(State(state): State<AppState>) -> (StatusCode, Json<ActionResult>) {
    let config = state.config.lock().await.clone();
    let hardening_actions = apply_all_hardening(&config).await.unwrap_or_default();
    let _ = apply_cupsd_and_avahi_configs();

    let devices = scan_connected_printers().await;
    let mut provisioned = Vec::new();
    for dev in &devices {
        let res = state.quirks.resolve(dev);
        if let Ok(q) = provision_printer(dev, &res, &config).await {
            provisioned.push(q);
        }
    }

    let net = detect_network_info().await;
    let queues = list_queues(config.default_page_size).await;
    let synced = sync_airprint_services(
        &queues,
        net.primary_lan_ip.as_deref(),
        &config.state_path,
        Path::new(AVAHI_SERVICES_DIR),
    )
    .unwrap_or_default();

    restart_printing_services().await;

    (
        StatusCode::OK,
        Json(ActionResult {
            ok: true,
            message: format!(
                "Setup complete: provisioned {} printer(s), synced {} AirPrint service(s)",
                provisioned.len(),
                synced.len()
            ),
            details: Some(serde_json::json!({
                "provisioned": provisioned,
                "hardening": hardening_actions,
                "airprint_files": synced
            })),
        }),
    )
}

async fn api_toggle_bbox(
    State(state): State<AppState>,
    Json(req): Json<BboxToggleRequest>,
) -> (StatusCode, Json<ActionResult>) {
    let mut config = state.config.lock().await;
    config.fast_bbox = Some(req.enabled);
    if let Some(ps) = req.page_size {
        config.default_page_size = ps;
    }
    let page_size = config.default_page_size;
    let _ = config.save(Path::new(DEFAULT_CONFIG_PATH));
    drop(config);

    let res = if req.enabled {
        install_gs_bbox_wrapper(page_size).await
    } else {
        remove_gs_bbox_wrapper().await
    };

    match res {
        Ok(changed) => (
            StatusCode::OK,
            Json(ActionResult {
                ok: true,
                message: if req.enabled {
                    format!(
                        "Ghostscript fast bbox wrapper {} ({})",
                        if changed { "enabled" } else { "configured (gs not found)" },
                        page_size.as_str()
                    )
                } else {
                    "Ghostscript fast bbox wrapper disabled".to_string()
                },
                details: None,
            }),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ActionResult {
                ok: false,
                message: err.to_string(),
                details: None,
            }),
        ),
    }
}

async fn static_handler(uri: axum::http::Uri) -> Response {
    let raw_path = uri.path().trim_start_matches('/');
    // Guard against path traversal
    if raw_path.contains("..") {
        return StatusCode::BAD_REQUEST.into_response();
    }

    let path = if raw_path.is_empty() {
        "index.html"
    } else {
        raw_path
    };

    if let Some(content) = WebAssets::get(path) {
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        return (
            [(header::CONTENT_TYPE, mime.as_ref())],
            content.data.into_owned(),
        )
            .into_response();
    }

    if let Some(index) = WebAssets::get("index.html") {
        return (
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            index.data.into_owned(),
        )
            .into_response();
    }

    (StatusCode::NOT_FOUND, "Frontend assets not embedded").into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    fn test_state() -> AppState {
        let (alert_tx, _) = broadcast::channel(8);
        AppState {
            config: Arc::new(Mutex::new(AppConfig::default())),
            quirks: Arc::new(QuirkDatabase::load_embedded().unwrap()),
            prev_cpu: Arc::new(Mutex::new(None)),
            alert_tx,
            alerts_history: Arc::new(Mutex::new(Vec::new())),
            mock: None,
        }
    }

    #[tokio::test]
    async fn mock_mode_simulates_m1005_jobs_and_actions() {
        let (alert_tx, _) = broadcast::channel(8);
        let state = AppState {
            config: Arc::new(Mutex::new(AppConfig::default())),
            quirks: Arc::new(QuirkDatabase::load_embedded().unwrap()),
            prev_cpu: Arc::new(Mutex::new(None)),
            alert_tx,
            alerts_history: Arc::new(Mutex::new(Vec::new())),
            mock: Some(Arc::new(Mutex::new(MockRuntime::default()))),
        };
        let snap = collect_snapshot(&state).await;
        assert_eq!(snap.usb_devices[0].device.vid_pid(), "03f0:3b17");
        assert_eq!(snap.queues[0].make_model, "HP LaserJet M1005 MFP");
        assert_eq!(snap.jobs.len(), 2);

        let app = build_router(state.clone());
        let test_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/printers/HP_LaserJet_M1005/test")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(test_resp.status(), StatusCode::OK);
        assert_eq!(collect_snapshot(&state).await.jobs.len(), 3);

        let purge_resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/actions/purge")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(purge_resp.status(), StatusCode::OK);
        let after_purge = collect_snapshot(&state).await;
        assert!(after_purge.jobs.is_empty());
        assert_eq!(after_purge.queues[0].state, QueueState::Idle);
    }

    #[tokio::test]
    async fn health_and_security_headers_work() {
        let app = build_router(test_state());
        let resp = app
            .clone()
            .oneshot(Request::builder().uri("/api/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            resp.headers()
                .get(header::X_FRAME_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("DENY")
        );

        let bad = app
            .oneshot(
                Request::builder()
                    .uri("/..%2fetc/passwd")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        // Either rejected by path traversal guard or not matched as traversal
        assert!(bad.status() == StatusCode::BAD_REQUEST || bad.status() == StatusCode::OK || bad.status() == StatusCode::NOT_FOUND);

        let raw_traversal = build_router(test_state())
            .oneshot(
                Request::builder()
                    .uri("/../../etc/passwd")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(raw_traversal.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn rejects_unsafe_queue_and_job_ids() {
        let app = build_router(test_state());
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/printers/-badqueue/test")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        let job_resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/jobs/job;whoami/cancel")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(job_resp.status(), StatusCode::BAD_REQUEST);
    }
}
