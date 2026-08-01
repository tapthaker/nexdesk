#!/usr/bin/env bash
set -euo pipefail

HOST=${NEXDESK_ROUTER_HOST:-${NEXDESK_LINUX_HOST:-nexdesk-pi}}
TIMESTAMP=$(date -u +%Y%m%dT%H%M%SZ)
OUTPUT=${1:-nexdesk-hid-diagnostics-$TIMESTAMP.tar.gz}
SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CRATE_DIR=$(cd -- "$SCRIPT_DIR/.." && pwd)
TMP_DIR=$(mktemp -d)
trap 'rm -rf "$TMP_DIR"' EXIT
mkdir -p "$TMP_DIR/persistent-events"

ssh "$HOST" 'bash -s' >"$TMP_DIR/router-state.txt" <<'REMOTE'
set -u
section() {
    printf '\n===== %s =====\n' "$1"
}

section identity
date --iso-8601=ns
printf 'boot_id='; cat /proc/sys/kernel/random/boot_id
uptime
uname -a
printf 'bluez='; bluetoothd --version 2>/dev/null || true
printf 'binary_sha256='; sha256sum /usr/local/bin/nexdesk-hid 2>/dev/null | awk '{print $1}'

section services
systemctl status nexdesk-hid.service nexdesk-trackpad.service \
    nexdesk-lan-only.service bluetooth.service --no-pager -l 2>&1 || true
systemctl show nexdesk-hid.service nexdesk-trackpad.service nexdesk-lan-only.service \
    -p Id -p ActiveState -p SubState -p NRestarts -p ExecMainStartTimestamp \
    -p ExecMainStatus -p Result 2>&1 || true

section route
printf 'selected='; cat /run/nexdesk-hid/selected 2>/dev/null || printf 'unavailable\n'

section controllers
hciconfig -a 2>&1 || true

section hci0-connections
hcitool -i hci0 con 2>&1 || true

section hci1-connections
hcitool -i hci1 con 2>&1 || true

section adapter-properties
for adapter in hci0 hci1; do
    printf '%s pairable=' "$adapter"
    busctl get-property org.bluez "/org/bluez/$adapter" org.bluez.Adapter1 Pairable 2>&1 || true
    printf '%s discoverable=' "$adapter"
    busctl get-property org.bluez "/org/bluez/$adapter" org.bluez.Adapter1 Discoverable 2>&1 || true
    printf '%s discovering=' "$adapter"
    busctl get-property org.bluez "/org/bluez/$adapter" org.bluez.Adapter1 Discovering 2>&1 || true
done

section input-devices
for name in /sys/class/input/event*/device/name; do
    [ -r "$name" ] || continue
    printf '%s: ' "${name%/device/name}"
    cat "$name"
done

section usb
lsusb 2>&1 || true
lsusb -t 2>&1 || true

section network
ip -br address 2>&1 || true
printf '%s\n' '--- IPv4 policy rules ---'
ip -4 rule show 2>&1 || true
printf '%s\n' '--- IPv6 policy rules ---'
ip -6 rule show 2>&1 || true
printf '%s\n' '--- IPv4 routes ---'
ip -4 route show 2>&1 || true
printf '%s\n' '--- IPv6 routes ---'
ip -6 route show 2>&1 || true
printf 'lan_only_marker='; if [ -e /run/nexdesk-lan-only.enabled ]; then printf 'present\n'; else printf 'absent\n'; fi
rfkill list 2>&1 || true

section storage
findmnt / /var/log 2>&1 || true
df -h / /var/log /var/lib/nexdesk-hid 2>&1 || true
journalctl --disk-usage 2>&1 || true
REMOTE

ssh "$HOST" \
    'sudo journalctl -b -u nexdesk-hid.service -u nexdesk-trackpad.service -u nexdesk-lan-only.service -u bluetooth.service --no-pager --output=short-iso-precise' \
    >"$TMP_DIR/services-current-boot.log" 2>&1 || true
ssh "$HOST" \
    'sudo journalctl -b -k --no-pager --output=short-iso-precise | grep -Ei "Bluetooth|hci[0-9]|btusb|hci_uart"' \
    >"$TMP_DIR/kernel-bluetooth-current-boot.log" 2>&1 || true
ssh "$HOST" \
    'cd /var/lib/nexdesk-hid && tar -czf - -- *-events.log*' \
    >"$TMP_DIR/persistent-events.tar.gz"
tar -xzf "$TMP_DIR/persistent-events.tar.gz" -C "$TMP_DIR/persistent-events"
rm "$TMP_DIR/persistent-events.tar.gz"

{
    printf 'collected_utc=%s\n' "$TIMESTAMP"
    printf 'router_host=%s\n' "$HOST"
    printf 'repository_commit=%s\n' "$(git -C "$CRATE_DIR" rev-parse HEAD 2>/dev/null || true)"
    printf 'repository_status=%s\n' "$(git -C "$CRATE_DIR" status --short 2>/dev/null | tr '\n' ';')"
} >"$TMP_DIR/manifest.txt"
(
    cd "$TMP_DIR"
    sha256sum manifest.txt router-state.txt services-current-boot.log \
        kernel-bluetooth-current-boot.log persistent-events/* \
        >SHA256SUMS
)

tar -C "$TMP_DIR" -czf "$OUTPUT" .
printf 'Collected Nexdesk diagnostics from %s in %s\n' "$HOST" "$OUTPUT"
