/**
 * RefClip 확장 보안 단위 테스트 (Node, 외부 의존성 없음).
 *
 * - `gallery-bridge.js`: 허용목록 DTO 조립(`payload.type` 덮어쓰기 불가), 갤러리 표식/출처,
 *   안전한 포트 파싱.
 * - `background.js`: 발신자 ID 검사, 갤러리 브릿지 출처(루프백/file://만) 검사, 저장 요청 정리.
 * - `shared.js`: MAIN-world 응답(https/CDN/ID/미디어 최대 24) 재검증.
 * - `content.js`: `isTrusted` 가드가 실제 핸들러에 붙어 있는지 소스 수준 확인.
 */
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";
import "./require-hooks.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const require = createRequire(import.meta.url);

const bridge = require("./src/gallery-bridge.js");
const bg = require("./src/background.js");
const shared = require("./src/shared.js");

let passed = 0;
const queuedTests = [];
function test(name, fn) {
  queuedTests.push({ name, fn });
}

console.log("Running RefClip bridge/DTO & sender/origin security tests...");

// --- gallery-bridge.js: DTO 허용목록 ---
test("bridge: PING dto is exactly {type:'PING'} even if payload tries to overwrite type", () => {
  assert.deepEqual(bridge.buildDto("PING", { type: "SAVE_ITEM", evil: 1 }), { type: "PING" });
  assert.deepEqual(bridge.buildDto("LIST_UNCLASSIFIED", { type: "X" }), {
    type: "LIST_UNCLASSIFIED",
  });
  assert.deepEqual(bridge.buildDto("REBUILD_GALLERY", null), { type: "REBUILD_GALLERY" });
});

test("bridge: MOVE_ITEMS output only has the 4 allowlisted fields (no payload.type leak)", () => {
  const dto = bridge.buildDto("MOVE_ITEMS", {
    type: "SAVE_BATCH",
    items: ["a.jpg", 7, "b.png"],
    target_section: "22_X(미분류)",
    rebuild_html: false,
    action: "save_item",
    __proto__: { polluted: true },
  });
  assert.deepEqual(Object.keys(dto).sort(), [
    "items",
    "rebuild_html",
    "target_section",
    "type",
  ]);
  assert.equal(dto.type, "MOVE_ITEMS");
  assert.deepEqual(dto.items, ["a.jpg", "b.png"]);
  assert.equal(dto.target_section, "22_X(미분류)");
  assert.equal(dto.rebuild_html, false);
  assert.equal(dto.polluted, undefined);
});

test("bridge: MOVE_ITEMS requires non-empty items and target_section", () => {
  assert.equal(bridge.buildDto("MOVE_ITEMS", { items: [], target_section: "x" }), null);
  assert.equal(bridge.buildDto("MOVE_ITEMS", { items: ["a"], target_section: "" }), null);
  assert.equal(bridge.buildDto("MOVE_ITEMS", { items: [1, 2], target_section: "x" }), null);
});

test("bridge: non-allowlisted actions are rejected", () => {
  for (const action of ["SAVE_ITEM", "SAVE_BATCH", "OPEN_GALLERY", "constructor", "toString", ""]) {
    assert.equal(bridge.buildDto(action, { type: "PING" }), null, `action=${action}`);
  }
});

test("bridge: items cap at 500 entries", () => {
  const items = Array.from({ length: 900 }, (_, i) => `f${i}`);
  assert.equal(bridge.buildDto("MOVE_ITEMS", { items, target_section: "s" }).items.length, 500);
});

// --- gallery-bridge.js: 표식/출처/포트 ---
test("bridge: gallery location only for http loopback or file:", () => {
  assert.equal(bridge.isGalleryLocation({ protocol: "http:", hostname: "127.0.0.1" }), true);
  assert.equal(bridge.isGalleryLocation({ protocol: "http:", hostname: "localhost" }), true);
  assert.equal(bridge.isGalleryLocation({ protocol: "file:", hostname: "" }), true);
  assert.equal(bridge.isGalleryLocation({ protocol: "https:", hostname: "127.0.0.1" }), false);
  assert.equal(bridge.isGalleryLocation({ protocol: "http:", hostname: "evil.com" }), false);
  assert.equal(bridge.isGalleryLocation({ protocol: "http:", hostname: "127.0.0.1.evil.com" }), false);
  assert.equal(bridge.isGalleryLocation(null), false);
  assert.equal(bridge.MARKER_NAME, "refclip-gallery");
  assert.equal(bridge.MARKER_VALUE, "refclip-gallery");
});

test("bridge: port parsing accepts 1..65535 integers only, else default", () => {
  assert.equal(bridge.resolvePortFrom("5191", "8080"), 5191);
  assert.equal(bridge.resolvePortFrom("", "8080"), 8080);
  assert.equal(bridge.resolvePortFrom("abc", ""), 5191);
  assert.equal(bridge.resolvePortFrom("0", "65536"), 5191);
  assert.equal(bridge.resolvePortFrom("-1", "5191.5"), 5191);
  assert.equal(bridge.resolvePortFrom(" ", ""), 5191);
  assert.equal(bridge.resolvePortFrom("65535", ""), 65535);
  assert.equal(bridge.DEFAULT_PORT, 5191);
});

// --- background.js: 발신자 ID / 갤러리 출처 ---
test("background: sender id must equal chrome.runtime.id exactly", () => {
  assert.equal(bg.isSameExtensionSender({ id: chrome.runtime.id }), true);
  assert.equal(bg.isSameExtensionSender({ id: "other-extension" }), false);
  assert.equal(bg.isSameExtensionSender({ id: chrome.runtime.id + "x" }), false);
  assert.equal(bg.isSameExtensionSender(null), false);
  assert.equal(bg.isSameExtensionSender({}), false);
});

test("background: gallery bridge sender allows loopback root gallery ports only", () => {
  const s = (url) => ({ tab: { url } });
  const root = "C:/RefClip/collection";
  assert.equal(bg.isGalleryBridgeSender(s("http://127.0.0.1:5191/00_모아보기.html"), 5191, root), true);
  assert.equal(bg.isGalleryBridgeSender(s("http://localhost:5191/00_모아보기.html"), 5191, root), true);
  assert.equal(bg.isGalleryBridgeSender(s("http://127.0.0.1:5191/index.html"), 5191, root), true);
  assert.equal(bg.isGalleryBridgeSender(s("http://127.0.0.1:5191/"), 5191, root), true);
  // 동일 호스트/포트여도 임의 HTML·하위 경로는 거부한다 (`P1-R2-04`).
  assert.equal(bg.isGalleryBridgeSender(s("http://127.0.0.1:5191/evil.html"), 5191, root), false);
  assert.equal(bg.isGalleryBridgeSender(s("http://localhost:5191/sub/index.html"), 5191, root), false);
  assert.equal(bg.isGalleryBridgeSender(s("http://localhost:8080/00_모아보기.html"), 5191, root), false);
  assert.equal(bg.isGalleryBridgeSender(s("https://127.0.0.1:5191/00_모아보기.html"), 5191, root), false);
  assert.equal(bg.isGalleryBridgeSender(s("http://evil.com:5191/00_모아보기.html"), 5191, root), false);
  assert.equal(bg.isGalleryBridgeSender(s("http://127.0.0.1.evil.com:5191/"), 5191, root), false);
  assert.equal(bg.isGalleryBridgeSender(s("https://x.com/u/status/1"), 5191, root), false);
  assert.equal(bg.isGalleryBridgeSender(s(""), 5191, root), false);
  // 확장 자신의 페이지(popup 등)는 tab 이 없다.
  assert.equal(bg.isGalleryBridgeSender({ id: chrome.runtime.id }, 5191, root), true);
});

test("background: gallery bridge sender accepts installed file:// gallery only", () => {
  const f = (url) => ({ tab: { url } });
  const root = "C:/RefClip/collection";
  assert.equal(bg.isGalleryBridgeSender(f("file:///C:/RefClip/collection/00_모아보기.html"), 5191, root), true);
  assert.equal(bg.isGalleryBridgeSender(f("file:///C:/Windows/win.ini"), 5191, root), false);
  assert.equal(bg.isGalleryBridgeSender(f("file:///C:/evil.html"), 5191, root), false);
  // 탭 URL 은 갤러리지만 실제 송신 문서(sender.url) 가 다른 file 이면 거부.
  assert.equal(
    bg.isGalleryBridgeSender(
      {
        tab: { url: "file:///C:/RefClip/collection/00_모아보기.html" },
        url: "file:///C:/evil.html",
      },
      5191,
      root
    ),
    false
  );
});

test("background: verifyGallerySession enforces matching port and Native Host secret check", async () => {
  const sender = { tab: { url: "http://127.0.0.1:5191/00_모아보기.html" } };
  const tok = "0123456789abcdef0123456789abcdef";
  const fakeNative = (allowVerify) => async (payload) => {
    if (payload.action === "ping") {
      return { ok: true, data: { serve_port: 5191, collection_root: "C:/RefClip/collection" } };
    }
    if (payload.action === "verify_gallery_session") {
      return allowVerify && payload.session_token === tok && payload.port === 5191
        ? { ok: true, data: { verified: true } }
        : { ok: false, message: "invalid" };
    }
    return { ok: false };
  };
  const mismatchedPort = await bg.verifyGallerySession(
    sender,
    { refclip_session: tok, refclip_port: 9999 },
    fakeNative(true)
  );
  assert.equal(mismatchedPort.ok, false);
  const rejectedHost = await bg.verifyGallerySession(
    sender,
    { refclip_session: tok, refclip_port: 5191 },
    fakeNative(false)
  );
  assert.equal(rejectedHost.ok, false);
  const verified = await bg.verifyGallerySession(
    sender,
    { refclip_session: tok, refclip_port: 5191 },
    fakeNative(true)
  );
  assert.equal(verified.ok, true);
});

// --- background.js: 저장 요청 정리 ---
test("background: sanitizeSaveItem rejects bad platform / ids / http urls", () => {
  assert.equal(bg.sanitizeSaveItem(null), null);
  assert.equal(bg.sanitizeSaveItem({ platform: "tiktok", source_id: "123" }), null);
  assert.equal(bg.sanitizeSaveItem({ platform: "x", source_id: "" }), null);
  assert.equal(
    bg.sanitizeSaveItem({ platform: "x", source_id: "abc<script>", source_url: "https://a.com" }),
    null
  );
  assert.equal(bg.sanitizeSaveItem({ platform: "x", source_url: "http://pbs.twimg.com/a.jpg" }), null);
  assert.equal(
    bg.sanitizeSaveItem({ platform: "x", source_url: "javascript:alert(1)", source_id: "1" }).source_url,
    ""
  );
});

test("background: sanitizeSaveItem keeps allowlisted fields and https media only (cap 24)", () => {
  const media = Array.from({ length: 40 }, (_, i) => ({
    kind: "photo",
    url: `https://pbs.twimg.com/media/IMG${i}.jpg`,
    fallback_urls: [],
    hls_url: null,
    poster_url: null,
  }));
  media.push({ kind: "video", url: "http://evil.com/x.mp4" });
  media.push({ kind: "video", url: "https://video.twimg.com/v/x.mp4", hls_url: "https://evil/x.m3u8" });

  const out = bg.sanitizeSaveItem({
    platform: "x",
    source_id: "2121444034418024496",
    source_url: "https://x.com/a/status/2121444034418024496",
    author: "a".repeat(200),
    title: "t".repeat(5000),
    media,
    evil: "must-not-pass",
    action: "save_item",
    type: "SAVE_ITEM",
  });
  assert.ok(out);
  assert.equal(out.evil, undefined);
  assert.equal(out.action, undefined);
  assert.equal(out.type, undefined);
  assert.equal(out.author.length, 128);
  assert.equal(out.title.length, 2048);
  assert.equal(out.media.length, 24);
  // 25번째는 잘려나가고, evil CDN / hls 는 걸러진다.
  assert.equal(
    out.media.every((m) => m.url === "" || m.url.startsWith("https://")),
    true
  );

  const video = out.media.find((m) => m.kind === "video");
  if (video) {
    assert.equal(video.hls_url, null);
  }

  // P2-R2-04: HLS-only 영상(url="" + 유효 hls_url)은 보존되고 비-CDN https 도메인은 거부한다.
  const mixed = bg.sanitizeSaveItem({
    platform: "x",
    source_id: "2121444034418024497",
    source_url: "https://x.com/a/status/2121444034418024497",
    media: [
      { kind: "video", url: "", hls_url: "https://video.twimg.com/ext_tw_video/1/pl/v.m3u8" },
      { kind: "photo", url: "https://evil.example.com/ssrf.jpg" },
    ],
  });
  assert.equal(mixed.media.length, 1);
  assert.equal(mixed.media[0].url, "");
  assert.equal(mixed.media[0].hls_url, "https://video.twimg.com/ext_tw_video/1/pl/v.m3u8");
});

test("background: safeHttpsUrl only permits https", () => {
  assert.equal(bg.safeHttpsUrl("https://a.com/x"), "https://a.com/x");
  assert.equal(bg.safeHttpsUrl("http://a.com/x"), "");
  assert.equal(bg.safeHttpsUrl("ftp://a.com/x"), "");
  assert.equal(bg.safeHttpsUrl("not a url"), "");
  assert.equal(bg.safeHttpsUrl(null), "");
});

// --- shared.js: MAIN-world 응답 재검증 ---
test("shared: isAllowedCdnUrl permits only https on the exact CDN hosts", () => {
  assert.equal(shared.isAllowedCdnUrl("https://pbs.twimg.com/media/a.jpg"), true);
  assert.equal(shared.isAllowedCdnUrl("https://video.twimg.com/v/a.mp4"), true);
  assert.equal(shared.isAllowedCdnUrl("https://i.pinimg.com/originals/a.jpg"), true);
  assert.equal(shared.isAllowedCdnUrl("http://pbs.twimg.com/media/a.jpg"), false);
  assert.equal(shared.isAllowedCdnUrl("https://pbs.twimg.com.evil.com/a.jpg"), false);
  assert.equal(shared.isAllowedCdnUrl("https://evilpinimg.com/a.jpg"), false);
  assert.equal(shared.isAllowedCdnUrl("javascript:alert(1)"), false);
  assert.equal(shared.isAllowedCdnUrl(null), false);
});

test("shared: sanitizeHookedItem rejects bad ids and caps media at 24", () => {
  assert.equal(shared.sanitizeHookedItem(null), null);
  assert.equal(shared.sanitizeHookedItem({ source_id: "has space", media: [] }), null);
  assert.equal(
    shared.sanitizeHookedItem({ source_id: "123", media: [{ kind: "photo", url: "http://x" }] }),
    null
  );
  const media = Array.from({ length: 60 }, (_, i) => ({
    kind: "photo",
    url: `https://pbs.twimg.com/media/${i}.jpg`,
  }));
  const out = shared.sanitizeHookedItem({ source_id: "2121444034418024496", media });
  assert.equal(out.media.length, shared.SAFE_MEDIA_MAX);
  assert.equal(shared.SAFE_MEDIA_MAX, 24);
  assert.equal(out.title, "");
});

// --- content.js: isTrusted 가드(소스 수준) ---
test("content: user-initiated save handlers guard on event.isTrusted", () => {
  const src = readFileSync(join(here, "src/content.js"), "utf8");
  const count = (src.match(/!e\.isTrusted/g) || []).length;
  assert.ok(count >= 4, `isTrusted 가드가 부족합니다: ${count}`);
  // 저장 핸들러 앞에 반드시 trust 검사가 있어야 한다.
  assert.match(src, /dockSaveBtn\.addEventListener\("click", \(e\) => \{\s*\n\s*if \(!e\.isTrusted\)/);
  assert.match(src, /btn\.addEventListener\("click", async \(e\) => \{\s*\n\s*if \(!e\.isTrusted\)/);
  // MAIN-world 응답은 sanitize 를 거쳐서만 저장된다.
  assert.match(src, /waiter\.resolve\(Shared\.sanitizeHookedItem\(event\.data\.item\)\)/);
});

test("background: gallery bridge sender rejects file:// URLs with non-empty host and non-extension tabless URLs", () => {
  assert.equal(
    bg.isGalleryBridgeSender(
      { url: "file://evil-host/C:/RefClip/collection/00_%EB%AA%A8%EC%95%84%EB%B3%B4%EA%B8%B0.html" },
      5191,
      "C:/RefClip/collection"
    ),
    false
  );
  assert.equal(
    bg.isGalleryBridgeSender(
      { tab: { url: "file://evil-host/C:/RefClip/collection/00_%EB%AA%A8%EC%95%84%EB%B3%B4%EA%B8%B0.html" } },
      5191,
      "C:/RefClip/collection"
    ),
    false
  );
  assert.equal(
    bg.isGalleryBridgeSender(
      {
        tab: { url: "file:///C:/RefClip/collection/00_%EB%AA%A8%EC%95%84%EB%B3%B4%EA%B8%B0.html" },
        url: "file://evil-host/C:/RefClip/collection/00_%EB%AA%A8%EC%95%84%EB%B3%B4%EA%B8%B0.html",
      },
      5191,
      "C:/RefClip/collection"
    ),
    false
  );
  assert.equal(
    bg.isGalleryBridgeSender(
      { url: `chrome-extension://${chrome.runtime.id}/popup.html` },
      5191,
      "C:/RefClip/collection"
    ),
    true
  );
});

test("background: sanitizeSaveItem strips non-CDN top-level poster_url and keeps CDN poster_url", () => {
  const dirty = bg.sanitizeSaveItem({
    platform: "x",
    source_id: "2121444034418024498",
    source_url: "https://x.com/a/status/2121444034418024498",
    poster_url: "https://evil.example.com/p.jpg",
    media: [{ kind: "video", url: "https://video.twimg.com/v/1.mp4" }],
  });
  assert.equal(dirty.poster_url, null);

  const clean = bg.sanitizeSaveItem({
    platform: "x",
    source_id: "2121444034418024499",
    source_url: "https://x.com/a/status/2121444034418024499",
    poster_url: "https://pbs.twimg.com/media/p.jpg",
    media: [{ kind: "video", url: "https://video.twimg.com/v/2.mp4" }],
  });
  assert.equal(clean.poster_url, "https://pbs.twimg.com/media/p.jpg");
});

for (const t of queuedTests) {
  await t.fn();
  passed++;
  console.log(`  ok - ${t.name}`);
}
console.log(`\nAll ${passed} RefClip security tests passed.`);
