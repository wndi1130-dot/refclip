# Security Policy

## Threat Model & Architectural Boundaries

RefClip is a **100% local-first** toolchain designed with strict fail-closed boundaries across browser, native host, filesystem, and loopback server:

1. **Zero Cloud / Zero Telemetry**:
   - No external backend servers, no analytics, no accounts, no token storage.
   - Network fetches from `refclip-host` go **only** to allowlisted X/Twitter & Pinterest CDN/metadata hosts over HTTPS.
2. **SSRF Protection (`native/src/net.rs`)**:
   - All media and HLS URLs are validated against an explicit domain allowlist (`pbs.twimg.com`, `video.twimg.com`, `cdn.syndication.twimg.com`, `api.fxtwitter.com`, `*.pinimg.com`, `*.pinterest.*`).
   - Private IPs, loopback addresses, `file://`, and arbitrary third-party redirects are rejected by default (`allow_loopback_http = false` in production; enabled only in isolated local tests).
3. **Magic-Byte Verification (`native/src/media.rs`)**:
   - Downloaded files are inspected by binary magic headers (JPEG, PNG, WebP, GIF, AVIF, MP4/MOV/M4V, WebM) — never trusted by URL extension or `Content-Type`.
   - Disguised extensions are rewritten to the true format; non-media payloads (HTML error pages, JSON, scripts) and CMAF init-only fragments (`/0/0/`, `< 4096 B`) are rejected before leaving staging.
4. **Path Traversal & Overwrite Prevention (`native/src/gallery.rs`, `native/src/store.rs`, `gallery/src/serve.rs`)**:
   - Every section and file move path is strictly validated against `..`, drive letters, control chars, hidden `.` / `_` prefixes, and symlink/root escapes.
   - All writes into the collection folder use atomic `OpenOptions::create_new(true)` — existing user files are **never** overwritten.
5. **Loopback-Only HTTP Server (`gallery/src/serve.rs`)**:
   - `refserve` binds exclusively to `127.0.0.1` (default port `5191`), accepts only `GET`/`HEAD`, rejects `..` and encoded path escapes, and caps concurrent connections.
6. **Native Messaging Origin Isolation (`install.ps1`)**:
   - `com.refclip.host.json` restricts `allowed_origins` strictly to RefClip's fixed extension ID (`chrome-extension://daldnechcmdcfdblgjdifhpiiepofeaa/`).
   - `gallery-bridge.js` runs solely on `http://127.0.0.1:5191/*` and `http://localhost:5191/*`, and whitelists only 4 non-destructive IPC actions (`PING`, `LIST_UNCLASSIFIED`, `MOVE_ITEMS`, `REBUILD_GALLERY`).

## Reporting a Vulnerability

If you discover a security issue (SSRF bypass, path traversal, native messaging injection, or XSS in generated gallery HTML), please open a private security advisory on GitHub or report it via repository Issues without exposing sensitive data.
