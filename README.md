# searchy-img

A fast, 100% local and offline hybrid screenshot search engine for Windows, written in Rust. Combines **OCR full-text search** with **CLIP visual similarity** using Reciprocal Rank Fusion (RRF), backed by SQLite FTS5 + `sqlite-vec` and a Spotlight-style Web UI with a live file watcher.

## Architecture

```text
Folder Crawl (ignore + blake3 incremental diff)
  ├── OCR Pipeline (ocrs + rten, rayon worker pool) ──► SQLite FTS5 (images_fts)
  └── CLIP Vision (fastembed ViT-B/32, batched)      ──► sqlite-vec (images_vec, float[512])
                                                              │
Live Watcher (notify, 1.5s debounce) ─────────────────────────┤
                                                              ▼
Spotlight Web UI (axum + embedded SPA) ◄── Hybrid RRF Search (FTS5 + KNN)
```

- **Incremental Crawl & Diff**: Parallel directory walk (`ignore`), skips unchanged files by `size + mtime`, hashes modified/new files with `blake3`, reuses OCR + CLIP vectors on rename/move, and prunes deleted files.
- **OCR**: `ocrs` + `rten` with per-worker `OcrEngine` (`thread_local! OnceCell`), downscaling images > 2400px.
- **Visual Embeddings**: `fastembed` (`Qdrant/clip-ViT-B-32-vision` + `Qdrant/clip-ViT-B-32-text`) via ONNX Runtime (`ort-load-dynamic`).
- **Hybrid Search**: Reciprocal Rank Fusion (`1 / (60 + fts_rank) + 1 / (60 + vec_rank)`) across Top-30 FTS5 prefix matches and Top-30 `sqlite-vec` KNN matches.

## Quick Start

```powershell
# Index a folder (incremental OCR + CLIP)
searchy-img index "C:\Users\YOU\Pictures\Screenshots"

# CLI search (hybrid by default, or --mode visual | text)
searchy-img search "dark terminal code" --mode visual
searchy-img search "settings" --mode text
searchy-img search "settings window"

# Start live watcher + Spotlight Web UI at http://localhost:7878
searchy-img serve "C:\Users\YOU\Pictures\Screenshots" --port 7878
```

## Benchmarks

Measured on 296 Windows screenshots (1080p–4K PNGs):
- **CLIP indexing**: `~14.1 img/s` (21.0s for 296 screenshots, batch size 16)
- **Incremental no-op re-index**: `~12–15 ms`
- **In-memory hybrid RRF search (`serve`)**: `~21 ms` per query

## Building from Source (Windows GNU)

Requires Rust `stable-x86_64-pc-windows-gnu` (configured in `rust-toolchain.toml`) and MinGW-w64 `gcc`:

1. Place `onnxruntime.dll` (v1.24.4, `win-x64`) in `target/release/` alongside `searchy-img.exe`.
2. Download OCR models into `models/`:
   ```powershell
   curl.exe -L --create-dirs -o "models\text-detection.rten" "https://huggingface.co/robertknight/ocrs/resolve/main/text-detection-ssfbcj81.rten"
   curl.exe -L --create-dirs -o "models\text-recognition.rten" "https://huggingface.co/robertknight/ocrs/resolve/main/text-rec-checkpoint-s52qdbqt.rten"
   ```
3. Build:
   ```powershell
   cargo build --release
   ```
