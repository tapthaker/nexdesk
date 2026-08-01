#!/usr/bin/env bash
set -euo pipefail

IP_BIN=${NEXDESK_IP_BIN:-ip}
INTERFACE=${NEXDESK_LAN_INTERFACE:-eth0}
IPV4_LAN=${NEXDESK_IPV4_LAN:-192.168.86.0/24}
IPV4_GATEWAY=${NEXDESK_IPV4_GATEWAY:-192.168.86.1}
STATE_FILE=${NEXDESK_LAN_ONLY_STATE:-/run/nexdesk-hid/lan-only.enabled}

remove_rule() {
    "$IP_BIN" "$@" 2>/dev/null || true
}

remove_default_routes() {
    while "$IP_BIN" -4 route del default dev "$INTERFACE" 2>/dev/null; do :; done
    while "$IP_BIN" -6 route del default dev "$INTERFACE" 2>/dev/null; do :; done
}

apply_policy() {
    # The local table at priority 0 continues to route loopback and local or
    # broadcast addresses. Only the directly attached production LAN reaches
    # the main IPv4 table before the terminal prohibit rule.
    remove_rule -4 rule del priority 100 to "$IPV4_LAN" lookup main
    remove_rule -4 rule del priority 200 prohibit
    "$IP_BIN" -4 rule add priority 100 to "$IPV4_LAN" lookup main
    "$IP_BIN" -4 rule add priority 200 prohibit

    # IPv6 has no production default route. Keep link-local, ULA, multicast,
    # and local-table traffic usable while preventing a future WAN route from
    # silently bypassing the IPv4 policy.
    remove_rule -6 rule del priority 100 to fe80::/10 lookup main
    remove_rule -6 rule del priority 110 to fc00::/7 lookup main
    remove_rule -6 rule del priority 200 prohibit
    "$IP_BIN" -6 rule add priority 100 to fe80::/10 lookup main
    "$IP_BIN" -6 rule add priority 110 to fc00::/7 lookup main
    "$IP_BIN" -6 rule add priority 200 prohibit

    remove_default_routes
    install -d -m 0755 "$(dirname -- "$STATE_FILE")"
    : >"$STATE_FILE"
    printf 'nexdesk-lan-only state=applied interface=%s ipv4_lan=%s\n' \
        "$INTERFACE" "$IPV4_LAN"
}

remove_policy() {
    rm -f "$STATE_FILE"
    remove_rule -4 rule del priority 100 to "$IPV4_LAN" lookup main
    remove_rule -4 rule del priority 200 prohibit
    remove_rule -6 rule del priority 100 to fe80::/10 lookup main
    remove_rule -6 rule del priority 110 to fc00::/7 lookup main
    remove_rule -6 rule del priority 200 prohibit
    "$IP_BIN" -4 route replace default via "$IPV4_GATEWAY" dev "$INTERFACE" 2>/dev/null || true
    printf 'nexdesk-lan-only state=removed interface=%s gateway=%s\n' \
        "$INTERFACE" "$IPV4_GATEWAY"
}

show_status() {
    printf 'state_file=%s\n' "$STATE_FILE"
    if [[ -e $STATE_FILE ]]; then
        printf 'enabled=true\n'
    else
        printf 'enabled=false\n'
    fi
    printf '%s\n' '--- IPv4 rules ---'
    "$IP_BIN" -4 rule show
    printf '%s\n' '--- IPv6 rules ---'
    "$IP_BIN" -6 rule show
    printf '%s\n' '--- routes ---'
    "$IP_BIN" -4 route show
    "$IP_BIN" -6 route show
}

case ${1:-} in
    apply)
        apply_policy
        ;;
    refresh)
        [[ -e $STATE_FILE ]] || exit 0
        apply_policy
        ;;
    remove)
        remove_policy
        ;;
    status)
        show_status
        ;;
    *)
        echo "usage: $0 {apply|refresh|remove|status}" >&2
        exit 2
        ;;
esac
