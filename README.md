# PrintBridge

[![Release](https://img.shields.io/github/v/release/aadeesh-dev/printbridge?style=flat-square&color=0071E3)](https://github.com/aadeesh-dev/printbridge/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-34C759?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-2021%20stable-orange?style=flat-square)](Cargo.toml)
[![Platforms](https://img.shields.io/badge/platforms-arm64%20%7C%20armhf%20%7C%20amd64%20%7C%20macOS-555?style=flat-square)](.github/workflows/release.yml)

**Universal USB Print Server & AirPrint/IPP Bridge in Rust**

PrintBridge (`printbridge`) turns any Raspberry Pi, ARM single-board computer (SBC), or x86 Linux server into a zero-config **iOS/iPadOS AirPrint, macOS, Windows, Linux, and Tailscale/WireGuard** print bridge. It compiles into a single ~1.8 MB static binary with an embedded Apple-styled React 19 + Tailwind CSS v4 dashboard (`:9100`) and zero runtime Node.js or Python dependencies.

---

## Quick Install

<details open>
<summary><strong>Raspberry Pi OS / Debian / Ubuntu (One-Line Installer)</strong></summary>

Auto-detects architecture (`arm64`, `armhf`, `amd64`), verifies `SHA256SUMS.txt`, installs the `.deb` package and printing prerequisites, applies SBC hardening, provisions connected USB printers, and starts `printbridge.service`:

```bash
curl -fsSL https://raw.githubusercontent.com/aadeesh-dev/printbridge/main/scripts/install.sh | sudo bash
```

</details>

<details>
<summary><strong>Homebrew (macOS Apple Silicon / Intel &amp; Linux)</strong></summary>

```bash
brew tap aadeesh-dev/tap
brew install printbridge

# Preview the dashboard locally with simulated HP LaserJet M1005 MFP:
printbridge serve --mock --port 9100
```

</details>

<details>
<summary><strong>Docker (GHCR Multi-Arch: amd64 / arm64 / armv7)</strong></summary>

```bash
docker run -d \
  --name printbridge \
  --restart unless-stopped \
  --network host \
  --privileged \
  -v /dev/bus/usb:/dev/bus/usb \
  -v printbridge_state:/var/lib/printbridge \
  ghcr.io/aadeesh-dev/printbridge:latest
```

</details>

<details>
<summary><strong>Build from Source</strong></summary>

```bash
cd web && npm ci && npm run build && cd ..
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```

</details>

---

## Tested Printers Matrix

| Manufacturer & Model | USB VID:PID | Driver / Protocol | Backend | Status |
| --- | --- | --- | --- | --- |
| **HP LaserJet M1005 MFP** | `03f0:3b17` | `foo2xqx` | `usb://` (HPLIP avoided) | **Verified** |
| HP LaserJet 1000 / 1005 / 1018 / 1020 | `03f0:0517`–`4117` | `foo2zjs` + `arm2hpdl` | `usb://` | Supported (Quirks DB) |
| HP LaserJet P1005 / P1006 / P1007 / P1008 / P1505 | `03f0:3d17`–`4917` | `foo2xqx` + `arm2hpdl` | `usb://` | Supported (Quirks DB) |
| HP LaserJet P1102 / P1102w / CP1025 / 2600n | `03f0:002a`–`2e17` | `foo2zjs` / `foo2hp` | `usb://` | Supported (Quirks DB) |
| Canon LBP2900 / LBP3000 / LBP6000 | `04a9:2676`–`271a` | `capt` (`printer-driver-capt`) | `usb://` | Supported (Quirks DB) |
| Brother HL-L2300D / HL-1110 | `04f9:005f`, `04f9:0054` | `brlaser` | `usb://` | Supported (Quirks DB) |
| Samsung ML-2165 / ML-2160 | `04e8:331a` | `splix` | `usb://` | Supported (Quirks DB) |
| Modern Driverless IPP-USB Printers | Class `07/01/04` | `ipp-usb` + CUPS `everywhere` | `ipp://localhost:60000` | Auto-Detected |

Have a different printer? Submit a [Printer Compatibility Report](.github/ISSUE_TEMPLATE/printer_report.yml) with your `printbridge bundle` archive!

---

## Core Engineering Features

- **USB Auto-Discovery & Quirks Engine (`src/usb.rs`, `src/quirks.rs`):** Scans `/sys/bus/usb/devices` (with `lsusb` fallback), auto-configures `ipp-usb` + `everywhere`, uploads `arm2hpdl` firmware where needed, and avoids broken `hp:/usb/` HPLIP binary plugins on Debian 13+ Trixie.
- **Ghostscript `bbox` Fast-Path (`src/hardening.rs`):** Uses `dpkg-divert` on `/usr/bin/gs` -> `/usr/bin/gs.real` so `-sDEVICE=bbox` completes in `< 5 ms` instead of pegging ARM CPUs for minutes on dense vector PDFs.
- **24/7 SBC Stability & Watchdog (`src/watchdog.rs`):** Blacklists `usblp`, disables `usbcore.autosuspend=-1`, locks Wi-Fi `power_save off`, enforces `IdleExitTimeout 0` + `retry-job`, auto-resumes paused queues, and terminates runaway >95% CPU filter hangs.
- **AirPrint & Tailscale Mesh Bridge (`src/airprint.rs`, `src/network.rs`):** Generates strict `_universal._sub._ipp._tcp` Avahi XMLs with persistent UUIDs and exposes Tailscale (`100.64.0.0/10`) IPP onboarding commands in the Web UI.

---

## CLI Commands & Diagnostics

```bash
# Detect connected USB printers and inspect resolved quirks
sudo printbridge scan [--json]

# Provision printers, apply SBC hardening, and generate AirPrint Avahi XMLs
sudo printbridge setup [--fast-bbox] [--page-size a4|letter]

# Run the daemon + embedded Apple-style Web UI on :9100
sudo printbridge serve [--port 9100]

# Preview the Web UI locally without USB hardware (simulates HP LaserJet M1005 MFP)
printbridge serve --mock --port 9100

# Audit system health and auto-remediate issues
sudo printbridge doctor [--fix] [--json]

# Cancel all stuck print jobs and re-enable paused queues
sudo printbridge purge

# Create a diagnostic .tar.gz archive for GitHub bug/printer reports
sudo printbridge bundle [-o printbridge-bundle.tar.gz]

# Cleanly revert Ghostscript diversion, Avahi XMLs, cupsd.conf, and systemd service
sudo printbridge uninstall [--purge-config]
```

---

## Resource Footprint

| Metric | Measurement |
| --- | --- |
| Release Binary Size (`opt-level = "z"`, LTO, stripped) | `1.8 MB` (includes embedded Web UI + `quirks.json`) |
| Embedded Frontend Bundle (`web/dist` gzipped) | `~82 KB` total (`0.86 KB` HTML + `4.45 KB` CSS + `76.64 KB` JS) |
| Target Daemon Resident Memory (RSS) | `< 8 MB` |

---

## License

MIT — see [LICENSE](LICENSE) and [CONTRIBUTING.md](CONTRIBUTING.md).
