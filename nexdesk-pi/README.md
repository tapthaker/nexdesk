# Nexdesk Vision Router

`nexdesk-pi` is the standalone Rust vision and Bluetooth HID router for the attention-aware Nexdesk prototype. The active deployment target is the always-on `tapan-linux-ci` host: an Insta360 Link 2C supplies video, local inference estimates the attended display, and a TP-Link UB500 receives the SliceMK and presents the virtual keyboard to both computers.

The Raspberry Pi deployment remains available as a legacy fallback. Keeping this as a standalone crate isolates its OpenCV dependency from the existing Nexdesk desktop binary.

## Approach

The first version will use a pretrained face detector rather than train a new model:

1. Capture 1920×1080 frames from a UVC webcam.
2. Detect a face and five landmarks with the YuNet ONNX model through OpenCV DNN.
3. Refine eye and iris landmarks with the 478-point MediaPipe Face Landmarker.
4. Derive normalized head-direction and iris-position features from those landmarks.
5. Calibrate feature distributions while the user looks at each display.
6. Classify coarse attention zones and apply dwell, hysteresis, and cooldown rules.
7. Emit focus events without moving the pointer.

The iris signal remains a calibrated coarse attention feature rather than claiming absolute screen-space gaze. Custom model training should follow measured failures of the pretrained detector and face landmarker.

## Linux CI deployment

Install the native build dependencies once on `tapan-linux-ci`:

```bash
sudo apt-get install -y build-essential clang libclang-dev libopencv-dev pkg-config curl rsync
```

Deploy by synchronizing the crate, building natively on the CI machine, and installing the checksum-verified executable:

```bash
cd nexdesk-pi
scripts/install-onnxruntime-gpu.sh
scripts/install-gstreamer-nvcodec.sh
scripts/deploy-linux-ci.sh
scripts/install-linux-ci-service.sh
```

The service is installed but deliberately not started until the SliceMK and both output computers are paired and display calibration exists. The checksum-pinned ONNX Runtime 1.22 GPU package runs both YuNet face detection and the dense face landmarker through the GTX 1070 CUDA provider. A GStreamer 1.26 NVCodec plugin built from a pinned upstream commit captures the camera's H.264 stream, decodes through NVDEC, performs color conversion in CUDA memory, and downloads the final BGR frame for OpenCV geometry. Set `NEXDESK_CAMERA_BACKEND=v4l2`, `NEXDESK_DETECTOR_BACKEND=opencv`, or `NEXDESK_GAZE_BACKEND=opencv` for CPU-only diagnostics; the persistent service requires GPU backends without silent fallback.

## Legacy Raspberry Pi cross-build and deployment

The Pi is a deployment target, not a build host. Build an ARM64 glibc binary on the development machine and copy only that artifact to DietPi.

On an Arch Linux development machine, install the GNU ARM64 cross-linker once:

```bash
sudo pacman -S --needed \
  aarch64-linux-gnu-gcc \
  aarch64-linux-gnu-glibc
```

Download the checksum-pinned YuNet and face-landmarker models before building:

```bash
cd nexdesk-pi
scripts/download-models.sh
```

The cross-build script installs an isolated Rust toolchain under the user cache directory and synchronizes a minimal OpenCV sysroot from the Pi. This ensures the binary is linked against the exact OpenCV ABI available on DietPi. The first synchronization requires `libopencv-dev` headers on the Pi; subsequent builds reuse the cached headers after that development package is removed:

```bash
NEXDESK_PI_HOST=root@nexdesk-pi.lan scripts/cross-build.sh
```

Deploy the resulting self-contained binary:

```bash
NEXDESK_PI_HOST=root@nexdesk-pi.lan scripts/deploy.sh
```

The Pi needs OpenCV runtime libraries but does not need Cargo, Rust, Clang, source code, or development headers:

```bash
apt-get install -y \
  libopencv-core410 \
  libopencv-imgproc410 \
  libopencv-imgcodecs410 \
  libopencv-videoio410 \
  libopencv-dnn410 \
  libopencv-objdetect410
```

The build artifact is written to:

```text
target/aarch64-unknown-linux-gnu/release/nexdesk-pi
```

## Camera probe

Connect a UVC webcam and run the deployed binary:

```bash
ssh root@nexdesk-pi.lan /usr/local/bin/nexdesk-pi probe
```

The default request is device `0` at 640×480 and 30 FPS. Override it when needed:

```bash
ssh root@nexdesk-pi.lan /usr/local/bin/nexdesk-pi probe \
  --device 0 \
  --width 1280 \
  --height 720 \
  --fps 30
```

A successful probe prints the resolution and frame rate negotiated by OpenCV. Camera controls and supported V4L2 formats can be inspected separately with `v4l2-ctl --list-formats-ext`.

## Face detection

Run YuNet against 30 camera frames:

```bash
ssh root@nexdesk-pi.lan /usr/local/bin/nexdesk-pi detect \
  --width 1280 \
  --height 720 \
  --inference-width 640 \
  --frames 30
```

Camera frames are downscaled to a maximum width of 640 for inference while preserving their aspect ratio. Detection coordinates are mapped back into the original camera frame. Use `--inference-width 1280` when maximum landmark resolution matters more than throughput.

Each output line reports the number of faces, confidence, bounding box, five facial landmarks, and roll-corrected head features normalized by inter-eye distance. Face position and width are also normalized by frame dimensions. The largest face is treated as the primary user. The final line reports detection coverage and measured processing throughput.

## Display calibration

Calibrate three personalized gaze regions per display from the normal seated position. Begin at the named display's left edge. After the three-second settling period, sweep steadily to the right edge in three seconds, reverse at each edge, and complete five edge-to-edge swipes:

```bash
ssh -t root@nexdesk-pi.lan /usr/local/bin/nexdesk-pi calibrate-sweep left \
  --width 1920 --height 1080 --swipes 5
ssh -t root@nexdesk-pi.lan /usr/local/bin/nexdesk-pi calibrate-sweep right \
  --width 1920 --height 1080 --swipes 5
```

Each command sorts the valid samples by normalized horizontal iris position and stores three prototypes—left edge, center, and right edge—for that destination in `/var/lib/nexdesk/calibration.json`. Classification selects the nearest prototype for each destination before comparing destinations, so prototypes from the same display never compete in the ambiguity margin. The command rejects sweeps without enough iris movement. Labels may be any stable display names up to 64 bytes, and the file is installed atomically. Use the same capture resolution for calibration and routing. The older `calibrate` command remains available when a single center prototype is desired.

## Keyboard input diagnostics

The SliceMK must be paired, connected, and exposed by BlueZ through the `uhid` kernel module. Monitor its keyboard events without taking exclusive control of the device:

```bash
ssh -t root@nexdesk-pi.lan /usr/local/bin/nexdesk-pi input-monitor
```

The command discovers the exact input name `SliceMK ErgoDox Keyboard`, prints key press, release, and repeat events, and deliberately does not grab the device. Use `--hid-reports` to also inspect each encoded Bluetooth HID packet, `--events N` for a bounded diagnostic, or `--device /dev/input/eventN` to select a path explicitly. Event numbers are not stable across connections, so automatic name discovery is preferred.

## Bluetooth HID output

Present the Pi as a Bluetooth Classic keyboard using BlueZ and the controller's HID control and interrupt channels. Install the service after deploying the binary:

```bash
NEXDESK_PI_HOST=root@nexdesk-pi.lan scripts/install-hid-service.sh
```

BlueZ's Classic `input` plugin normally owns the standard HID PSMs. The installer disables only that plugin; the separate BLE HOG profile remains enabled to receive the SliceMK. The split-radio layout uses the built-in controller at `88:A2:9E:5E:6D:88` for virtual HID output and the TP-Link UB500 at `6C:4C:BC:B5:44:FE` for SliceMK input, avoiding onboard Wi-Fi/Bluetooth coexistence failures. Linux may swap their `hci0`/`hci1` names after a reboot, so the persistent service selects the output controller by its permanent address and resolves the current `hciN` name at startup.

The persistent service starts with discovery and new pairing disabled. Open an explicit three-minute pairing window when adding a computer:

```bash
NEXDESK_PI_HOST=root@nexdesk-pi.lan scripts/open-hid-pairing.sh
```

Nearby computers can then discover `Nexdesk Keyboard`. Override the window with `NEXDESK_HID_PAIRING_SECONDS`. The server registers a standard keyboard SDP record and keeps each host's L2CAP channels separate so routing can target one computer without broadcasting to the other. It remains active after discovery closes.

The server automatically configures Bluetooth device class `0x002540` and therefore runs as root. Its built-in `NoInputNoOutput` BlueZ agent accepts local Just Works pairing requests only while BlueZ considers the adapter pairable.

Verify exclusive keyboard forwarding to one selected host before enabling attention routing:

```bash
/usr/local/bin/nexdesk-pi route-keyboard \
  --left-host E8:BF:B8:59:59:06 \
  --right-host 68:5E:DD:55:7F:56 \
  --selected left
```

`route-keyboard` grabs the SliceMK keyboard event device so no other local process can consume those events. It keeps each host connection separate and sends reports only to the selected address. A destination handoff releases all keys on the previous host, clears internal held-key state, and initializes the new host with an all-keys-released report. Any key held during a handoff must be released and pressed again, preventing stuck modifiers or accidental input on the new host.

## Attention tracking

Run calibrated classification continuously:

```bash
ssh -t root@nexdesk-pi.lan /usr/local/bin/nexdesk-pi track \
  --width 1920 --height 1080
```

The tracker emits a `focus` line after attention remains on a display for 300 ms and enforces a 500 ms cooldown between changes. Distant poses and classifications without a clear advantage over the next-nearest display are treated as unknown and reset the pending dwell period. Use `--verbose` to inspect every classification, normalized distance, and margin; use `--frames N` for bounded diagnostics.

Run the complete attention-directed keyboard router with both paired host addresses:

```bash
/usr/local/bin/nexdesk-pi route \
  --width 1920 --height 1080 \
  --inference-width 640 \
  --sample-interval-ms 150 \
  --dwell-ms 100 --fast-dwell-ms 0 --cooldown-ms 0 \
  --left-host E8:BF:B8:59:59:06 \
  --right-host 68:5E:DD:55:7F:56
```

The router starts with no selected host and suppresses keyboard output until the first stabilized attention label. Both hosts remain connected. Each later focus change applies the safe release/clear/initialize handoff described above without restarting the Bluetooth transport. Press Command/Super+`[` to force `left` or Command/Super+`]` to force `right`; the bracket event is consumed and automatic changes are ignored for two seconds. These events are also correction markers for future labeled gaze capture.

The persistent Linux CI service captures and hardware-decodes H.264 at 1920×1080 for usable iris detail, uses 640-pixel face detection, and targets the camera's full 30 Hz cadence with CUDA inference for both neural networks. Close classifications (distance at most 2.0 and the normal accepted margin of at least 0.5) switch on their first accepted sample. More distant classifications require continuous confirmation for at least 100 ms. The service applies no additional cooldown; confidence gating and ambiguity rejection remain active. Matching calibration and routing resolution preserves landmark accuracy while moving the dominant inference work off the CPU.

After ten continuous seconds without a detected face, routing enters low-power presence mode. The camera stream remains open to avoid multi-second H.264/NVDEC startup latency, but YuNet runs on only one current frame every five seconds and the face landmarker remains idle. Detecting a face resumes full-rate recognition immediately on that probe. The keyboard remains routed to its last destination, and force-switch shortcuts continue to work while vision is idle.

## Persistent event log

Follow routing, transport, vision, and service-lifecycle events independently of the systemd journal:

```bash
ssh -t root@nexdesk-pi.lan 'tail -F /var/log/nexdesk-events.log'
```

The concise log contains only `focus: left`, `focus: right`, `service: started`, and `service: stopped (<result>)` lines. Detailed keyboard routing, Bluetooth, camera, and vision diagnostics remain in `journalctl -u nexdesk-hid.service`. The service rotates the file at 10 MiB and retains the previous file as `/var/log/nexdesk-events.log.1`.
