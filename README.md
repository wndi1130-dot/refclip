<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/brand/hero-dark.svg">
  <img src=".github/brand/hero-light.svg" alt="RefClip. Clip X and Pinterest originals to your disk. A feed of tiles with uneven heights, where picked tiles leave the feed and line up in one even row." width="100%">
</picture>

# RefClip

[![CI](https://github.com/wndi1130-dot/refclip/actions/workflows/ci.yml/badge.svg)](https://github.com/wndi1130-dot/refclip/actions/workflows/ci.yml)

Saving references from X (Twitter) and Pinterest meant opening each post, hunting for the full-size image URL, and wrestling with video streams. I got tired of that and built RefClip. You pick several images and videos right on the feed, and it saves the originals to your own drive. Everything you've saved shows up in a gallery page on your machine where you can search and sort it. It doesn't need a cloud service or an account, and it sends no telemetry.

[Download](https://github.com/wndi1130-dot/refclip/releases/tag/v1.0.0) · [Architecture](docs/architecture.md) · [Design decisions](DECISIONS.md) · [Security](SECURITY.md) · [한국어](README.ko.md)

![RefClip picker on a feed: picked cards are outlined and numbered, and a bar offers to save the originals](docs/demo-picker.png)

## What you get

| | |
|---|---|
| Picker | Press `Alt+S` on X or Pinterest, click cards to pick them, then save. You can keep picking while large videos download. |
| Originals | Images are saved at full size (`?name=orig` on X, `/originals/` on Pinterest). HLS (`.m3u8`) video streams are remuxed to `.mp4` with `ffmpeg`. |
| Storage | An archive copy with `meta.json` (author, source URL, SHA-256), plus a copy in your collection folder. Existing files are never overwritten, and repeat saves are caught by ID and hash. |
| Gallery | `00_모아보기.html`, served on `127.0.0.1:5191`, with folder sidebar, `/` search, lightbox, and drag-and-drop moves with Undo. |
| Rust parts | `refclip-host` (Native Messaging host, up to 6 parallel downloads). `refgallery` and `refserve` use no external crates. |
| Tests | 194 pass in CI on Windows: gallery 116, native host 68, extension JS 10 |

![RefClip Studio Gallery with a folder sidebar and a grid of saved references](docs/demo-gallery.png)

## Getting started

You need Windows 10 or 11 with Chrome or Edge, a [Rust toolchain](https://rustup.rs), and `ffmpeg` in `PATH` (for example `winget install Gyan.FFmpeg`).

```powershell
git clone https://github.com/wndi1130-dot/refclip.git
cd refclip
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

The installer builds `refgallery`, `refserve` and `refclip-host` into `bin\`, creates `bin\refclip.config.json`, registers the Native Messaging host for Chrome and Edge under your user account (no admin rights), and runs `refclip-host --check`. To keep files on another drive:

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 `
  -CollectionRoot "D:\References\Collection" `
  -OriginalsRoot "D:\References\Originals"
```

A prebuilt Windows x86_64 zip is attached to the [v1.0.0 release](https://github.com/wndi1130-dot/refclip/releases/tag/v1.0.0). Extract it and run `install.ps1 -SkipBuild` to skip the Rust build. That release was cut on 2026-11-28 and doesn't have the fixes merged on 2026-12-24. Build from `main` if you want the current version.

Then load the extension:

1. Open `chrome://extensions` (or `edge://extensions`) and turn on **Developer mode**.
2. Click **Load unpacked** and choose the `extension/` folder.
3. The extension has a fixed ID (`daldnechcmdcfdblgjdifhpiiepofeaa`), so it finds `com.refclip.host` on its own.

Without options, files go to `~/RefClip/collection` and `~/RefClip/originals`. You can change that with environment variables or the config file; see [docs/development.md](docs/development.md#configuration). Run `uninstall.ps1` to remove the registration.

## How it works

```mermaid
flowchart LR
  F[X or Pinterest feed] --> E[Extension picker]
  E -- Native Messaging --> H[refclip-host]
  H --> A[Archive: originals + meta.json]
  H --> C[Collection folders]
  C --> G[refgallery: 00_모아보기.html]
  G --> S[refserve on 127.0.0.1:5191]
```

1. A page script reads the media data that X and Pinterest already load, and the extension upgrades each link to the original size.
2. `refclip-host` downloads only from an allowlist of X and Pinterest media hosts over HTTPS, checks file types by their magic bytes, and writes both copies.
3. New saves land in `22_X(미분류)` or `23_핀터레스트(미분류)`, the unsorted folders, and the gallery page is rebuilt.

When the unsorted folders fill up, press **미분류 분류하기** (sort unsorted) in the popup. It copies a prompt to your clipboard that lists the unsorted files and your existing folders. Paste that into an AI coding agent that can see images, and the agent moves the files for you. RefClip itself does not call any AI service. The full flow is in [docs/architecture.md](docs/architecture.md).

## Limits

- Windows only. `install.ps1` writes the host registration to the Windows registry (HKCU), and CI runs on Windows only.
- Works on X and Pinterest only, and relies on how those sites deliver media today. If they change their page data, saving may break until I update the code.
- The extension is loaded unpacked from this repository. It is not in the Chrome Web Store.
- The gallery server listens on loopback only. It isn't meant to be shared over a network.
- The UI text is mostly Korean.

## Learn more

- [docs/architecture.md](docs/architecture.md): end-to-end flow, measured binary sizes and scale, repository layout
- [docs/development.md](docs/development.md): running the CI checks locally, configuration order
- [DECISIONS.md](DECISIONS.md): why a native host, the overlay design, concurrency hardening
- [SECURITY.md](SECURITY.md): threat model, SSRF allowlist, how to report a vulnerability

## License

MIT. Copyright (c) 2026 wndi1130-dot. See [LICENSE](LICENSE).

<sub>Made by [Gwijebi](https://wndi1130-dot.github.io/).</sub>
