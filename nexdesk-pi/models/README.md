# Vision models

Model binaries are downloaded during setup rather than committed to Git.

The initial detector uses `face_detection_yunet_2023mar.onnx` from OpenCV Zoo. The download is pinned to OpenCV Zoo commit `47534e27c9851bb1128ccc0102f1145e27f23f98`, and `SHA256SUMS` pins the model content independently. OpenCV Zoo distributes the model under the Apache License 2.0.

Download or verify the model with:

```bash
scripts/download-models.sh
```

The script performs a TLS download into a temporary file, verifies its SHA-256 checksum, and then atomically moves it into this directory. `scripts/deploy.sh` repeats checksum verification before installing the model at `/usr/local/share/nexdesk/models/` on the Pi.
