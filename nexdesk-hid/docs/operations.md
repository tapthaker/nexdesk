# Production topology and recovery

## Permanent radio topology

Nexdesk selects controllers by permanent Bluetooth address rather than the unstable Linux `hciN` index.

| Identity | Permanent address | Production traffic |
| --- | --- | --- |
| `Nexdesk Keyboard` | `88:A2:9E:5E:6D:88` | SliceMK BLE source, merged local USB keyboard input, and both keyboard host sessions |
| `Nexdesk Trackpad` | `6C:4C:BC:B5:44:FE` | Physical A1535 source and both Trackpad host sessions |

The expected connected topology is:

```text
Onboard controller (normally hci0)
  SliceMK CB:2C:0C:C4:DD:35       local CENTRAL, LE, AUTH ENCRYPT
  Omarchy E8:BF:B8:59:59:06       local PERIPHERAL, ACL, AUTH ENCRYPT
  Mac 68:5E:DD:55:7F:56           local PERIPHERAL, ACL, AUTH ENCRYPT

UB500 (normally hci1)
  A1535 00:81:2A:90:96:9A         local CENTRAL, ACL, AUTH ENCRYPT
  Omarchy E8:BF:B8:59:59:06       local CENTRAL, ACL, AUTH ENCRYPT
  Mac 68:5E:DD:55:7F:56           local CENTRAL, ACL, AUTH ENCRYPT
```

The physical Trackpad may be absent while it sleeps. Both host Trackpad ACLs and their virtualized control sessions remain independent of source availability.

A USB keyboard is a local Pi input and does not add an ACL to this topology. Its reports use the existing `Nexdesk Keyboard` host sessions.

Before every Trackpad service start, `nexdesk-trackpad-link-mode` resolves the UB500 by `6C:4C:BC:B5:44:FE` and enforces:

```text
Link mode:   ACCEPT CENTRAL
Link policy: HOLD SNIFF PARK
```

`RSWITCH` remains disabled. The runtime also checks every completed host ACL through the kernel. A host session is admitted only in the local Central role; a Peripheral ACL is disconnected only on the UB500 and retried outbound.

Ethernet at `192.168.86.104` is the maintenance path. The Raspberry Pi `dtoverlay=disable-wifi` overlay keeps `wlan0` and `brcmfmac` absent without disabling onboard Bluetooth.

## USB keyboard acceptance

The keyboard router polls for Linux `BUS_USB` event interfaces with supported keyboard or Consumer Control keys. It grabs each matching interface exclusively, translates evdev transitions into the existing Bluetooth report IDs, and merges state with the native SliceMK reports. Discovery is capability-based because `/dev/input/eventN` paths may change on every reconnect.

No Bluetooth pairing or controller change is needed. With the service already running, follow only USB source lifecycle records and then connect the keyboard to the Pi:

```bash
sudo journalctl -fu nexdesk-hid.service -g 'keyboard-route input=usb'
```

Acceptance requires a `state=connected` record within one second, normal typing and supported media keys on the currently selected host, and no duplicate local Pi input. Test Command/Super+`[` and Command/Super+`]` from the USB keyboard. After unplugging it while a key is held, the selected host must receive that source's release while SliceMK input continues normally. A key held simultaneously on the SliceMK must remain held until the SliceMK releases it.

A composite keyboard can produce multiple connected records because its keyboard and media controls use separate evdev interfaces. This is expected. Lifecycle diagnostics include only the event path, device name, and error; they never include key codes, reports, or keystrokes.

USB keyboard capture is on by default. Use `route --no-usb-keyboards` only when a connected USB keyboard must remain local to the Pi. The current proxy does not mirror host Caps Lock, Num Lock, or Scroll Lock output to physical USB LEDs, and the host-facing keyboard report remains six-key rollover.

## LAN-only routing

`nexdesk-lan-only.service` applies policy-routing rules before normal network setup. IPv4 may use only the directly attached `192.168.86.0/24`; IPv6 may use link-local or unique-local destinations. Terminal `prohibit` rules reject every other destination, and the service removes default routes from `eth0`. A DHCP exit hook reapplies the policy after every lease bind or renewal, so a renewed router option cannot silently restore WAN access.

Install only from an existing client on the production LAN and retain a timed rollback while testing:

```bash
ssh root@192.168.86.104 \
  'systemd-run --unit=nexdesk-lan-only-rollback --on-active=2m \
   /usr/local/libexec/nexdesk-lan-only remove' || true
NEXDESK_ROUTER_HOST=root@192.168.86.104 NEXDESK_ENABLE_LAN_ONLY=1 \
  scripts/install-lan-only-routing.sh
```

Verify a new LAN SSH connection before cancelling the rollback timer:

```bash
ssh root@192.168.86.104 'bash -s' <<'REMOTE'
set -e
ping -c 1 -W 2 192.168.86.1
! ip -4 route get 1.1.1.1
! ping -c 1 -W 2 1.1.1.1
/usr/local/libexec/nexdesk-lan-only status
REMOTE
ssh root@192.168.86.104 \
  'systemctl stop nexdesk-lan-only-rollback.timer; systemctl reset-failed nexdesk-lan-only-rollback.service 2>/dev/null || true'
```

To restore WAN routing deliberately, disable and stop the unit. Its `ExecStop` removes only the Nexdesk policy rules and restores the production gateway `192.168.86.1`:

```bash
ssh root@192.168.86.104 \
  'systemctl disable --now nexdesk-lan-only.service'
```

LAN DNS through the gateway and LAN SSH remain routable; direct Internet destinations, including public DNS and NTP servers, are not.

## Verified forwarding latency

Userspace source receive to host socket submission is negligible: approximately `0.034 ms` p50, `0.046 ms` p95, and `0.052 ms` p99. Controller and radio scheduling dominate the remaining delay.

For identical source-RX to UB500 completion measurements:

| Configuration | p50 | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: |
| Wi-Fi on, interrupt links force-active | `22.642 ms` | `58.882 ms` | `80.749 ms` | `113.917 ms` |
| Wi-Fi off | `18.871 ms` | `42.983 ms` | `63.005 ms` | `83.075 ms` |
| Wi-Fi off, SliceMK on hci0, all UB500 links Central | `15.144 ms` | `41.693 ms` | `53.257 ms` | `91.457 ms` |

Keep the physical source and both host interrupt sockets force-active. Do not restore the rejected guaranteed-QoS, automatic-flush, host-sniff, or fixed-rate 60 Hz coalescing experiments.

The Trackpad process also measures the controller path through Linux's passive HCI monitor channel. It registers only forwarded physical `0x31` reports in memory, then correlates their destination ACL submission and controller completion. Records beginning with `bluetooth-acl` omit report payloads. `source_to_tx` identifies kernel/L2CAP queuing; `tx_to_completion` identifies controller/radio delay; `total` covers both.

Native data admission uses those completion events as a software credit window. At most five selected-host `0x31` reports may be submitted without completion, so the native stream alone cannot claim all six of the UB500's ACL credits and leaves headroom for control or another link. When all five slots are occupied, the router does not append more frames to Linux's unbounded HCI queue: it retains only the newest absolute Trackpad state. A no-contact frame is retained ahead of a later contact frame so congestion cannot merge two contact epochs. Each controller completion frees one slot and immediately admits the retained state. Handoffs and physical disconnect releases bypass the window. This is congestion-only supersession, not fixed-rate coalescing; healthy delivery remains at the Trackpad's native report rate.

`trackpad-flow` records contain only counts and state flags. `state=congested` reports deferred and superseded frames, while `state=drained` confirms that no retained frame remains. Completion notifications use an in-process lossless channel. If the passive monitor itself restarts, the router cannot safely reconstruct outstanding credits, so it logs `state=disabled` and falls back to native passthrough for the rest of that process rather than freezing input or guessing credits. The mechanism sends no HCI commands, changes no socket, ACL, role, bond, or service state, and never invents a completion credit.

Backlog detection evaluates only the selected host and resets partial evidence across route changes or a two-second report gap. It requires four consecutive 64-report windows with total p95 of at least `120 ms`; an elevated window is logged as `trackpad-backlog state=suspected`, and a following healthy window clears the suspicion. A 30-second process-start grace period avoids stale completion correlation, and a ten-minute incident cooldown prevents recovery loops. The sustained threshold sits well above the healthy production p95 of approximately `42 ms`, catches the observed user-visible `90-180 ms` Mac degradation, and still detects stale Mac ACL windows that reached `395-1051 ms` p95.

A detected incident first runs `/usr/local/libexec/nexdesk-capture-backlog-evidence`. The helper writes a payload-free bundle under `/var/lib/nexdesk-hid/backlog-incidents`, verifies its internal checksums, writes a bundle SHA-256 sidecar, and retains the newest six bundles. Failed evidence verification suppresses recovery. A verified incident remains pending while the affected host is selected because production testing showed that an immediate targeted reconnect creates a visible outage.

Once routing moves to the other host, `/usr/local/libexec/nexdesk-recover-inactive-host` disconnects only the inactive peer's `Device1` objects on adapters whose aliases are `Nexdesk Keyboard` or `Nexdesk Trackpad`. The existing keyboard and Trackpad connection managers then establish fresh encrypted sessions. This coordinated refresh addresses degradation seen in both input paths without interrupting the active host, disconnecting either physical source, restarting a service, resetting a controller, or editing a bond. The ten-minute detector cooldown bounds repeated incidents. If the route never leaves the degraded host, completion-gated Trackpad admission remains active and recovery stays pending rather than dropping live keyboard and Trackpad input.

## Physical source-link recovery

On an orderly service stop or Pi reboot, systemd terminates the Trackpad process first so Linux closes both physical HID L2CAP channels. Its post-stop `nexdesk-trackpad-source-disconnect` cleanup then resolves the UB500 by permanent address, asks BlueZ to disconnect only any remaining physical A1535 ACL, waits for that device object to report disconnected, and holds the unit for a two-second Trackpad settle interval. If systemd reports that the machine is stopping, the helper first places only that dedicated adapter into `DOWN`, preventing the A1535 from reconnecting while the UB500 disappears during USB reset. A normal service restart leaves the UB500 powered. The helper treats an absent adapter or already-disconnected source as a successful no-op, is bounded by the unit's eight-second stop timeout, and never targets the keyboard controller.

After an unclean power loss, first preserve diagnostics if all ACLs look connected but native `0x31` reports do not resume. Recover only the physical source without restarting either router:

```bash
sudo /usr/local/libexec/nexdesk-trackpad-source-disconnect \
  6C:4C:BC:B5:44:FE 00:81:2A:90:96:9A
```

The running Trackpad process reconnects the source automatically. If the A1535 still emits only its `0x90` status report after a new encrypted session, power-cycle the physical Trackpad once; do not remove bonds or restart the keyboard service.

A failed BR/EDR encryption-key refresh is different from host backlog. Linux logs the nonzero Encryption Key Refresh Complete event but does not turn it into a normal BR/EDR disconnect, so the A1535 can stop producing reports while its ACL and both L2CAP sockets remain falsely connected. The router accepts this fault only when its peer and handle match the active physical-source session.

Recovery first sends a no-contact release to the selected host and closes only the physical source channels. It then calls BlueZ `Device1.Disconnect`, which is defined to terminate the low-level ACL even when profiles do not disconnect cleanly, and waits for the exact failed handle to disappear. The source-only operation is attempted twice with bounded deadlines; healthy Omarchy and Mac host ACLs remain connected.

If the same failed handle survives both attempts, the router power-cycles only the dedicated Trackpad adapter and exits with failure so systemd rebuilds the Trackpad sessions. This fallback temporarily reconnects the two Trackpad host links, but it never powers down the onboard keyboard controller, edits a bond, opens pairing, or restarts BlueZ. Inspect an automatic recovery with:

```bash
sudo journalctl -u nexdesk-trackpad.service \
  -g 'hci-link-fault|recovery-(started|complete|failed)|adapter-recovery'
```

Do not issue one-shot `HCI_Flush` on the UB500. A no-load command completed normally, but a captured command with one pending Mac report emitted `Flush Occurred`, returned the packet credit, and then omitted the mandatory command-complete event. Linux reported `command tx timeout` and USB-reset the RTL8761BU about three seconds later, dropping every UB500 ACL. This is distinct from the already rejected automatic-flush timeout and demonstrates that the advertised command is unsafe in this firmware under load.

## Safe SliceMK bond recovery

Do not re-pair a healthy SliceMK. First collect evidence if it stops reconnecting:

```bash
NEXDESK_ROUTER_HOST=root@192.168.86.104 \
  scripts/collect-diagnostics.sh
```

An invalid stored LTK is indicated by HCI errors such as `PIN or Key Missing (0x06)`, `MIC Failure (0x3d)`, or repeated encrypted GATT failures. If that evidence is present, recover only the SliceMK bond:

1. Back up its exact onboard-controller bond directory.

   ```bash
   timestamp=$(date -u +%Y%m%dT%H%M%SZ)
   ssh root@192.168.86.104 \
     "tar -C /var/lib/bluetooth/88:A2:9E:5E:6D:88 -cf \
      /root/nexdesk-slicemk-bond-$timestamp.tar CB:2C:0C:C4:DD:35"
   ```

2. Stop only `nexdesk-hid.service`. The decoupled Trackpad service and all Trackpad pairings must remain untouched.
3. On the SliceMK, select the intended ZMK Bluetooth profile and clear **only that profile**. Never use `BT_CLR_ALL`.
4. In one interactive `bluetoothctl` session on the Pi, select the onboard controller explicitly, remove only the SliceMK device, and pair it again:

   ```text
   select 88:A2:9E:5E:6D:88
   agent KeyboardDisplay
   default-agent
   pairable on
   scan le
   remove CB:2C:0C:C4:DD:35
   pair CB:2C:0C:C4:DD:35
   trust CB:2C:0C:C4:DD:35
   scan off
   pairable off
   quit
   ```

   If a passkey is shown, type it on the SliceMK and press Enter. Keep the pairing attempt bounded; do not leave scanning enabled.

5. Confirm the bond exists only under the onboard controller, restart the keyboard router, and verify the exact input device name:

   ```bash
   ssh root@192.168.86.104 'bash -s' <<'REMOTE'
   test -d /var/lib/bluetooth/88:A2:9E:5E:6D:88/CB:2C:0C:C4:DD:35
   systemctl restart nexdesk-hid.service
   hcitool -i hci0 con
   for event in /sys/class/input/event*; do
       cat "$event/device/name"
   done
   REMOTE
   ```

   The expected captured input is `SliceMK ErgoDox Keyboard`; event numbers may change after every reconnect.

6. Explicitly close discovery and pairing on both adapters in `bluetoothctl`:

   ```text
   select 88:A2:9E:5E:6D:88
   scan off
   pairable off
   select 6C:4C:BC:B5:44:FE
   scan off
   pairable off
   quit
   ```

   Verify both adapters through `org.bluez.Adapter1`:

   ```bash
   for adapter in hci0 hci1; do
       busctl get-property org.bluez /org/bluez/$adapter org.bluez.Adapter1 Pairable
       busctl get-property org.bluez /org/bluez/$adapter org.bluez.Adapter1 Discovering
   done
   ```

   All four values must be `b false`.

Do not delete the UB500 directory, either host bond, the physical Trackpad bond, or the keyboard identity's host bonds. If stale `bluetoothd` userspace state must be cleared, collect diagnostics first and preserve the bond store; restarting BlueZ is not a substitute for selectively repairing the invalid SliceMK profile.

## Reboot acceptance checks

After a deployment or Bluetooth configuration change, reboot once and verify:

```bash
ssh root@192.168.86.104 'bash -s' <<'REMOTE'
set -e
cat /proc/sys/kernel/random/boot_id
systemctl is-active bluetooth nexdesk-hid nexdesk-trackpad nexdesk-lan-only
ip -br address show eth0
ip -4 rule show
test ! -e /sys/class/net/wlan0
test ! -d /sys/module/brcmfmac
hciconfig -a
hcitool -i hci0 con
hcitool -i hci1 con
hciconfig hci1 lm
hciconfig hci1 lp
cat /run/nexdesk-hid/selected
REMOTE
```

Acceptance requires:

- Ethernet returns at `192.168.86.104`; Wi-Fi remains absent.
- `nexdesk-lan-only.service` is active, no default route exists, the LAN gateway is reachable, and a public route lookup is prohibited.
- Controller names and permanent addresses remain correct.
- SliceMK is encrypted on the onboard controller and appears as `SliceMK ErgoDox Keyboard`.
- Any connected USB keyboard produces `keyboard-route input=usb ... state=connected` and does not add a Bluetooth ACL.
- Both services are active and enabled.
- Both UB500 host links are `CENTRAL AUTH ENCRYPT`; the physical source is either asleep or also `CENTRAL AUTH ENCRYPT`.
- Trackpad host role verification and channel establishment do not wait for physical-source native mode.
- Pairing and discovery are closed on both adapters.
- `DeviceID = false` and `bluetoothd --noplugin=input` remain in effect during routing.
- No service is in a persistent restart, role-repair, or connection retry loop.

An initial service attempt may precede adapter enumeration and recover through the bounded systemd restart policy. Confirm the later attempt applied the permanent-address-scoped policy successfully.

Before restarting anything after a user-visible quirk, preserve the current state with `scripts/collect-diagnostics.sh`.
