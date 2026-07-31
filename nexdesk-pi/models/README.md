# Vision models

Model binaries are downloaded during setup rather than committed to Git.

Face detection uses `face_detection_yunet_2023mar.onnx` from OpenCV Zoo. The download is pinned to OpenCV Zoo commit `47534e27c9851bb1128ccc0102f1145e27f23f98`. Refined eye and iris landmarks use the 478-point MediaPipe Face Landmarker port from `yakhyo/mediapipe-face-mesh-onnx`. Its standard ONNX graph avoids the custom operators in the older attention-mesh model. Both upstream model lineages use the Apache License 2.0, and `SHA256SUMS` independently pins both artifacts.

Download or verify the model with:

```bash
scripts/download-models.sh
```

The script performs TLS downloads into a temporary directory, verifies SHA-256 checksums, and then atomically moves the models into this directory. `scripts/cross-build.sh` verifies both files before compiling them into the Rust binary with `include_bytes!`. `scripts/deploy.sh` therefore deploys only the self-contained executable; the Pi does not retain separate model files.
