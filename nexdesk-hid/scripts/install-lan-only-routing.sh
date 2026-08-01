#!/usr/bin/env bash
set -euo pipefail

if [[ ${NEXDESK_ENABLE_LAN_ONLY:-0} != 1 ]]; then
    echo 'Refusing to change routing without NEXDESK_ENABLE_LAN_ONLY=1.' >&2
    exit 1
fi

HOST=${NEXDESK_ROUTER_HOST:-${NEXDESK_LINUX_HOST:-nexdesk-pi}}
SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CRATE_DIR=$(cd -- "$SCRIPT_DIR/.." && pwd)

scp "$CRATE_DIR/systemd/nexdesk-lan-only.service" \
    "$HOST:/tmp/nexdesk-lan-only.service"
scp "$CRATE_DIR/scripts/lan-only-routing.sh" \
    "$HOST:/tmp/nexdesk-lan-only"
scp "$CRATE_DIR/scripts/nexdesk-lan-only-dhclient-hook" \
    "$HOST:/tmp/nexdesk-lan-only-dhclient-hook"

ssh "$HOST" 'set -e
    sudo install -d -m 0755 /usr/local/libexec /etc/dhcp/dhclient-exit-hooks.d
    sudo install -m 0755 /tmp/nexdesk-lan-only /usr/local/libexec/nexdesk-lan-only
    sudo install -m 0755 /tmp/nexdesk-lan-only-dhclient-hook \
        /etc/dhcp/dhclient-exit-hooks.d/nexdesk-lan-only
    sudo install -m 0644 /tmp/nexdesk-lan-only.service \
        /etc/systemd/system/nexdesk-lan-only.service
    rm -f /tmp/nexdesk-lan-only /tmp/nexdesk-lan-only-dhclient-hook \
        /tmp/nexdesk-lan-only.service
    sudo systemctl daemon-reload
    sudo systemctl enable --now nexdesk-lan-only.service'

printf 'Installed and enabled LAN-only routing on %s.\n' "$HOST"
