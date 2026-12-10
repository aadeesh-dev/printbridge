#!/usr/bin/env bash
set -euo pipefail

# PrintBridge Universal Installer (Debian / Ubuntu / Raspberry Pi OS / Linux / macOS)
# Usage: curl -fsSL https://raw.githubusercontent.com/aadeesh-dev/printbridge/main/scripts/install.sh | sudo bash

REPO="${PRINTBRIDGE_REPO:-aadeesh-dev/printbridge}"
REQUESTED_VERSION="${PRINTBRIDGE_VERSION:-latest}"

OS_RAW="$(uname -s)"
ARCH_RAW="$(uname -m)"

case "$OS_RAW" in
  Linux)
    if [[ "${EUID:-$(id -u)}" -ne 0 ]]; then
      echo "Error: On Linux, please run as root (e.g., curl ... | sudo bash)." >&2
      exit 1
    fi
    case "$ARCH_RAW" in
      aarch64|arm64)
        RUST_TARGET="aarch64-unknown-linux-musl"
        DEB_ARCH="arm64"
        ;;
      armv7l|armv7|armhf)
        RUST_TARGET="armv7-unknown-linux-musleabihf"
        DEB_ARCH="armhf"
        ;;
      x86_64|amd64)
        RUST_TARGET="x86_64-unknown-linux-musl"
        DEB_ARCH="amd64"
        ;;
      *)
        echo "Unsupported Linux architecture: $ARCH_RAW" >&2
        exit 1
        ;;
    esac
    if command -v dpkg >/dev/null 2>&1; then
      DEB_ARCH="$(dpkg --print-architecture)"
    fi
    ;;
  Darwin)
    case "$ARCH_RAW" in
      arm64|aarch64) RUST_TARGET="aarch64-apple-darwin" ;;
      x86_64) RUST_TARGET="x86_64-apple-darwin" ;;
      *)
        echo "Unsupported macOS architecture: $ARCH_RAW" >&2
        exit 1
        ;;
    esac
    DEB_ARCH="none"
    ;;
  *)
    echo "Unsupported OS: $OS_RAW" >&2
    exit 1
    ;;
esac

if ! command -v curl >/dev/null 2>&1; then
  echo "Error: curl is required to download PrintBridge." >&2
  exit 1
fi

echo "[1/5] Resolving release tag from GitHub..."
if [[ "$REQUESTED_VERSION" == "latest" ]]; then
  TAG="$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest" \
    | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
    | head -n1)"
  if [[ -z "$TAG" ]]; then
    echo "Error: could not resolve latest release tag from GitHub API." >&2
    exit 1
  fi
else
  TAG="$REQUESTED_VERSION"
fi
VERSION="${TAG#v}"
BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"
echo "      Selected release: ${TAG} (${OS_RAW} / ${RUST_TARGET})"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

verify_sha256() {
  local asset_name="$1"
  local file_path="$2"
  local expected actual
  expected="$(grep -E "[[:space:]]${asset_name}\$" "${TMP_DIR}/SHA256SUMS.txt" | awk '{print $1}' | head -n1 || true)"
  if [[ -z "$expected" ]]; then
    echo "Error: checksum for ${asset_name} not found in SHA256SUMS.txt." >&2
    exit 1
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$file_path" | awk '{print $1}')"
  else
    actual="$(shasum -a 256 "$file_path" | awk '{print $1}')"
  fi
  if [[ "$expected" != "$actual" ]]; then
    echo "Error: SHA256 mismatch for ${asset_name} (expected ${expected}, got ${actual})." >&2
    exit 1
  fi
  echo "      SHA256 verified: ${asset_name}"
}

echo "[2/5] Downloading SHA256SUMS.txt..."
curl -fsSL "${BASE_URL}/SHA256SUMS.txt" -o "${TMP_DIR}/SHA256SUMS.txt"

if [[ "$OS_RAW" == "Darwin" ]]; then
  ASSET="printbridge-${VERSION}-${RUST_TARGET}.tar.gz"
  echo "[3/5] Downloading ${ASSET}..."
  curl -fsSL "${BASE_URL}/${ASSET}" -o "${TMP_DIR}/${ASSET}"
  verify_sha256 "$ASSET" "${TMP_DIR}/${ASSET}"

  echo "[4/5] Installing binary to /usr/local/bin/printbridge..."
  tar -xzf "${TMP_DIR}/${ASSET}" -C "$TMP_DIR"
  mkdir -p /usr/local/bin
  install -m 0755 "${TMP_DIR}/printbridge" /usr/local/bin/printbridge
  echo "[5/5] Complete! Run 'printbridge serve --mock' to preview the Web UI at http://127.0.0.1:9100"
  exit 0
fi

if command -v apt-get >/dev/null 2>&1 && [[ "$DEB_ARCH" != "none" ]]; then
  echo "[3/5] Installing CUPS, Avahi, IPP-USB, and Ghostscript prerequisites..."
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  apt-get install -y --no-install-recommends \
    cups \
    cups-client \
    avahi-daemon \
    avahi-utils \
    ipp-usb \
    ghostscript \
    poppler-utils \
    usbutils \
    iw \
    ca-certificates

  ASSET="printbridge_${VERSION}_${DEB_ARCH}.deb"
  echo "[4/5] Downloading and verifying ${ASSET}..."
  curl -fsSL "${BASE_URL}/${ASSET}" -o "${TMP_DIR}/${ASSET}"
  verify_sha256 "$ASSET" "${TMP_DIR}/${ASSET}"
  dpkg -i "${TMP_DIR}/${ASSET}" || apt-get install -f -y
else
  ASSET="printbridge-${VERSION}-${RUST_TARGET}.tar.gz"
  echo "[3/5] Downloading and verifying ${ASSET}..."
  curl -fsSL "${BASE_URL}/${ASSET}" -o "${TMP_DIR}/${ASSET}"
  verify_sha256 "$ASSET" "${TMP_DIR}/${ASSET}"

  echo "[4/5] Installing static binary, systemd unit, and udev rule..."
  tar -xzf "${TMP_DIR}/${ASSET}" -C "$TMP_DIR"
  install -m 0755 "${TMP_DIR}/printbridge" /usr/bin/printbridge
  curl -fsSL "https://raw.githubusercontent.com/${REPO}/${TAG}/systemd/printbridge.service" \
    -o /etc/systemd/system/printbridge.service
  curl -fsSL "https://raw.githubusercontent.com/${REPO}/${TAG}/scripts/99-printbridge.rules" \
    -o /etc/udev/rules.d/99-printbridge.rules
  command -v udevadm >/dev/null 2>&1 && udevadm control --reload-rules || true
  command -v systemctl >/dev/null 2>&1 && systemctl daemon-reload || true
fi

echo "[5/5] Provisioning printers, applying SBC hardening, and starting printbridge.service..."
mkdir -p /etc/printbridge /var/lib/printbridge
printbridge setup || true
if command -v systemctl >/dev/null 2>&1; then
  systemctl enable --now printbridge.service
fi

LAN_IP="$(ip -4 -o route get 1.1.1.1 2>/dev/null | awk '{for(i=1;i<=NF;i++) if($i=="src") print $(i+1)}' | head -n1 || true)"
echo ""
echo "PrintBridge ${TAG} installed and running!"
echo "Web Dashboard: http://${LAN_IP:-127.0.0.1}:9100"
echo "Diagnostics:   sudo printbridge doctor"
echo "Rollback:      sudo printbridge uninstall"
