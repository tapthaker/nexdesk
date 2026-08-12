# Nexdesk HID Switch

`nexdesk-hid` is a local, low-latency HID input switch. It exclusively captures the SliceMK and any hot-plugged USB keyboards on the Raspberry Pi, then proxies their input to one of two connected computers through the existing `Nexdesk Keyboard` Bluetooth identity.

## Controls

- Command/Super+`[` selects the left computer (Omarchy).
- Command/Super+`]` selects the right computer (MacBook Air).

The shortcut may be entered on either the SliceMK or a captured USB keyboard.

The bracket press is consumed. Switching releases keyboard, Consumer Control, and mouse-button state on the old destination, clears held input state, and initializes all three reports on the new destination. Any key or button held during a switch must be released and pressed again.

The router reads the SliceMK's native reports from `hidraw` without translating Linux input codes. It mirrors the source descriptor: report 1 is the keyboard, report 2 carries media keys such as volume, and report 3 carries mouse movement, buttons, and scrolling. All evdev interfaces belonging to the source are grabbed only to prevent duplicate local input.

USB keyboards are read through Linux evdev and translated into those existing keyboard and Consumer Control reports. Per-device state is merged, so releasing or unplugging one keyboard cannot release a key that remains held on another. The SliceMK report remains byte-for-byte native while it is the only active source.

Both outbound HID connections stay open, so switching and USB hotplug do not wait for Bluetooth reconnection. Input reports never travel over the network. The service atomically publishes the current destination to `/run/nexdesk-hid/selected` so an isolated trackpad service can follow the same manual selection.

## Active hardware

- Router: Raspberry Pi 5 `nexdesk-pi`
- Keyboard identity: onboard Bluetooth `88:A2:9E:5E:6D:88`
- Reserved trackpad identity: TP-Link UB500 `6C:4C:BC:B5:44:FE`
- Primary input keyboard: SliceMK `CB:2C:0C:C4:DD:35` over BLE on the onboard controller
- Additional input: any supported USB keyboard connected locally to the Pi
- Left host: Omarchy `E8:BF:B8:59:59:06`
- Right host: MacBook Air `68:5E:DD:55:7F:56`

The keyboard and trackpad use separate permanent Bluetooth addresses so changes to the experimental trackpad HID descriptor cannot invalidate the hosts' keyboard descriptor caches.

## Deploy

Install native build dependencies once:

```bash
sudo apt-get install -y build-essential pkg-config rsync
```

Build on the router, install the checksum-verified binary, and install the service:

```bash
cd nexdesk-hid
NEXDESK_ROUTER_HOST=nexdesk-pi scripts/deploy-linux-ci.sh
NEXDESK_ROUTER_HOST=nexdesk-pi scripts/install-linux-ci-service.sh
```

The service starts with the left host selected:

```bash
ssh nexdesk-pi 'sudo systemctl status nexdesk-hid.service'
ssh -t nexdesk-pi 'sudo journalctl -fu nexdesk-hid.service'
```

The service selects the Bluetooth adapter by permanent address, because Linux may change its `hciN` name after reboot. After Bluetooth deployment and pairing are complete, `scripts/install-lan-only-routing.sh` can persistently restrict the appliance to its directly attached Ethernet LAN; it requires the explicit `NEXDESK_ENABLE_LAN_ONLY=1` opt-in. See the operations guide before applying it.

## USB keyboard proxy

Plug a USB keyboard, including a keyboard receiver dongle, into the running Pi. The router discovers forwardable USB evdev interfaces within one second, grabs them exclusively, and sends standard keyboard and common media, browser, and brightness keys through the already-open Bluetooth sessions. Composite keyboards may expose separate keyboard and Consumer Control interfaces; the router captures and merges both.

No new Bluetooth device is created and no host re-pairing is required: the host continues to see `Nexdesk Keyboard`. Input follows the same selected destination as the SliceMK. Unplugging a keyboard immediately removes only that source's held state; the SliceMK and other USB keyboards continue routing.

The host-facing descriptor is six-key rollover. More than six simultaneous non-modifier keys produce the standard HID rollover report until the held set returns to six. Host lock-LED output is not currently mirrored to USB keyboard LEDs. USB keyboard capture is enabled by default and can be disabled for a direct invocation with `route --no-usb-keyboards`.

Verify hotplug without recording key payloads:

```bash
sudo journalctl -fu nexdesk-hid.service -g 'keyboard-route input=usb'
```

See [`docs/operations.md`](docs/operations.md) for the Pi-side acceptance check.

## Pairing

The persistent service keeps discovery and new pairing disabled. Open a bounded three-minute pairing window only when adding a host:

```bash
scripts/open-hid-pairing.sh
```

Override the duration with `NEXDESK_HID_PAIRING_SECONDS`. The pairing server advertises `Nexdesk Keyboard` and remains active after discovery closes; the persistent switch resumes on reboot.

Hosts cache the HID descriptor when pairing. A host previously paired to the keyboard-only descriptor must remove and pair `Nexdesk Keyboard` once after the raw-proxy upgrade before media keys or mouse reports will work. This host-side refresh does not require changing or re-pairing the SliceMK-to-Pi bond.

BlueZ's Classic `input` plugin normally owns the HID control and interrupt PSMs. `systemd/bluetooth-nexdesk-hid.conf` disables only that plugin. BlueZ BLE HOG support remains enabled to receive the SliceMK.

BlueZ's SDP profile registry is shared by all controllers. HID and PnP service records are therefore registered only during explicit pairing windows. Normal routing keeps the adapter-specific L2CAP listeners active without advertising either identity's descriptor on the other controller.

## Isolated trackpad service

The UB500 runs a separate `Nexdesk Trackpad` identity with the original A1535 descriptor and Apple PnP identity. The trackpad service proxies native interrupt reports and host control/feature transactions to the physical trackpad. It follows `/run/nexdesk-hid/selected` and sends an empty contact frame to both sides of every handoff.

Install the unit without starting it:

```bash
NEXDESK_ROUTER_HOST=nexdesk-pi scripts/install-trackpad-service.sh
```

Pairing one identity temporarily powers off the other controller because BlueZ's SDP and built-in Device ID records are global. The isolated windows advertise `1D6B:0246:0552` for the keyboard or Apple's `004C:0265:0318` for the Trackpad. Normal routing sets `DeviceID = false`, suppressing BlueZ's global built-in record so reconnecting one identity cannot overwrite the other host-side HID identity:

```bash
NEXDESK_ROUTER_HOST=nexdesk-pi scripts/open-trackpad-pairing.sh
NEXDESK_ROUTER_HOST=nexdesk-pi scripts/resume-hid-routing.sh
```

The resume script restores keyboard-only routing by default. Starting the experimental Trackpad proxy requires an explicit safety opt-in:

```bash
NEXDESK_ROUTER_HOST=nexdesk-pi NEXDESK_ENABLE_TRACKPAD=1 \
  scripts/resume-hid-routing.sh
```

The persistent trackpad route uses the UB500 `6C:4C:BC:B5:44:FE`, physical A1535 `00:81:2A:90:96:9A`, and the same left/right host addresses as the keyboard. Before every service start, `nexdesk-trackpad-link-mode` resolves the UB500's current `hciN` name from its permanent address, applies the `CENTRAL,ACCEPT` Classic link mode, and removes `RSWITCH` from the default link policy. This keeps the physical Trackpad and both host links in one UB500-led piconet across reboot and service restart.

Before every service stop or orderly Pi reboot, systemd first terminates the Trackpad proxy so Linux closes its physical HID channels. The post-stop `nexdesk-trackpad-source-disconnect` helper then resolves that same permanent adapter address, asks BlueZ to close only any remaining physical A1535 ACL, and allows the Trackpad two seconds to settle. During system shutdown only, it also places the dedicated UB500 into `DOWN` before USB reset so the A1535 cannot reconnect to a disappearing radio. Normal service restarts leave the adapter powered, and the keyboard controller is never targeted.

The Trackpad unit wants and starts after the keyboard router, but does not require its continuous lifetime. Restarting the keyboard therefore cannot tear down healthy Trackpad source or host channels; the Trackpad temporarily retains its previous selection while the route-state file is republished. Host-facing channels connect without waiting for the physical Trackpad, using the virtualized control plane while the source sleeps. The router verifies every completed host ACL through the kernel and disconnects a local Peripheral role before retrying outbound, so only UB500-Central host sessions enter the data plane. Physical reconnects race incoming wake channels against both the Pi's outbound attempt and its retry backoff; a complete inbound control/interrupt pair wins immediately and cancels the stale wait instead of waiting for a PSM timeout or retry interval.

See [`docs/trackpad-proxy.md`](docs/trackpad-proxy.md) for the control-plane/data-plane invariants and acceptance gates. See [`docs/operations.md`](docs/operations.md) for the permanent split-radio topology, measured latency, safe single-profile SliceMK bond recovery, and reboot verification checklist.

## Stability diagnostics

Each routing process passively monitors its adapter's filtered raw HCI event stream. Connection establishment, authentication, encryption, role and power-mode changes, controller errors, and every HCI Disconnect Complete event are logged with the permanent peer address and exact Bluetooth status/reason code. Existing links are seeded from the kernel connection list when a service starts, so a later disconnect remains attributable even when the ACL predates the process.

Every HID control and interrupt session also emits one terminal lifecycle record. It identifies the session and channel, inbound/outbound direction, exact local cause (`peer-closed`, receive/send error, queue closure, pairing timeout, or paired-channel cancellation), duration, packet/byte totals, and any operating-system error. Paired host records identify which channel ended first. Fatal service exits and physical-control timeouts are persisted through the same sink.

A failed BR/EDR encryption-key refresh for the current physical Trackpad handle is treated as a fatal source-link fault. The router releases the selected host, closes only the physical source channels, and asks BlueZ to terminate that source ACL before reconnecting. If two bounded source-only disconnect attempts cannot remove the failed handle, the router power-cycles only the dedicated Trackpad adapter and exits for systemd to rebuild its Trackpad sessions; the keyboard controller and all bonds remain untouched.

The Trackpad process additionally correlates forwarded native reports with host ACL transmission and HCI completion events. It admits at most five selected-host native reports without completion; while that window is full, superseded absolute states are replaced in memory rather than appended to Linux's HCI queue, with a no-contact boundary preserved before a later contact epoch. Four consecutive elevated windows trigger a checksum-verified, payload-free incident bundle. The `120 ms` p95 threshold catches sustained user-visible degradation while rejecting isolated radio spikes. A verified incident queues recovery until the affected host is no longer selected, then disconnects that host's exact keyboard and Trackpad ACLs on the two Nexdesk adapters; their existing managers reconnect clean sessions while input remains on the other host. The physical sources, active host, controllers, and bonds are never reset. The RTL8761BU's unsafe one-shot HCI Flush remains disabled.

The Pi's journal lives in RAM, so lifecycle events are also flushed to bounded persistent files:

```text
/var/lib/nexdesk-hid/keyboard-events.log
/var/lib/nexdesk-hid/trackpad-events.log
/var/lib/nexdesk-hid/backlog-incidents/*.tar.gz{,.sha256}
```

A lifecycle file rotates at 8 MiB on process startup and retains three archives. Inspect disconnects and controller failures with:

```bash
sudo grep -hE 'state=(disconnected|connect-failed|hardware-error|data-buffer-overflow)' \
  /var/lib/nexdesk-hid/*-events.log*
sudo journalctl -u nexdesk-hid.service -u nexdesk-trackpad.service -g 'bluetooth-link|bluetooth-controller'
```

The persistent logs intentionally contain only lifecycle diagnostics, not native HID report payloads or keystrokes. After noticing a quirk, collect a checksum manifest, persistent events, current topology, service state, and current-boot Bluetooth journals without changing runtime state:

```bash
NEXDESK_ROUTER_HOST=nexdesk-pi scripts/collect-diagnostics.sh
```

## Commands

Run the switch directly:

```bash
sudo /usr/local/bin/nexdesk-hid route \
  --adapter 88:A2:9E:5E:6D:88 \
  --left-host E8:BF:B8:59:59:06 \
  --right-host 68:5E:DD:55:7F:56 \
  --selected left \
  --route-state /run/nexdesk-hid/selected
```

Monitor native SliceMK reports without grabbing it:

```bash
sudo /usr/local/bin/nexdesk-hid input-monitor --hid-reports
```

Raw HID device numbers are unstable across Bluetooth reconnections. The switch therefore discovers the exact HID name `SliceMK ErgoDox` unless `--device` is supplied explicitly, then grabs every associated evdev interface by the source's physical and unique identities. USB event numbers are also unstable; the hotplug monitor discovers eligible `BUS_USB` keyboard interfaces by capability rather than persisting `/dev/input/eventN` paths.
