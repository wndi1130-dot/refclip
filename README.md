<div align="center">

# RefClip

**Local-first, zero-cloud reference collector for X (Twitter) & Pinterest — powered by Chrome MV3, a 6-worker Rust Native Host, and a zero-dependency Rust Studio Gallery.**

Stop opening tabs, hunting for original image URLs, fighting HLS `.m3u8` streams, and manually sorting downloads. Select multiple images & videos directly on your feed with a **120fps GPU overlay picker**, archive full-resolution originals atomically to your local SSD, browse **5,000+ items** in a sleek offline Studio Gallery, and batch-classify unclassified items with **1-click AI agent prompts**.

[![CI](https://github.com/wndi1130-dot/refclip/actions/workflows/ci.yml/badge.svg)](https://github.com/wndi1130-dot/refclip/actions/workflows/ci.yml)
![Rust](https://img.shields.io/badge/Rust-Native%20Host%20%2B%20Zero--Dep%20Gallery-orange?logo=rust)
![Chrome MV3](https://img.shields.io/badge/Chrome%20%2F%20Edge-Manifest%20V3-4285F4?logo=googlechrome&logoColor=white)
![Tests](https://img.shields.io/badge/Tests-194%2F194%20Passing-4ade80)
![Local-First](https://img.shields.io/badge/Cloud%20%2F%20Telemetry-Zero-ffd45e)
![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)

[한국어 문서 (README.ko.md)](README.ko.md) · [Architecture](#architecture) · [Quick Start](#quick-start) · [AI Classification Loop](#1-click-ai-classification-workflow) · [Design Decisions](DECISIONS.md) · [Security](SECURITY.md)

</div>

---

## Visual Preview

### 1. Non-Blocking GPU Overlay Picker (X & Pinterest)
Click **`Alt+S`** (or the right-edge launcher) directly on your X or Pinterest feed. Pick multiple cards or hit **`바로 저장` (Instant Save)** — you can keep selecting and scrolling while large videos download in the background.

<p align="center">
  <img src="docs/demo-picker.png" alt="RefClip Non-Blocking GPU Overlay Picker" width="100%">
</p>

### 2. Zero-Dependency Studio Gallery (`00_모아보기.html`)
Generated locally by `refgallery.exe` (**414 KiB**, zero third-party Cargo crates) and served on `127.0.0.1:5191` by `refserve.exe` (**344 KiB**) with HTTP `206 Partial Content` Range streaming. Features a collapsible folder sidebar, instant `/` search, 4/5/6-column density, fullscreen Lightbox (`←`/`→`/`C`/`Space`), 1-click disk-path copy, and **real drag-and-drop folder moving with Undo**.

<p align="center">
  <img src="docs/demo-gallery.png" alt="RefClip Studio Gallery" width="100%">
</p>

### 3. Extension Popup & `✦ AI Classify` Bridge
<p align="center">
  <img src="docs/demo-popup.png" alt="RefClip Popup and AI Classification" width="560">
</p>

---

## Measured Engineering Highlights

| Component | Measured Size / Metric | Technical Details |
|---|---:|---|
| **Native Host (`refclip-host.exe`)** | **2.40 MiB** (`2,514,944 B`) | Rust (`ureq` + `rustls`, LTO, stripped), 6-worker concurrent stdio multiplexer |
| **Studio Gallery (`refgallery.exe`)** | **414 KiB** (`423,936 B`) | **0 external Cargo dependencies** (pure Rust `std`), PID-unique atomic HTML write |
| **Local Range Server (`refserve.exe`)** | **344 KiB** (`352,256 B`) | **0 external Cargo dependencies**, loopback-only `127.0.0.1:5191`, HTTP `206` Range video seek |
| **Automated Test Suite** | **194 / 194 passing** | `gallery` **116** (incl. 31-assertion live Chrome test) · `native` **68** (incl. 10-thread NTFS stress & `ffmpeg` HLS remux) · Extension JS **10** |
| **Multi-Process Safety** | **0 errors · 0 leftover `.tmp`** | `INDEX_RWLOCK` + `REBUILD_MUTEX` + Windows NTFS sharing-violation rename retry |
| **Production Scale Verified** | **5,446 items · 329 videos** | Single self-contained HTML gallery rebuilt atomically in < 0.4 s |
| **Cloud / Accounts / Telemetry** | **Zero** | 100% local SSD storage + strict HTTPS CDN host allowlist |

---

## Architecture

<p align="center">
  <img src="docs/architecture.svg" alt="RefClip System Architecture" width="100%">
</p>

### End-to-End Flow

1. **Original Quality Extraction**:
   - `page-hook.js` (`MAIN` world) intercepts X GraphQL/Relay responses (`media_entities2`, `extended_entities`, quote/article media) and Pinterest Pin JSON, with React Fiber inspection and `webRequest` stream sniffing as fallbacks.
   - Images are upgraded to `?name=orig` (X) and `/originals/` (Pinterest); CMAF init-only fragments (`/0/0/`, `.m4s`, `< 4 KiB`) are rejected automatically.
   - HLS `.m3u8` video streams are losslessly remuxed to fast-start `.mp4` via `ffmpeg`, and missing video posters are extracted automatically so every video pairs 1:1 with a thumbnail in the gallery.
2. **Dual Local SSD Storage + 3-Layer Deduplication**:
   - **Immutable Archive (`originals/refclip/<platform>/<YYYY-MM>/<key>/`)**: Preserves original media, `meta.json` (author, source URL, SHA-256, raw API metadata), `ids.tsv`, and `hashes.tsv`.
   - **Curated Collection (`collection/<section>/`)**: New saves land in `22_X(미분류)` or `23_핀터레스트(미분류)` using `create_new(true)` atomic copy (zero overwrites) and magic-byte extension verification.
   - **Live Deduplication**: Checks Source ID + filename scan + SHA-256 while verifying `Path::is_file()` on disk — deleted files never leave "ghost duplicates", and duplicate toasts offer a **`그래도 저장` (`force: true`)** override.
3. **Studio Gallery & Drag-and-Drop Organization**:
   - `refgallery` generates `00_모아보기.html` atomically; `background.js` coalesces rapid consecutive saves behind a 650ms debounce and flushes immediately if you click **Open Gallery**.
   - Dragging any card (or multi-selected batch) onto a sidebar folder sends `MOVE_ITEMS` over `gallery-bridge.js` → Native Messaging, moving both the video and its paired poster atomically, updating `ids.tsv`/`hashes.tsv`, and offering 1-click **Undo**.

---

## 1-Click AI Classification Workflow

Instead of sorting every clip while browsing, collect rapidly into `22_X(미분류)` and `23_핀터레스트(미분류)`. Whenever you're ready:

1. Click **`✦ 미분류 분류하기`** in the RefClip popup (or **`✦ AI 분류`** in the Studio Gallery top bar).
2. RefClip gathers your live unclassified file paths, video poster hints, metadata, and existing section taxonomy, and copies a ready-to-paste prompt to your clipboard.
3. Paste (`Ctrl+V`) into any vision-capable AI coding agent (Claude Code, Codex, Antigravity, Gemini CLI, etc.). The agent inspects each image/poster visually, moves files (with paired video posters) into matching folders while preserving dedup IDs, syncs `ids.tsv`/`hashes.tsv`, and rebuilds `00_모아보기.html`.

---

## Quick Start

### Prerequisites
- **Windows 10/11** with Chrome or Edge (Native Host & Gallery Rust code is standard Rust; `install.ps1` targets Windows Registry HKCU)
- **Rust toolchain** (`cargo` via [rustup.rs](https://rustup.rs))
- **`ffmpeg`** in `PATH` (or installed via `winget install Gyan.FFmpeg`) for HLS `.m3u8` video remuxing & automatic poster generation

### 1. Clone & Run the All-in-One Installer

```powershell
git clone https://github.com/wndi1130-dot/refclip.git
cd refclip

# Builds refgallery, refserve & refclip-host, initializes local refclip.config.json,
# registers Chrome/Edge Native Messaging (no admin required), and runs --check:
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

To point RefClip at a dedicated SSD drive:

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 `
  -CollectionRoot "D:\References\Collection" `
  -OriginalsRoot "D:\References\Originals"
```

### 2. Load the Extension in Chrome / Edge

1. Open `chrome://extensions` (or `edge://extensions`).
2. Enable **Developer mode** (top-right).
3. Click **Load unpacked** and select the `extension/` folder inside this repository.
4. Done! The fixed extension key (`daldnechcmdcfdblgjdifhpiiepofeaa`) connects automatically to `com.refclip.host`.

### 3. Configuration (`refclip.config.json` & Env Overrides)

`refclip-host` resolves paths in strict priority order:
1. Environment variables: `REFCLIP_COLLECTION_ROOT`, `REFCLIP_ORIGINALS_ROOT`, `REFCLIP_ARCHIVE_DIR`, `REFCLIP_REFGALLERY_BIN`, `REFCLIP_REFSERVE_BIN`, `REFCLIP_FFMPEG_BIN`, `REFCLIP_SERVE_PORT`
2. Local `bin/refclip.config.json` (gitignored; see [`refclip.config.example.json`](refclip.config.example.json))
3. Portable defaults: `~/RefClip/collection` and `~/RefClip/originals`

---

## Repository Structure

```text
refclip/
├── extension/                 # Chrome / Edge MV3 Extension (0 npm dependencies)
│   ├── manifest.json          # Fixed extension ID + webRequest + gallery-bridge
│   ├── src/
│   │   ├── page-hook.js       # MAIN-world GraphQL/Relay & React Fiber extractor
│   │   ├── content.js         # GPU 1:1 Overlay Picker v4.4 + modal occlusion guard
│   │   ├── content.css        # Isolated rc4-* UI stylesheet
│   │   ├── background.js      # Service Worker: Native Messaging, stream sniff, debounce
│   │   ├── gallery-bridge.js  # Loopback-only bridge for drag-drop folder moves & AI classify
│   │   ├── popup.html/js/css  # Status, unclassified counters, ✦ AI Classify prompt builder
│   │   └── shared.js          # URL parsers, original-resolution upgraders, GraphQL extractors
│   └── tests/parsers.test.mjs # Zero-dep Node ESM parser unit tests
├── native/                    # Rust Native Messaging Host (`refclip-host`)
│   ├── src/                   # 6-worker stdio, SSRF net, media sniff/ffmpeg, atomic store
│   └── tests/integration.rs   # E2E HTTP/HLS remux, SSRF/traversal, 10-thread NTFS stress
├── gallery/                   # Zero-dependency Rust Studio Gallery (`refgallery`, `refserve`)
│   ├── src/                   # Single-HTML Studio generator + HTTP 206 Range server
│   └── tests/                 # 116 tests incl. live headless Chrome `browser_behavior.rs`
├── docs/                      # Architecture SVG & sanitized demo screenshots
├── install.ps1 / uninstall.ps1
├── refclip.config.example.json
├── DECISIONS.md               # Engineering & Virtual State Machine design decisions
├── SECURITY.md                # Threat model, SSRF allowlist & sandbox boundaries
└── LICENSE                    # MIT
```

---

## Running Tests Locally

```powershell
# 1. Extension JS syntax & unit tests (10/10)
Get-ChildItem extension\src\*.js | ForEach-Object { node --check $_.FullName }
node extension\tests\parsers.test.mjs

# 2. Studio Gallery (116/116 — includes live headless Chrome test)
Push-Location gallery
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release --bin refgallery --bin refserve
Pop-Location

# 3. Native Host (68/68 — includes 10-thread concurrent NTFS stress & ffmpeg HLS remux)
Push-Location native
$env:REFCLIP_REFGALLERY_BIN = (Resolve-Path ..\gallery\target\release\refgallery.exe)
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test -j 1
Pop-Location
```

---

## License

Released under the [MIT License](LICENSE).
