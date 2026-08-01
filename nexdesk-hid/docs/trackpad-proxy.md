# Magic Trackpad proxy architecture

The proxy is a Bluetooth endpoint, not a radio repeater. It terminates the encrypted Classic HID connection from the physical Magic Trackpad and independently terminates one HID connection for every destination host.

## Invariants

### Data plane

- Read decrypted HIDP interrupt payloads directly from the physical trackpad's L2CAP interrupt channel.
- Forward touch, pointer, click, scroll, and native multitouch reports only to the selected host.
- Preserve click, contact-count, contact-ID, contact-state, and release transitions immediately; only stale intermediate coordinate snapshots may be coalesced when the source report rate exceeds destination airtime.
- Keep every non-selected host's interrupt channel connected but idle.
- Send an empty native contact frame to the old and new hosts during every handoff.
- Send an empty native contact frame when the physical trackpad disconnects.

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

Host control handlers virtualize mutable Apple feature writes and known immutable capability reads. Selector state is kept per host, so macOS and Linux cannot overwrite the physical Trackpad's shared vendor state. Unknown read-only requests may use the serialized physical-control broker. The physical interrupt reader runs independently of control transactions, and reports are dispatched only to the destination named in `/run/nexdesk-hid/selected`. Source and host interrupt sockets force their Bluetooth links into the active power state to avoid HID traffic waiting for sniff intervals. Stable native coordinate snapshots are reduced to the latest frame on a 60 Hz cadence while state transitions bypass the cadence. Rate-limited forwarding telemetry reports coalescing counts and queue, socket-send, and total userspace latency percentiles.

The keyboard uses a different Bluetooth controller and address. BlueZ's global SDP registry is enabled only during explicit, isolated pairing windows so the keyboard and trackpad descriptors cannot contaminate each other's host cache entries.

## Confirmed observations

- Direct L2CAP capture preserves native report `0x31`; observed frames were 14 to 23 bytes during touch activity.
- The proxy forwarded hundreds of native reports to the selected host without affecting keyboard routing.
- Host control transactions received matching physical responses, including report `0x90` and the macOS selector-based `FF`/`F0` and `FF`/`F1` exchanges. Those captured immutable responses now back local control-plane virtualization.
- Source-only and single-host tests sustain native `0x31` reports. Allowing both hosts to forward initialization writes to the physical Trackpad suppresses touch reports, confirming that shared vendor state must not be passed through directly.
- Userspace forwarding is measured in tens of microseconds, but an HCI capture under motion showed controller queuing with roughly 12 ms median and 191 ms p95 source-to-destination delay. Keeping interrupt links force-active reduced total source-receive-to-radio-completion latency to about 23 ms median and 59 ms p95. Allowing an inactive piconet to enter sniff mode or requesting guaranteed controller QoS both made latency substantially worse.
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
