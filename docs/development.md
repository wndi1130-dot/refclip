# Development

## Running tests locally

These are the same steps CI runs on `windows-latest` (see [`.github/workflows/ci.yml`](../.github/workflows/ci.yml)). You need Rust with `rustfmt` and `clippy`, Node.js, and `ffmpeg` in `PATH`. CI uses Node.js 22.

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

The counts in the comments match the CI run for commit `00340de` on 2026-12-24.

## Configuration

`refclip-host` resolves paths in strict priority order:

1. Environment variables: `REFCLIP_COLLECTION_ROOT`, `REFCLIP_ORIGINALS_ROOT`, `REFCLIP_ARCHIVE_DIR`, `REFCLIP_REFGALLERY_BIN`, `REFCLIP_REFSERVE_BIN`, `REFCLIP_FFMPEG_BIN`, `REFCLIP_SERVE_PORT`
2. Local `bin/refclip.config.json` (gitignored; see [`refclip.config.example.json`](../refclip.config.example.json)). `REFCLIP_CONFIG` can point at another file.
3. Portable defaults: `~/RefClip/collection` and `~/RefClip/originals`
