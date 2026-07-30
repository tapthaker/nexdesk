# Nexdesk Pi

`nexdesk-pi` is the Raspberry Pi component of the attention-aware Nexdesk hardware prototype. It will capture a USB webcam, estimate which calibrated display the user is attending to, and emit focus-change events for the input router.

This is a standalone Rust crate so its OpenCV system dependency does not affect the existing Nexdesk desktop binary or CI jobs.

## Approach

The first version will use a pretrained face detector rather than train a new model:

1. Capture 640×480 frames from a UVC webcam.
2. Detect a face and five landmarks with the YuNet ONNX model through OpenCV DNN.
3. Derive normalized head-direction features from the eye, nose, and mouth landmarks.
4. Calibrate feature distributions while the user looks at each display.
5. Classify coarse attention zones and apply dwell, hysteresis, and cooldown rules.
6. Emit focus events without moving the pointer.

Exact gaze estimation is intentionally out of scope for the first prototype. If calibrated landmarks are insufficient, the next experiment will use a pretrained head-pose model such as 6DRepNet. Custom model training should only follow measured failures of those approaches.

## Build requirements

On DietPi/Debian:

```bash
apt-get update
apt-get install -y clang libclang-dev libopencv-dev pkg-config
```

Use Rust 1.88 or newer, then build:

```bash
cd nexdesk-pi
cargo build --release
```

## Camera probe

Connect a UVC webcam and run:

```bash
cargo run --release -- probe
```

The default request is device `0` at 640×480 and 30 FPS. Override it when needed:

```bash
cargo run --release -- probe \
  --device 1 \
  --width 1280 \
  --height 720 \
  --fps 30
```

A successful probe prints the resolution and frame rate negotiated by OpenCV. Camera controls and supported V4L2 formats can be inspected separately with `v4l2-ctl --list-formats-ext`.

## Planned commands

```text
nexdesk-pi probe
nexdesk-pi track
nexdesk-pi calibrate left
nexdesk-pi calibrate right
```

The detector model, calibration format, attention state machine, and Bluetooth output will be added as separate, tested changes.
