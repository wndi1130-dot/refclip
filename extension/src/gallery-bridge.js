/**
 * RefClip Gallery Bridge (`http://127.0.0.1:5191/*` 전용).
 *
 * `00_모아보기.html` 안에서 카드 드래그-드롭 폴더 이동과 미분류 AI 분류 프롬프트 복사를
 * Chrome Native Messaging(인증된 고정 확장 ID)으로 안전하게 연결한다.
 */
(function () {
  "use strict";
  if (window.__REFCLIP_GALLERY_BRIDGE__) return;
  window.__REFCLIP_GALLERY_BRIDGE__ = true;
  document.documentElement.dataset.refclipBridge = "1";

  window.addEventListener("message", (ev) => {
    if (ev.source !== window || !ev.data || ev.data.__refclip_gallery !== "req") return;
    const { reqId, action, payload } = ev.data;
    const allowed = new Set(["MOVE_ITEMS", "LIST_UNCLASSIFIED", "REBUILD_GALLERY", "PING"]);
    if (!allowed.has(action)) {
      window.postMessage(
        { __refclip_gallery: "res", reqId, resp: { ok: false, message: "허용되지 않은 동작" } },
        "*"
      );
      return;
    }
    try {
      chrome.runtime.sendMessage({ type: action, ...(payload || {}) }, (resp) => {
        const err = chrome.runtime.lastError;
        window.postMessage(
          {
            __refclip_gallery: "res",
            reqId,
            resp: err
              ? { ok: false, message: err.message }
              : resp || { ok: false, message: "응답 없음" },
          },
          "*"
        );
      });
    } catch (e) {
      window.postMessage(
        { __refclip_gallery: "res", reqId, resp: { ok: false, message: e?.message || String(e) } },
        "*"
      );
    }
  });

  window.postMessage({ __refclip_gallery: "ready" }, "*");
})();
