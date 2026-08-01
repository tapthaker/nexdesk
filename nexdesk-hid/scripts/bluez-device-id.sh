#!/usr/bin/env bash
set -euo pipefail

MODE=${1:-}
CONFIG=${NEXDESK_BLUEZ_CONFIG:-/etc/bluetooth/main.conf}
STATE_DIR=${NEXDESK_STATE_DIR:-/var/lib/nexdesk-hid}
BACKUP=$STATE_DIR/bluez-main.conf.keyboard
TRACKPAD_DEVICE_ID=${NEXDESK_TRACKPAD_DEVICE_ID:-bluetooth:004c:0265:0318}

case "$MODE" in
    trackpad)
        install -d -m 0755 "$STATE_DIR"
        if [[ ! -e $BACKUP ]]; then
            cp --preserve=mode,ownership,timestamps "$CONFIG" "$BACKUP"
        fi
        python3 - "$CONFIG" "$TRACKPAD_DEVICE_ID" <<'PY'
import re
import sys
from pathlib import Path

path = Path(sys.argv[1])
device_id = sys.argv[2]
lines = path.read_text().splitlines()
lines = [line for line in lines if not re.match(r"^\s*DeviceID\s*=", line)]
try:
    general = next(index for index, line in enumerate(lines) if line.strip() == "[General]")
except StopIteration as error:
    raise SystemExit("BlueZ config has no [General] section") from error
lines.insert(general + 1, f"DeviceID = {device_id}")
path.write_text("\n".join(lines) + "\n")
PY
        ;;
    restore)
        if [[ -e $BACKUP ]]; then
            mv -f "$BACKUP" "$CONFIG"
        fi
        ;;
    *)
        echo "usage: $0 trackpad|restore" >&2
        exit 2
        ;;
esac
