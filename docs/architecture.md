# Architecture

This page keeps the design notes and measurements that used to sit in the main README, in their original wording. The binary sizes and the production-scale figures come from the author's own runs. CI does not check them.

<p align="center">
  <img src="architecture.svg" alt="RefClip System Architecture" width="100%">
</p>

## End-to-end flow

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

The Korean README described two more points under the same heading:

- Rust `refclip-host` downloads in parallel on 6 worker threads, and removes races between concurrent saves and rebuilds with `INDEX_RWLOCK`, `REBUILD_MUTEX`, PID-unique `.tmp` files and Windows NTFS rename retries.
- Leftover `.staging/*` files from a crash are cleaned up at startup.

More on these choices is in [DECISIONS.md](../DECISIONS.md).

## Studio Gallery features

Generated locally by `refgallery.exe` (**414 KiB**, zero third-party Cargo crates) and served on `127.0.0.1:5191` by `refserve.exe` (**344 KiB**) with HTTP `206 Partial Content` Range streaming. Features a collapsible folder sidebar, instant `/` search, 4/5/6-column density, fullscreen Lightbox (`←`/`→`/`C`/`Space`), 1-click disk-path copy, and **real drag-and-drop folder moving with Undo**.

## 1-Click AI classification workflow

<p align="center">
  <img src="demo-popup.png" alt="RefClip Popup and AI Classification" width="560">
</p>

Instead of sorting every clip while browsing, collect rapidly into `22_X(미분류)` and `23_핀터레스트(미분류)`. Whenever you're ready:

1. Click **`✦ 미분류 분류하기`** in the RefClip popup (or **`✦ AI 분류`** in the Studio Gallery top bar).
2. RefClip gathers your live unclassified file paths, video poster hints, metadata, and existing section taxonomy, and copies a ready-to-paste prompt to your clipboard.
3. Paste (`Ctrl+V`) into any vision-capable AI coding agent (Claude Code, Codex, Antigravity, Gemini CLI, etc.). The agent inspects each image/poster visually, moves files (with paired video posters) into matching folders while preserving dedup IDs, syncs `ids.tsv`/`hashes.tsv`, and rebuilds `00_모아보기.html`.

## Measured engineering highlights

| Component | Measured Size / Metric | Technical Details |
|---|---:|---|
| **Native Host (`refclip-host.exe`)** | **2.40 MiB** (`2,514,944 B`) | Rust (`ureq` + `rustls`, LTO, stripped), 6-worker concurrent stdio multiplexer |
| **Studio Gallery (`refgallery.exe`)** | **414 KiB** (`423,936 B`) | **0 external Cargo dependencies** (pure Rust `std`), PID-unique atomic HTML write |
| **Local Range Server (`refserve.exe`)** | **344 KiB** (`352,256 B`) | **0 external Cargo dependencies**, loopback-only `127.0.0.1:5191`, HTTP `206` Range video seek |
| **Automated Test Suite** | **194 / 194 passing** | `gallery` **116** (incl. 31-assertion live Chrome test) · `native` **68** (incl. 10-thread NTFS stress & `ffmpeg` HLS remux) · Extension JS **10** |
| **Multi-Process Safety** | **0 errors · 0 leftover `.tmp`** | `INDEX_RWLOCK` + `REBUILD_MUTEX` + Windows NTFS sharing-violation rename retry |
| **Production Scale Verified** | **5,446 items · 329 videos** | Single self-contained HTML gallery rebuilt atomically in < 0.4 s |
| **Cloud / Accounts / Telemetry** | **Zero** | 100% local SSD storage + strict HTTPS CDN host allowlist |

The test counts match the CI run for commit `00340de` on 2026-12-24 (gallery 116, native 68, extension JS 10).

## Repository structure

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
