# Production topology and recovery

## Permanent radio topology

Nexdesk selects controllers by permanent Bluetooth address rather than the unstable Linux `hciN` index.

| Identity | Permanent address | Production traffic |
| --- | --- | --- |
| `Nexdesk Keyboard` | `88:A2:9E:5E:6D:88` | SliceMK BLE source and both keyboard host sessions |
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

Before every Trackpad service start, `nexdesk-trackpad-link-mode` resolves the UB500 by `6C:4C:BC:B5:44:FE` and enforces:

```text
Link mode:   ACCEPT CENTRAL
Link policy: HOLD SNIFF PARK
```

`RSWITCH` remains disabled. The runtime also checks every completed host ACL through the kernel. A host session is admitted only in the local Central role; a Peripheral ACL is disconnected only on the UB500 and retried outbound.

Ethernet at `192.168.86.104` is the maintenance path. The Raspberry Pi `dtoverlay=disable-wifi` overlay keeps `wlan0` and `brcmfmac` absent without disabling onboard Bluetooth.

## Verified forwarding latency

Userspace source receive to host socket submission is negligible: approximately `0.034 ms` p50, `0.046 ms` p95, and `0.052 ms` p99. Controller and radio scheduling dominate the remaining delay.

For identical source-RX to UB500 completion measurements:

| Configuration | p50 | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: |
| Wi-Fi on, interrupt links force-active | `22.642 ms` | `58.882 ms` | `80.749 ms` | `113.917 ms` |
| Wi-Fi off | `18.871 ms` | `42.983 ms` | `63.005 ms` | `83.075 ms` |
| Wi-Fi off, SliceMK on hci0, all UB500 links Central | `15.144 ms` | `41.693 ms` | `53.257 ms` | `91.457 ms` |

Keep the physical source and both host interrupt sockets force-active. Do not restore the rejected guaranteed-QoS, automatic-flush, host-sniff, or report-coalescing experiments.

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
systemctl is-active bluetooth nexdesk-hid nexdesk-trackpad
ip -br address show eth0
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
- Controller names and permanent addresses remain correct.
- SliceMK is encrypted on the onboard controller and appears as `SliceMK ErgoDox Keyboard`.
- Both services are active and enabled.
- Both UB500 host links are `CENTRAL AUTH ENCRYPT`; the physical source is either asleep or also `CENTRAL AUTH ENCRYPT`.
- Trackpad host role verification and channel establishment do not wait for physical-source native mode.
- Pairing and discovery are closed on both adapters.
- `DeviceID = false` and `bluetoothd --noplugin=input` remain in effect during routing.
- No service is in a persistent restart, role-repair, or connection retry loop.

An initial service attempt may precede adapter enumeration and recover through the bounded systemd restart policy. Confirm the later attempt applied the permanent-address-scoped policy successfully.

Before restarting anything after a user-visible quirk, preserve the current state with `scripts/collect-diagnostics.sh`.
