#!/usr/bin/env bash
set -euo pipefail

# Builds Debian (.deb) packages for PrintBridge from compiled static binaries.
# Usage: ./scripts/build-deb.sh <version> <deb_arch> <binary_path> [output_dir]
# Example: ./scripts/build-deb.sh 0.1.0 arm64 target/aarch64-unknown-linux-musl/release/printbridge dist/

VERSION="${1:-0.1.0}"
DEB_ARCH="${2:-amd64}"
BIN_PATH="${3:-target/release/printbridge}"
OUT_DIR="${4:-dist}"

if [[ ! -f "$BIN_PATH" ]]; then
  echo "Error: binary not found at $BIN_PATH" >&2
  exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT

PKG_ROOT="${STAGE_DIR}/printbridge_${VERSION}_${DEB_ARCH}"
mkdir -p \
  "${PKG_ROOT}/DEBIAN" \
  "${PKG_ROOT}/usr/bin" \
  "${PKG_ROOT}/etc/systemd/system" \
  "${PKG_ROOT}/etc/udev/rules.d" \
  "${PKG_ROOT}/etc/printbridge" \
  "${PKG_ROOT}/var/lib/printbridge"

install -m 0755 "$BIN_PATH" "${PKG_ROOT}/usr/bin/printbridge"
install -m 0644 "${ROOT_DIR}/systemd/printbridge.service" "${PKG_ROOT}/etc/systemd/system/printbridge.service"
install -m 0644 "${ROOT_DIR}/scripts/99-printbridge.rules" "${PKG_ROOT}/etc/udev/rules.d/99-printbridge.rules"

cat > "${PKG_ROOT}/DEBIAN/control" <<EOF
Package: printbridge
Version: ${VERSION}
Section: net
Priority: optional
Architecture: ${DEB_ARCH}
Maintainer: PrintBridge Contributors <maintainers@printbridge.dev>
Depends: cups, cups-client, avahi-daemon, avahi-utils, ghostscript, poppler-utils, usbutils
Recommends: ipp-usb, printer-driver-foo2zjs, printer-driver-brlaser, printer-driver-splix, iw
Description: Universal USB Print Server and AirPrint/IPP Bridge
 PrintBridge transforms any Raspberry Pi or Linux server into a zero-config
 AirPrint, IPP Everywhere, and Tailscale print bridge for both modern IPP-USB
 and legacy host-based GDI USB printers.
EOF

cat > "${PKG_ROOT}/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
mkdir -p /etc/printbridge /var/lib/printbridge
if command -v udevadm >/dev/null 2>&1; then
  udevadm control --reload-rules || true
fi
if command -v systemctl >/dev/null 2>&1; then
  systemctl daemon-reload || true
  systemctl enable printbridge.service || true
fi
exit 0
EOF
chmod 0755 "${PKG_ROOT}/DEBIAN/postinst"

cat > "${PKG_ROOT}/DEBIAN/prerm" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = "remove" ] && command -v systemctl >/dev/null 2>&1; then
  systemctl stop printbridge.service || true
  systemctl disable printbridge.service || true
fi
exit 0
EOF
chmod 0755 "${PKG_ROOT}/DEBIAN/prerm"

mkdir -p "$OUT_DIR"
OUT_DEB="${OUT_DIR}/printbridge_${VERSION}_${DEB_ARCH}.deb"
dpkg-deb --build --root-owner-group "$PKG_ROOT" "$OUT_DEB"
echo "Built package: $OUT_DEB"
