<p align="center">
  <img src="docs/assets/logo.png" width="160" alt="SnapRecall Logo" />
</p>

<h1 align="center">SnapRecall</h1>

<p align="center"><em>Instant, 100% offline screenshot search for Windows.</em></p>

<p align="center"><em>A local hybrid OCR + CLIP visual screenshot search engine with a native dark-mode Spotlight desktop UI and live file watcher, built in pure Rust.</em></p>

<p align="center">
  <a href="https://jojin1709.github.io/searchy-img/"><img src="https://img.shields.io/badge/Website-jojin1709.github.io%2Fsearchy--img-007AFF?style=flat-square" alt="Website"></a>
  <a href="https://github.com/jojin1709/searchy-img/releases/latest"><img src="https://img.shields.io/github/v/release/jojin1709/searchy-img?style=flat-square&color=0A84FF" alt="Latest Release"></a>
  <a href="https://github.com/jojin1709/searchy-img/actions/workflows/release.yml"><img src="https://img.shields.io/github/actions/workflow/status/jojin1709/searchy-img/release.yml?style=flat-square&label=build" alt="Build"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-Source--Available-30363d?style=flat-square" alt="License"></a>
  <a href="https://www.rust-lang.org"><img src="https://img.shields.io/badge/Built%20with-Rust-000000?style=flat-square&logo=rust" alt="Built with Rust"></a>
  <a href="https://www.sqlite.org"><img src="https://img.shields.io/badge/Storage-SQLite%20FTS5%20%2B%20vec-003B57?style=flat-square&logo=sqlite" alt="SQLite"></a>
  <br>
  <a href="https://github.com/jojin1709/searchy-img"><img src="https://img.shields.io/github/stars/jojin1709/searchy-img?style=social" alt="GitHub stars"></a>
  <a href="https://github.com/sponsors/jojin1709"><img src="https://img.shields.io/github/sponsors/jojin1709?style=social&label=Sponsor" alt="GitHub Sponsors"></a>
</p>

<p align="center">Pure Rust · 100% Offline · OCR (ocrs) + CLIP ViT-B/32 · SQLite FTS5 + sqlite-vec RRF · Native Windows Desktop App (tao + wry)</p>

<p align="center">
  <a href="https://jojin1709.github.io/searchy-img/">Website</a> ·
  <a href="#why-snaprecall">Features</a> ·
  <a href="#architecture">Architecture</a> ·
  <a href="#quick-start">Quick Start</a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="#building-from-source">Build</a> ·
  <a href="https://github.com/jojin1709/searchy-img/issues">Issues</a>
</p>

<p align="center">Made in India 🇮🇳 by <a href="https://github.com/jojin1709">JOJIN JOHN</a> · <a href="https://github.com/sponsors/jojin1709">❤️ Sponsor me</a> · <a href="https://www.linkedin.com/in/jojin-john/">LinkedIn</a></p>

---

## Why SnapRecall

- **100% Local & Private** — Runs completely offline on your machine. No cloud APIs, no telemetry, no Electron bloat.
- **Native Windows App Experience** — Double-clicking `snaprecall.exe` opens a native desktop window (`tao` + `wry` WebView2) with no console window and no browser tabs, exits cleanly with zero background RAM usage when closed, and includes a Light mode (default) + true AMOLED Black dark mode.
- **Hybrid OCR + Visual Search (RRF)** — Combines exact prefix text matching (`ocrs` + SQLite FTS5) with semantic CLIP visual similarity (`Qdrant/clip-ViT-B-32` + `sqlite-vec`) via Reciprocal Rank Fusion.
- **Incremental `blake3` Diffing** — Skips unchanged screenshots by `size + mtime`, reuses OCR + embeddings on rename/move, and prunes deleted files automatically.
- **Live File Watcher & Folder Picker** — Choose watched folders in **Settings** using the native Windows folder picker (`rfd`), with live indexing progress (`%` + `img/s`) and 1.5s-debounced auto-indexing (`notify`).
- **In-App Updater & Spotlight UI** — Zero-dependency embedded UI with recent screenshots, 150ms search-as-you-type, `Hybrid` / `Visual` / `OCR Text` mode pills, keyboard-navigable lightbox (`Reveal in Explorer`, `Copy Path`), and one-click updates from GitHub Releases.

---

## Architecture

```mermaid
flowchart LR
    CRAWL["Crawler (ignore + blake3 diff)"] --> OCR["OCR Pool (ocrs + rten)"]
    CRAWL --> CLIP["CLIP Vision (fastembed ViT-B/32)"]
    OCR --> FTS["SQLite FTS5 (images_fts)"]
    CLIP --> VEC["sqlite-vec (images_vec · float[512])"]
    WATCH["Live Watcher (notify · 1.5s debounce)"] --> CRAWL
    FTS --> RRF["Hybrid RRF Search"]
    VEC --> RRF
    RRF --> UI["Native Desktop App (tao + wry · WebView2)"]
```

---

## Quick Start

Download the latest Windows installer (`SnapRecall-Setup.exe`) from [Releases](https://github.com/jojin1709/searchy-img/releases/latest), or run via CLI:

```powershell
# Launch native SnapRecall desktop app (no args: indexes Screenshots & opens native window)
snaprecall

# Index a specific folder (incremental OCR + CLIP)
snaprecall index "C:\Users\YOU\Pictures\Screenshots"

# CLI search (hybrid by default, or --mode visual | text)
snaprecall search "dark terminal code" --mode visual
snaprecall search "settings" --mode text
snaprecall search "settings window"

# Optional: run headless HTTP server + open in browser
snaprecall serve "C:\Users\YOU\Pictures\Screenshots" --port 7878
```

---

## Benchmarks

Measured on 296 Windows screenshots (1080p–4K PNGs):

| Operation | Result |
| :--- | :--- |
| **CLIP Visual Indexing** | `~14.1 img/s` (21.0s for 296 screenshots, batch size 16) |
| **Incremental No-Op Re-Index** | `~12–15 ms` |
| **In-Memory Hybrid RRF Search (`serve`)** | `~21 ms` per query |

---

## Building from Source

> **System Requirements:** Windows 10/11 (x64), Rust (`stable-x86_64-pc-windows-gnu` pinned in `rust-toolchain.toml`), and MinGW-w64 `gcc`.

1. Place `onnxruntime.dll` (v1.24.4, `win-x64`) in `target/release/` alongside `snaprecall.exe`.
2. Download the OCR models into `models/`:
   ```powershell
   curl.exe -L --create-dirs -o "models\text-detection.rten" "https://huggingface.co/robertknight/ocrs/resolve/main/text-detection-ssfbcj81.rten"
   curl.exe -L --create-dirs -o "models\text-recognition.rten" "https://huggingface.co/robertknight/ocrs/resolve/main/text-rec-checkpoint-s52qdbqt.rten"
   ```
3. Build release binary:
   ```powershell
   cargo build --release
   ```

---

## Sponsors

<p align="center">
  <strong>SnapRecall</strong> is free and open for personal use. If it saved you time or you appreciate the engineering, consider sponsoring development!
</p>

<p align="center">
  <a href="https://github.com/sponsors/jojin1709"><img src="https://img.shields.io/badge/Sponsor_on_GitHub-%E2%9D%A4-db61a2?style=for-the-badge&logo=githubsponsors&logoColor=white" alt="Sponsor on GitHub"></a>
  <a href="https://buymeacoffee.com/jojin1709"><img src="https://img.shields.io/badge/Buy_me_a_coffee-%E2%98%95-FFDD00?style=for-the-badge&logo=buymeacoffee&logoColor=black" alt="Buy me a coffee"></a>
</p>

---

## License & Copyright

SnapRecall is **proprietary and source-available** under the **[SnapRecall Proprietary Source-Available License](LICENSE)** (*You may download and run the compiled `.exe` for personal use only. You may NOT copy, fork for reuse, modify, or redistribute this code.*).  
Unauthorized copying, plagiarism, or redistribution will result in **DMCA takedown notices, GitHub ban, and legal action**.

<p align="center">
  <sub>Developed by <strong>JOJIN JOHN</strong> · <a href="https://github.com/jojin1709">GitHub</a> · <a href="https://www.linkedin.com/in/jojin-john/">LinkedIn</a> · <a href="mailto:jojinn1709@gmail.com">jojinn1709@gmail.com</a> · <a href="LICENSE">LICENSE</a> · <a href="PRIVACY.md">PRIVACY.md</a> · <a href="SECURITY.md">SECURITY.md</a></sub>
</p>
