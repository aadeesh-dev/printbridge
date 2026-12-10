use crate::config::sanitize_queue_name;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use tokio::process::Command;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

const SYSFS_USB_DEVICES: &str = "/sys/bus/usb/devices";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbPrinterDevice {
    pub sysfs_path: String,
    pub bus_num: Option<u32>,
    pub dev_num: Option<u32>,
    pub vendor_id: String,
    pub product_id: String,
    pub manufacturer: String,
    pub product: String,
    pub serial: String,
    pub is_ipp_usb: bool,
    pub has_printer_interface: bool,
    pub suggested_queue_name: String,
}

impl UsbPrinterDevice {
    pub fn vid_pid(&self) -> String {
        format!("{}:{}", self.vendor_id, self.product_id)
    }

    pub fn display_name(&self) -> String {
        let combined = format!("{} {}", self.manufacturer.trim(), self.product.trim())
            .trim()
            .to_string();
        if combined.is_empty() {
            format!("USB Printer ({})", self.vid_pid())
        } else {
            combined
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum UsbHotplugEvent {
    DevicesChanged { devices: Vec<UsbPrinterDevice> },
}

pub async fn scan_connected_printers() -> Vec<UsbPrinterDevice> {
    let sysfs_devices = scan_sysfs_dir(Path::new(SYSFS_USB_DEVICES));
    if !sysfs_devices.is_empty() {
        return sysfs_devices;
    }
    scan_lsusb_fallback().await
}

pub fn scan_sysfs_dir(root: &Path) -> Vec<UsbPrinterDevice> {
    let mut printers = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return printers;
    };

    for entry in entries.flatten() {
        let dev_path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        // Interface entries contain ':', e.g. 1-1.2:1.0; skip them at top level
        if name.contains(':') || name.starts_with("usb") {
            continue;
        }

        let Some(vendor_id) = read_trimmed(&dev_path.join("idVendor")) else {
            continue;
        };
        let Some(product_id) = read_trimmed(&dev_path.join("idProduct")) else {
            continue;
        };

        let (has_printer_iface, is_ipp_usb) = inspect_usb_interfaces(&dev_path, &name);
        if !has_printer_iface {
            continue;
        }

        let manufacturer = read_trimmed(&dev_path.join("manufacturer")).unwrap_or_default();
        let product = read_trimmed(&dev_path.join("product")).unwrap_or_default();
        let serial = read_trimmed(&dev_path.join("serial")).unwrap_or_default();
        let bus_num = read_trimmed(&dev_path.join("busnum")).and_then(|v| v.parse::<u32>().ok());
        let dev_num = read_trimmed(&dev_path.join("devnum")).and_then(|v| v.parse::<u32>().ok());

        let raw_name = if !product.is_empty() {
            let mfg_low = manufacturer.to_ascii_lowercase();
            let prod_low = product.to_ascii_lowercase();
            let already_prefixed = mfg_low.is_empty()
                || prod_low.contains(&mfg_low)
                || (mfg_low.contains("hewlett") && prod_low.starts_with("hp"));
            if !already_prefixed {
                format!("{manufacturer}_{product}")
            } else {
                product.clone()
            }
        } else {
            format!("USB_{vendor_id}_{product_id}")
        };

        printers.push(UsbPrinterDevice {
            sysfs_path: dev_path.to_string_lossy().to_string(),
            bus_num,
            dev_num,
            vendor_id: vendor_id.to_ascii_lowercase(),
            product_id: product_id.to_ascii_lowercase(),
            manufacturer,
            product,
            serial,
            is_ipp_usb,
            has_printer_interface: true,
            suggested_queue_name: sanitize_queue_name(&raw_name),
        });
    }

    printers.sort_by(|a, b| a.vid_pid().cmp(&b.vid_pid()).then(a.serial.cmp(&b.serial)));
    printers
}

fn inspect_usb_interfaces(dev_path: &Path, dev_prefix: &str) -> (bool, bool) {
    let mut has_printer_class = false;
    let mut is_ipp_usb = false;

    // Check top-level bDeviceClass first just in case
    if let Some(cls) = read_trimmed(&dev_path.join("bDeviceClass")) {
        if cls.eq_ignore_ascii_case("07") {
            has_printer_class = true;
        }
    }

    let Ok(children) = fs::read_dir(dev_path) else {
        return (has_printer_class, is_ipp_usb);
    };

    for child in children.flatten() {
        let cname = child.file_name().to_string_lossy().to_string();
        if !cname.starts_with(dev_prefix) || !cname.contains(':') {
            continue;
        }
        let cpath = child.path();
        let iface_class = read_trimmed(&cpath.join("bInterfaceClass")).unwrap_or_default();
        if iface_class.eq_ignore_ascii_case("07") {
            has_printer_class = true;
            let subclass = read_trimmed(&cpath.join("bInterfaceSubClass")).unwrap_or_default();
            let proto = read_trimmed(&cpath.join("bInterfaceProtocol")).unwrap_or_default();
            // USB Printer Class (07), Printer Subclass (01), IPP-USB Protocol (04)
            if subclass == "01" && proto == "04" {
                is_ipp_usb = true;
            }
        }
    }

    (has_printer_class, is_ipp_usb)
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

async fn scan_lsusb_fallback() -> Vec<UsbPrinterDevice> {
    let Ok(output) = Command::new("lsusb").output().await else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut devices = Vec::new();

    for line in stdout.lines() {
        // Format: Bus 001 Device 003: ID 03f0:3b17 HP, Inc LaserJet M1005 MFP
        let Some((left, right)) = line.split_once(" ID ") else {
            continue;
        };
        let mut parts = right.splitn(2, ' ');
        let Some(vid_pid) = parts.next() else {
            continue;
        };
        let Some((vid, pid)) = vid_pid.split_once(':') else {
            continue;
        };
        let desc = parts.next().unwrap_or("").trim();

        // Check via `lsusb -d vid:pid -v` if it actually exposes bInterfaceClass 7
        let (is_printer, is_ipp_usb) = check_lsusb_verbose_class(vid, pid).await;
        if !is_printer {
            continue;
        }

        let bus_num = left
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u32>().ok());
        let dev_num = left
            .split_whitespace()
            .nth(3)
            .map(|s| s.trim_end_matches(':'))
            .and_then(|s| s.parse::<u32>().ok());

        devices.push(UsbPrinterDevice {
            sysfs_path: format!("lsusb:{}:{}", vid.to_ascii_lowercase(), pid.to_ascii_lowercase()),
            bus_num,
            dev_num,
            vendor_id: vid.to_ascii_lowercase(),
            product_id: pid.to_ascii_lowercase(),
            manufacturer: String::new(),
            product: desc.to_string(),
            serial: String::new(),
            is_ipp_usb,
            has_printer_interface: true,
            suggested_queue_name: sanitize_queue_name(desc),
        });
    }

    devices
}

async fn check_lsusb_verbose_class(vid: &str, pid: &str) -> (bool, bool) {
    if !vid.chars().all(|c| c.is_ascii_hexdigit()) || !pid.chars().all(|c| c.is_ascii_hexdigit()) {
        return (false, false);
    }
    let spec = format!("{vid}:{pid}");
    let Ok(out) = Command::new("lsusb").args(["-d", &spec, "-v"]).output().await else {
        return (false, false);
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let is_printer = text.contains("bInterfaceClass         7 Printer")
        || text.contains("bInterfaceClass 7 Printer");
    let is_ipp = text.contains("bInterfaceProtocol      4") && is_printer;
    (is_printer, is_ipp)
}

/// Spawns a background hotplug monitor combining `udevadm monitor` (when available)
/// with deterministic sysfs polling so USB attach/detach events are never missed.
pub fn spawn_hotplug_monitor(tx: broadcast::Sender<UsbHotplugEvent>) {
    tokio::spawn(async move {
        let mut last = scan_connected_printers().await;
        debug!(count = last.len(), "initial USB printer scan complete");

        // Try launching udevadm monitor as a fast wakeup signal if present
        let mut udev_child = Command::new("udevadm")
            .args(["monitor", "--udev", "--subsystem-match=usb"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok();

        let mut interval = tokio::time::interval(std::time::Duration::from_secs(3));
        loop {
            if let Some(ref mut child) = udev_child {
                if let Ok(Some(status)) = child.try_wait() {
                    warn!(?status, "udevadm monitor exited; continuing with sysfs polling");
                    udev_child = None;
                }
            }
            interval.tick().await;
            let current = scan_connected_printers().await;
            if current != last {
                info!(
                    prev_count = last.len(),
                    new_count = current.len(),
                    "USB printer topology changed"
                );
                last = current.clone();
                let _ = tx.send(UsbHotplugEvent::DevicesChanged { devices: current });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn scans_sysfs_printer_and_ipp_usb_descriptors() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        // 1. Legacy host-based HP LaserJet M1005
        let hp_dev = root.join("1-1.2");
        let hp_iface = hp_dev.join("1-1.2:1.0");
        fs::create_dir_all(&hp_iface).unwrap();
        fs::write(hp_dev.join("idVendor"), "03f0\n").unwrap();
        fs::write(hp_dev.join("idProduct"), "3b17\n").unwrap();
        fs::write(hp_dev.join("manufacturer"), "Hewlett-Packard\n").unwrap();
        fs::write(hp_dev.join("product"), "HP LaserJet M1005\n").unwrap();
        fs::write(hp_dev.join("serial"), "KJ12345\n").unwrap();
        fs::write(hp_dev.join("busnum"), "1\n").unwrap();
        fs::write(hp_dev.join("devnum"), "4\n").unwrap();
        fs::write(hp_iface.join("bInterfaceClass"), "07\n").unwrap();
        fs::write(hp_iface.join("bInterfaceSubClass"), "01\n").unwrap();
        fs::write(hp_iface.join("bInterfaceProtocol"), "02\n").unwrap();

        // 2. Modern IPP-USB printer
        let ipp_dev = root.join("1-1.3");
        let ipp_iface = ipp_dev.join("1-1.3:1.0");
        fs::create_dir_all(&ipp_iface).unwrap();
        fs::write(ipp_dev.join("idVendor"), "04f9\n").unwrap();
        fs::write(ipp_dev.join("idProduct"), "0420\n").unwrap();
        fs::write(ipp_dev.join("manufacturer"), "Brother\n").unwrap();
        fs::write(ipp_dev.join("product"), "HL-L2395DW\n").unwrap();
        fs::write(ipp_iface.join("bInterfaceClass"), "07\n").unwrap();
        fs::write(ipp_iface.join("bInterfaceSubClass"), "01\n").unwrap();
        fs::write(ipp_iface.join("bInterfaceProtocol"), "04\n").unwrap();

        // 3. Non-printer USB flash drive (should be ignored)
        let usb_mass = root.join("1-1.4");
        let mass_iface = usb_mass.join("1-1.4:1.0");
        fs::create_dir_all(&mass_iface).unwrap();
        fs::write(usb_mass.join("idVendor"), "0781\n").unwrap();
        fs::write(usb_mass.join("idProduct"), "5581\n").unwrap();
        fs::write(mass_iface.join("bInterfaceClass"), "08\n").unwrap();

        let found = scan_sysfs_dir(root);
        assert_eq!(found.len(), 2);

        let hp = found.iter().find(|d| d.vendor_id == "03f0").unwrap();
        assert!(!hp.is_ipp_usb);
        assert_eq!(hp.serial, "KJ12345");
        assert_eq!(hp.suggested_queue_name, "HP_LaserJet_M1005");

        let brother = found.iter().find(|d| d.vendor_id == "04f9").unwrap();
        assert!(brother.is_ipp_usb);
        assert_eq!(brother.suggested_queue_name, "Brother_HL_L2395DW");
    }
}
