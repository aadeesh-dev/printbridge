use crate::usb::UsbPrinterDevice;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

const EMBEDDED_QUIRKS_JSON: &str = include_str!("../assets/quirks.json");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuirkDatabase {
    pub schema_version: u32,
    pub profiles: Vec<QuirkProfile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuirkProfile {
    pub id: String,
    pub vendor_id: String,
    pub product_id: String,
    pub manufacturer: String,
    pub model: String,
    #[serde(default)]
    pub match_patterns: Vec<String>,
    pub driver_family: String,
    #[serde(default)]
    pub apt_packages: Vec<String>,
    #[serde(default)]
    pub ppd_patterns: Vec<String>,
    pub preferred_backend: String,
    #[serde(default)]
    pub avoid_backends: Vec<String>,
    #[serde(default)]
    pub requires_firmware: bool,
    pub firmware_command: Option<String>,
    #[serde(default)]
    pub fast_bbox_recommended: bool,
    #[serde(default)]
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DriverResolution {
    QuirkMatched {
        profile: Box<QuirkProfile>,
        match_type: String,
    },
    IppUsbDriverless {
        recommended_packages: Vec<String>,
        ppd_target: String,
        notes: String,
    },
    PpdFallback {
        search_terms: Vec<String>,
        notes: String,
    },
}

impl QuirkDatabase {
    pub fn load_embedded() -> Result<Self> {
        serde_json::from_str(EMBEDDED_QUIRKS_JSON).context("failed to parse embedded quirks.json")
    }

    pub fn resolve(&self, device: &UsbPrinterDevice) -> DriverResolution {
        let vid = device.vendor_id.trim().to_ascii_lowercase();
        let pid = device.product_id.trim().to_ascii_lowercase();

        // 1. Exact USB VID:PID match takes top priority (guarantees legacy GDI quirks
        //    such as foo2zjs/foo2xqx/CAPT never get misclassified).
        if let Some(profile) = self
            .profiles
            .iter()
            .find(|p| p.vendor_id.eq_ignore_ascii_case(&vid) && p.product_id.eq_ignore_ascii_case(&pid))
        {
            return DriverResolution::QuirkMatched {
                profile: Box::new(profile.clone()),
                match_type: "exact_vid_pid".to_string(),
            };
        }

        // 2. Modern IPP-USB driverless printer (interface class 07/01/04).
        if device.is_ipp_usb {
            return DriverResolution::IppUsbDriverless {
                recommended_packages: vec!["ipp-usb".to_string(), "cups-ipp-utils".to_string()],
                ppd_target: "everywhere".to_string(),
                notes: "Native IPP-USB interface detected; auto-configuring driverless AirPrint/everywhere queue via ipp-usb.".to_string(),
            };
        }

        // 3. Fuzzy manufacturer + product pattern match against quirks database.
        let haystack = format!("{} {}", device.manufacturer, device.product).to_ascii_lowercase();
        if !haystack.trim().is_empty() {
            for profile in &self.profiles {
                let mfg_ok = profile.manufacturer.is_empty()
                    || haystack.contains(&profile.manufacturer.to_ascii_lowercase());
                if mfg_ok
                    && profile
                        .match_patterns
                        .iter()
                        .any(|pat| haystack.contains(&pat.to_ascii_lowercase()))
                {
                    return DriverResolution::QuirkMatched {
                        profile: Box::new(profile.clone()),
                        match_type: "fuzzy_model".to_string(),
                    };
                }
            }
        }

        // 4. Generic CUPS PPD fuzzy fallback (`lpinfo -m`).
        let mut search_terms = Vec::new();
        for token in device
            .product
            .split_whitespace()
            .chain(device.manufacturer.split_whitespace())
        {
            let clean = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
            if clean.len() >= 2 && !search_terms.iter().any(|s: &String| s.eq_ignore_ascii_case(clean)) {
                search_terms.push(clean.to_string());
            }
        }

        DriverResolution::PpdFallback {
            search_terms,
            notes: "Unknown printer model; falling back to fuzzy PPD matching via CUPS lpinfo -m."
                .to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_dev(vid: &str, pid: &str, mfg: &str, prod: &str, ipp_usb: bool) -> UsbPrinterDevice {
        UsbPrinterDevice {
            sysfs_path: "/sys/bus/usb/devices/1-1".to_string(),
            bus_num: Some(1),
            dev_num: Some(2),
            vendor_id: vid.to_string(),
            product_id: pid.to_string(),
            manufacturer: mfg.to_string(),
            product: prod.to_string(),
            serial: "TEST123".to_string(),
            is_ipp_usb: ipp_usb,
            has_printer_interface: true,
            suggested_queue_name: "Test_Printer".to_string(),
        }
    }

    #[test]
    fn embedded_quirks_parses_and_contains_required_printers() {
        let db = QuirkDatabase::load_embedded().expect("quirks.json must parse");
        assert!(db.profiles.len() >= 20);

        let m1005 = make_dev("03f0", "3b17", "Hewlett-Packard", "HP LaserJet M1005", false);
        match db.resolve(&m1005) {
            DriverResolution::QuirkMatched { profile, match_type } => {
                assert_eq!(match_type, "exact_vid_pid");
                assert_eq!(profile.driver_family, "foo2xqx");
                assert!(profile.avoid_backends.contains(&"hp:/usb/".to_string()));
                assert!(!profile.requires_firmware);
            }
            other => panic!("expected QuirkMatched, got {other:?}"),
        }

        let lj1020 = make_dev("03f0", "2b17", "Hewlett-Packard", "HP LaserJet 1020", false);
        match db.resolve(&lj1020) {
            DriverResolution::QuirkMatched { profile, .. } => {
                assert_eq!(profile.driver_family, "foo2zjs");
                assert!(profile.requires_firmware);
                assert!(profile
                    .firmware_command
                    .as_deref()
                    .unwrap_or_default()
                    .contains("arm2hpdl"));
            }
            other => panic!("expected QuirkMatched, got {other:?}"),
        }

        let canon = make_dev("04a9", "2676", "Canon", "Canon CAPT USB Device", false);
        match db.resolve(&canon) {
            DriverResolution::QuirkMatched { profile, .. } => {
                assert_eq!(profile.driver_family, "capt");
            }
            other => panic!("expected QuirkMatched, got {other:?}"),
        }
    }

    #[test]
    fn resolves_ipp_usb_and_fuzzy_fallback() {
        let db = QuirkDatabase::load_embedded().unwrap();

        let modern = make_dev("04f9", "9999", "Brother", "MFC-L2750DW", true);
        match db.resolve(&modern) {
            DriverResolution::IppUsbDriverless { ppd_target, .. } => {
                assert_eq!(ppd_target, "everywhere");
            }
            other => panic!("expected IppUsbDriverless, got {other:?}"),
        }

        let unknown = make_dev("1234", "abcd", "Epson", "EcoTank ET-2850", false);
        match db.resolve(&unknown) {
            DriverResolution::PpdFallback { search_terms, .. } => {
                assert!(search_terms.iter().any(|t| t == "ET-2850"));
            }
            other => panic!("expected PpdFallback, got {other:?}"),
        }
    }
}
