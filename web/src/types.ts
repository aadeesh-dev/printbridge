export type PageSize = 'a4' | 'letter';
export type ThemeMode = 'system' | 'auto' | 'light' | 'dark';

export interface SystemMetrics {
  cpu_usage_pct: number;
  ram_used_mb: number;
  ram_total_mb: number;
  ram_usage_pct: number;
  process_rss_mb: number;
  temperature_c: number | null;
  load_avg: string;
  uptime_secs: number;
  hostname: string;
  arch: string;
}

export interface HardeningSummary {
  gs_bbox_fast_path: boolean;
  usblp_unlinked: boolean;
  usb_autosuspend_off: boolean;
  wifi_powersave_off: boolean;
  avahi_airprint_active: boolean;
}

export interface NetworkInfo {
  primary_lan_ip: string | null;
  primary_iface: string | null;
  wifi_interfaces: string[];
  tailscale_ip: string | null;
  tailscale_fqdn: string | null;
}

export interface UsbPrinterDevice {
  sysfs_path: string;
  bus_num: number | null;
  dev_num: number | null;
  vendor_id: string;
  product_id: string;
  manufacturer: string;
  product: string;
  serial: string;
  is_ipp_usb: boolean;
  has_printer_interface: boolean;
  suggested_queue_name: string;
}

export interface QuirkProfile {
  id: string;
  vendor_id: string;
  product_id: string;
  manufacturer: string;
  model: string;
  driver_family: string;
  apt_packages: string[];
  preferred_backend: string;
  requires_firmware: boolean;
  notes: string;
}

export type DriverResolution =
  | {
      kind: 'quirk_matched';
      profile: QuirkProfile;
      match_type: string;
    }
  | {
      kind: 'ipp_usb_driverless';
      recommended_packages: string[];
      ppd_target: string;
      notes: string;
    }
  | {
      kind: 'ppd_fallback';
      search_terms: string[];
      notes: string;
    };

export interface DetectedUsbSummary {
  device: UsbPrinterDevice;
  resolution: DriverResolution;
}

export interface PrinterCapabilities {
  color_supported: boolean;
  duplex_supported: boolean;
  default_page_size: PageSize;
  supported_page_sizes: string[];
  max_dpi: number;
}

export interface PrinterQueueInfo {
  name: string;
  state: 'idle' | 'printing' | 'paused' | 'unknown';
  state_reason: string;
  device_uri: string;
  make_model: string;
  accepting_jobs: boolean;
  capabilities: PrinterCapabilities;
}

export interface PrintJobInfo {
  id: string;
  queue: string;
  user: string;
  size_bytes: number;
  title: string;
  state: string;
  submitted_at: string;
}

export interface OnboardingCommands {
  queue_name: string;
  make_model: string;
  local_ipp_url: string | null;
  tailscale_ipp_url: string | null;
  macos_local_cmd: string | null;
  macos_tailscale_cmd: string | null;
  windows_local_cmd: string | null;
  windows_tailscale_cmd: string | null;
  linux_local_cmd: string | null;
  linux_tailscale_cmd: string | null;
}

export interface WatchdogAlert {
  timestamp: string;
  severity: string;
  message: string;
}

export interface DoctorCheck {
  id: string;
  name: string;
  status: 'pass' | 'warn' | 'fail';
  detail: string;
  fixed: boolean;
}

export interface DashboardSnapshot {
  timestamp: string;
  version: string;
  system: SystemMetrics;
  network: NetworkInfo;
  usb_devices: DetectedUsbSummary[];
  queues: PrinterQueueInfo[];
  jobs: PrintJobInfo[];
  onboarding: OnboardingCommands[];
  fast_bbox_enabled: boolean;
  default_page_size: PageSize;
  hardening: HardeningSummary;
  recent_alerts: WatchdogAlert[];
}

export interface ActionResult {
  ok: boolean;
  message: string;
}
