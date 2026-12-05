#!/usr/bin/env bash
# ShiftVault Connector installer for Raspberry Pi OS Lite (64-bit) on Pi 3 / 4 / 5.
# Usage:   sudo bash install-pi.sh <url-of-shiftvault-connector-linux-arm64-file>
set -euo pipefail

URL="${1:-${SV_CONNECTOR_URL:-}}"
if [ "$(id -u)" -ne 0 ]; then echo "Please run with sudo:  sudo bash install-pi.sh <url>"; exit 1; fi
if [ -z "$URL" ]; then echo "Missing download address. Usage: sudo bash install-pi.sh <url>"; exit 1; fi

ARCH="$(uname -m)"
if [ "$ARCH" != "aarch64" ]; then
  echo "This Raspberry Pi is running a 32-bit system ($ARCH). Re-flash the SD card with 'Raspberry Pi OS Lite (64-bit)' and try again."
  exit 1
fi

echo "==> Installing helper packages (ffmpeg for camera pictures, avahi so 'shiftvault.local' works)"
apt-get update -y
apt-get install -y --no-install-recommends ffmpeg avahi-daemon curl ca-certificates

echo "==> Creating service user and data folder"
id shiftvault >/dev/null 2>&1 || useradd --system --home /var/lib/shiftvault-connector --shell /usr/sbin/nologin shiftvault
install -d -o shiftvault -g shiftvault -m 700 /var/lib/shiftvault-connector

echo "==> Downloading the connector"
TMP="$(mktemp)"
curl -fL --retry 3 -o "$TMP" "$URL"
install -m 755 "$TMP" /usr/local/bin/shiftvault-connector
rm -f "$TMP"
/usr/local/bin/shiftvault-connector --version

echo "==> Installing and starting the service"
cat > /etc/systemd/system/shiftvault-connector.service <<'UNIT'
[Unit]
Description=ShiftVault Connector (remote printer dashboard)
After=network-online.target
Wants=network-online.target

[Service]
User=shiftvault
Group=shiftvault
Environment=SV_DATA_DIR=/var/lib/shiftvault-connector
Environment=SV_PORT=8787
ExecStart=/usr/local/bin/shiftvault-connector
Restart=always
RestartSec=5
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/var/lib/shiftvault-connector

[Install]
WantedBy=multi-user.target
UNIT
systemctl daemon-reload
systemctl enable --now shiftvault-connector

HOST="$(hostname)"
IP="$(hostname -I | awk '{print $1}')"
echo
echo "Done. Open this on a phone or PC on your home network:"
echo "    http://${HOST}.local:8787     (or  http://${IP}:8787 )"
echo "and choose your username and password."
