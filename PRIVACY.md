# Privacy Policy

**SnapRecall** is designed from the ground up to be **100% local and offline**.

## Data Collection
- **Zero Telemetry:** SnapRecall does not collect, log, or transmit analytics, crash reports, usage metrics, or personal data.
- **Zero Cloud Processing:** All OCR (`ocrs`), visual embeddings (`CLIP ViT-B/32`), and full-text/vector indexing (`SQLite FTS5` + `sqlite-vec`) run locally on your CPU. Your screenshots never leave your machine.

## Local Storage
- Indexed metadata, OCR text, and 512-dimensional visual embeddings are stored locally in `snaprecall.db` (under `%LOCALAPPDATA%\SnapRecall\` when installed, or in your working directory).
- Deleting `snaprecall.db` removes all indexed data immediately.

## Network Activity
- During normal indexing and searching, SnapRecall makes **no outbound network requests**.
- If CLIP ONNX models are not yet cached locally, `fastembed` downloads them once from Hugging Face into `%LOCALAPPDATA%\SnapRecall\fastembed_cache\`.
- The Spotlight Web UI binds exclusively to loopback (`127.0.0.1:7878`) and is not exposed to your local network or the internet.
