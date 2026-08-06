# Magic Trackpad proxy architecture

The proxy is a Bluetooth endpoint, not a radio repeater. It terminates the encrypted Classic HID connection from the physical Magic Trackpad and independently terminates one HID connection for every destination host.

## Invariants

### Data plane

- Read decrypted HIDP interrupt payloads directly from the physical trackpad's L2CAP interrupt channel.
- Forward touch, pointer, click, scroll, and native multitouch reports only to the selected host.
- Keep every non-selected host's interrupt channel connected but idle.
- Send an empty native contact frame to the old and new hosts during every handoff.
- Send an empty native contact frame when the physical trackpad disconnects.
- Race physical inbound wake channels against outbound reconnect attempts and retry backoff, preferring a complete inbound pair and cancelling the stale wait immediately.

### Control plane

- Keep a control channel open for every bonded host, regardless of selection.
- Process control requests from selected and non-selected hosts concurrently.
- Serialize requests sent to the physical trackpad because its control channel is request/response ordered and has no transaction IDs.
- Return each physical response only to the host that issued the corresponding request.
- Handle host-local HID state, such as protocol and idle mode, independently when forwarding it would create cross-host state leakage.
- Do not route control traffic according to the active data-plane destination.
- Return an explicit HID `not ready` response rather than silently dropping a request while the physical control channel is unavailable.

## Current implementation

`trackpad_hid` uses three independent Classic Bluetooth HID sessions on the dedicated trackpad controller:

```text
Physical Magic Trackpad -> control broker -> Omarchy control channel
                                  `-------> macOS control channel
Physical Magic Trackpad -> selected-only data router -> active host
```

Host control handlers virtualize mutable Apple feature writes and known immutable capability reads. Selector state is kept per host, so macOS and Linux cannot overwrite the physical Trackpad's shared vendor state. Unknown read-only requests may use the serialized physical-control broker. Host-facing sessions are established without waiting for the physical source; recorded macOS and Omarchy initialization replays are fully virtualized, while source-dependent unknown requests receive HID `not ready`. Automated replays cover concurrent hosts, duplicate macOS initialization, source sleep/reconnect, and physical-control timeout. Each completed host connection is admitted only after the kernel reports the UB500 as its Central. A Peripheral host ACL is closed and disconnected on hci1 before an immediate outbound retry. The physical interrupt reader runs independently of control transactions, and reports are dispatched only to the destination named in `/run/nexdesk-hid/selected`. Source and host interrupt sockets force their Bluetooth links into the active power state to avoid HID traffic waiting for sniff intervals. Rate-limited forwarding telemetry reports queue, socket-send, and total userspace latency percentiles every 256 reports. A separate passive HCI monitor-channel reader correlates in-memory registrations of forwarded native `0x31` frames with byte-identical destination ACL packets and `Number Of Completed Packets` events. Registering only reports admitted to the host path keeps completion timing correct when congestion control discards superseded states. It accounts for unrelated ACL packets in completion order and records payload-free source-to-controller latency percentiles; report bytes used for live matching are never logged or persisted. At most five selected-host native reports are admitted without completion. Once that window is full, the router retains only the latest absolute Trackpad state, preserving a pending no-contact boundary ahead of any newer contact epoch, and admits retained state as completions free slots. Synthetic handoff and source-loss releases bypass the window. Healthy traffic remains byte-for-byte and at native rate; supersession occurs only while all five slots are occupied. The selected host is classified as backlogged after four consecutive 64-report windows reach `120 ms` total p95; startup grace, route and idle resets, and an incident cooldown reject stale or isolated samples. A confirmed incident produces checksum-verified evidence and queues recovery. Recovery cannot run while that host remains selected; after a handoff, it disconnects only the inactive host's keyboard and Trackpad ACLs and lets both existing managers reconnect fresh sessions. This avoids the visible input outage caused by immediate selected-host recovery and leaves both physical sources, the active host, controllers, and bonds untouched. The RTL8761BU's unsafe one-shot HCI Flush remains disabled.

Linux does not convert a failed BR/EDR Encryption Key Refresh Complete event into a normal disconnect. The raw HCI monitor therefore publishes nonzero key-refresh completions to the physical-source manager. A fault is accepted only when both its peer and connection handle match the active A1535 session. The manager then releases the selected host, drops the source channels, and uses BlueZ `Device1.Disconnect` to terminate only that ACL. It retries the source-only disconnect twice with bounded deadlines. Only if the failed handle remains does it power-cycle the dedicated Trackpad adapter and exit so systemd can rebuild both Trackpad host sessions; this fallback never powers down the separate keyboard adapter or edits any bond.

The keyboard uses a different Bluetooth controller and address. BlueZ's global SDP registry is enabled only during explicit, isolated pairing windows so the keyboard and trackpad descriptors cannot contaminate each other's host cache entries.

## Confirmed observations

- Direct L2CAP capture preserves native report `0x31`; observed frames were 14 to 23 bytes during touch activity.
- The proxy forwarded hundreds of native reports to the selected host without affecting keyboard routing.
- Host control transactions received matching physical responses, including report `0x90` and the macOS selector-based `FF`/`F0` and `FF`/`F1` exchanges. Those captured immutable responses now back local control-plane virtualization.
- Source-only and single-host tests sustain native `0x31` reports. Allowing both hosts to forward initialization writes to the physical Trackpad suppresses touch reports, confirming that shared vendor state must not be passed through directly.
- A post-reboot wake capture recorded an outbound PSM timeout followed 49 ms later by a physical inbound request. The control and interrupt channels completed 487 ms after the timeout; the router selected the inbound pair 42 µs after the second channel arrived, cancelled retry backoff, and restored native multitouch mode another 52 ms later.
- Userspace forwarding is measured in tens of microseconds. With the physical source and both host interrupt links force-active, a 2,548-report HCI capture with Pi Wi-Fi enabled measured source RX to destination-controller completion at 22.642 ms p50, 58.882 ms p95, 80.749 ms p99, and 113.917 ms maximum.
- Disabling the Pi's onboard 2.4 GHz Wi-Fi while retaining Ethernet reduced the same HCI metric over 2,617 reports to 18.871 ms p50, 42.983 ms p95, 63.005 ms p99, and 83.075 ms maximum. Host userspace remained negligible, so the approximately 27% p95 improvement came after HCI submission in controller/radio scheduling. Production therefore raises `eth0` at boot and applies Raspberry Pi's `dtoverlay=disable-wifi` overlay.
- The SliceMK BLE bond resides on the onboard keyboard controller, not the UB500. With all three UB500 Classic links in the local Central role, a 1,395-report capture measured 15.144 ms p50, 41.693 ms p95, and 53.257 ms p99 source RX to controller completion. The Trackpad service applies `CENTRAL,ACCEPT` and disables `RSWITCH` by permanent adapter address before every start so reboot or service recovery cannot silently restore the slower cross-piconet topology.
- A custom PnP SDP record does not override BlueZ's built-in Device ID record. Without an isolated Device ID override, Linux enumerates the proxy as `1D6B:0246`, binds `hid-generic`, and ignores native report `0x31` instead of binding `hid_magicmouse` as `004C:0265`.
- BlueZ's built-in Device ID is queried again on reconnect, not only pairing. Runtime therefore uses `DeviceID = false`; each identity advertises its own PnP metadata only in its isolated pairing window.

## Experimental questions

Before production use, capture and classify:

- macOS and Linux feature-report initialization sequences;
- repeated capability, battery, and keep-alive requests;
- requests received while each host is inactive;
- host-local protocol and idle-state transactions;
- behavior while the physical trackpad sleeps or reconnects;
- conflicting or repeated feature writes from both hosts;
- sustained native `0x31` report delivery and gesture recognition;
- radio stability with one physical-trackpad connection and two host connections on one controller.

Responses that represent immutable capabilities may need to be cached or emulated so sleeping hardware does not make an inactive host tear down its session. Configuration writes must be classified before deciding whether to forward, deduplicate, or virtualize them.

## Acceptance gates

The proxy is not considered complete until all of the following hold:

1. Both hosts remain bonded and both HID channel pairs remain connected.
2. Inactive-host control requests receive valid responses.
3. Movement, clicks, scrolling, and native gestures work on each host.
4. Switching routes no data-plane reports to the inactive host.
5. Repeated switching leaves no stuck keys or contacts.
6. Physical-trackpad sleep and reconnect do not require host re-pairing.
7. Keyboard operation and its Bluetooth identity remain unchanged.
