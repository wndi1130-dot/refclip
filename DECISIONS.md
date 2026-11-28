# Engineering Design Decisions

This document records the core architectural decisions and Virtual State Machine invariants behind **RefClip**.

---

## 1. Why a Rust Native Messaging Host instead of `chrome.downloads`?

- `chrome.downloads` is confined to Chrome's download directory, cannot atomically write dual copies (immutable original archive + curated collection folder), cannot invoke `ffmpeg` to remux HLS `.m3u8` streams or extract missing video posters, cannot perform SHA-256 deduplication against existing local archives, and cannot trigger `refgallery` to regenerate the local Studio Gallery HTML.
- A lightweight Rust binary (`refclip-host`) over Chrome's 4-byte little-endian stdio Native Messaging channel executes with minimal memory, compiles with LTO + strip, requires zero runtime (no Python/Node dependency for the host), and enforces OS-level atomic file operations (`create_new`, `sync_all`, temp-file rename).

## 2. Document-Space GPU Overlay (`#rc4-layer`) vs. Viewport-Recalculated Boxes

- **Problem**: Early prototypes positioned selection boxes in `position: fixed` and recalculated `getBoundingClientRect()` on every scroll event, causing visible lag on fast scrolling and breaking clicks whenever DOM nodes were torn down and recreated.
- **Solution**: `#rc4-layer` uses `position: absolute` in document coordinates (`scrollX/scrollY` baked in), so Chrome's GPU compositor scrolls boxes 1:1 at 120fps with zero JavaScript per-frame reposition jitter.
  - A dynamic `clip-path: inset(...)` tracks only sticky headers and left navigation rails via `requestAnimationFrame`.
  - Box DOM elements live in a persistent pool (`Map<key, rec>`) rather than `innerHTML = ""` rebuilds, and respond on `pointerdown`, preventing dropped clicks during Pinterest Masonry reflows.
  - `getVisibleClippedRect()` intersects media rects with `overflow: hidden/clip` ancestors, `isOccludedByModal()` suppresses feed boxes behind open `[role="dialog"]` modals, and X boxes clamp strictly above `[role="group"]` action bars.

## 3. Virtual State Machine & Concurrency Hardening (v4.2–v4.4)

Because RefClip handles multi-threaded concurrent saves (up to 6 Rust worker threads) alongside live gallery rebuilds and drag-and-drop file moves on Windows NTFS, every stateful boundary was audited against 5 invariants:

1. **Non-blocking Parallel Saves**:
   - The Rust stdio loop spawns up to 6 concurrent worker threads synchronized on an `Arc<Mutex<Stdout>>` frame writer. Network downloads and `ffmpeg` remuxing happen entirely outside file locks in isolated `.staging/<id>/` directories.
   - The extension replaced a global `batchBusy` freeze with per-item `savingKeys`, allowing users to keep selecting and saving items while a 100MB video downloads in the background. Closing Picker Mode (`ESC`) surfaces an unobtrusive right-edge `.rc4-edge.rc4-busy` progress badge.
2. **NTFS Sharing-Violation Immunity (`INDEX_RWLOCK` + `REBUILD_MUTEX` + PID-Unique `.tmp`)**:
   - On Windows NTFS, `MoveFileExW` (`fs::rename`) returns `ERROR_ACCESS_DENIED (5)` or `ERROR_SHARING_VIOLATION (32)` if another thread holds a read handle on `ids.tsv` / `hashes.tsv` or `00_모아보기.html`.
   - `store.rs` protects `SavedIndex::load` (`read`) and TSV mutations (`write`) with a strict lock hierarchy (`LockGuard` → `INDEX_RWLOCK` | `REBUILD_MUTEX`, zero nested lock cycles), shrinks `LockGuard` duration from ~300ms to <5ms by dropping it before `rebuild_html`, writes to PID+nanos+sequence-unique temp files, and retries transient Windows sharing errors.
   - `gallery/src/main.rs` likewise writes to PID+nanos-unique `.tmp` files with retryable rename, proven under 4-process simultaneous stress tests.
3. **Debounce Coalescing without Stale Opens**:
   - Rapid consecutive clicks coalesce `rebuild_gallery` behind a 650ms debounce (`needsRebuild`), preventing redundant HTML rebuilds.
   - Clicking **Open Gallery** (`OPEN_GALLERY`) during the 650ms window immediately flushes any pending `needsRebuild` before navigating/reloading the tab so newly saved items never appear missing.
4. **Crash Recovery & Live-Disk Deduplication**:
   - Partial multi-media copy failures roll back both created collection files and the newly created `orig_item_dir`.
   - Host startup sweeps stale `.staging/*` directories older than 1 hour left by abrupt termination.
   - `SavedIndex::load` verifies `Path::is_file()` for every `ids.tsv`/`hashes.tsv` entry so files deleted or moved by the user never cause "ghost duplicate" blocks.
5. **Zero-Dependency Studio Gallery (`gallery/`)**:
   - `refgallery` and `refserve` use **zero external Cargo crates** (pure Rust `std`) — instant compiles, tiny binaries, deterministic HTML generation, and 31-assertion live-Chrome behavioral verification (`tests/browser_behavior.rs`).
   - Lightbox teardown explicitly runs `pause(); removeAttribute('src'); load();` on `<video>` elements so HTTP Range sockets are returned to `refserve` immediately.
