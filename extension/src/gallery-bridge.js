/**
 * RefClip Gallery Bridge (`http://127.0.0.1:5191/*` · `http://localhost:5191/*` 전용).
 *
 * `00_모아보기.html` 안에서 카드 드래그-드롭 폴더 이동과 미분류 AI 분류 프롬프트 복사를
 * Chrome Native Messaging(인증된 고정 확장 ID)으로 안전하게 연결한다.
 *
 * 안전 규칙:
 *  - 서버가 넣어 준 갤러리 표식(`meta[name="refclip-gallery"]`)이 있는 페이지에서만 켠다.
 *    표식이 없는 페이지(인터넷 사이트·다른 로컬 사이트)에서는 아무 메시지도 받지 않는다.
 *  - 페이지가 보낸 payload 를 그대로 펼치지 않는다. 정해진 모양(DTO)만 직접 조립해서
 *    `type` 을 절대 덮어쓸 수 없게 한다.
 *  - 포트는 표식 meta(`refclip-port`)나 지금 문서의 포트에서만 온다(임의 값 무시).
 */
(function () {
  "use strict";

  const MARKER_NAME = "refclip-gallery";
  const MARKER_VALUE = "refclip-gallery";
  const DEFAULT_PORT = 5191;

  function readMeta(name) {
    const el = document.querySelector(`meta[name="${name}"]`);
    const v = el && el.getAttribute("content");
    return v ? String(v).trim() : "";
  }

  /** 지금 문서가 RefClip 갤러리인가 (표식 meta + 루프백/파일 주소). */
  function isGalleryLocation(loc) {
    if (!loc) return false;
    const proto = loc.protocol;
    if (proto === "file:") return true;
    if (proto !== "http:") return false;
    const host = loc.hostname;
    return host === "127.0.0.1" || host === "localhost";
  }

  function isRootGalleryPathname(pathname) {
    try {
      const dec = decodeURIComponent(String(pathname || ""));
      return dec === "/" || dec === "/index.html" || dec === "/00_모아보기.html";
    } catch {
      return false;
    }
  }

  function isGalleryPage() {
    // 서버가 주입한 표식 meta 와 루트 경로·HTTP 세션 토큰(file:// 제외)이 근거다.
    if (readMeta(MARKER_NAME) !== MARKER_VALUE) return false;
    if (location.protocol === "http:") {
      if (!readMeta("refclip-session")) return false;
      if (!isRootGalleryPathname(location.pathname)) return false;
    }
    return isGalleryLocation(location);
  }

  /** 표식·문서 주소에서만 포트를 정한다(1..65535). */
  function resolvePortFrom(metaPort, locationPort) {
    const candidates = [metaPort, locationPort];
    for (const raw of candidates) {
      if (!raw) continue;
      const n = Number(raw);
      if (Number.isInteger(n) && n >= 1 && n <= 65535) return n;
    }
    return DEFAULT_PORT;
  }

  function resolvePort() {
    return resolvePortFrom(readMeta("refclip-port"), location.port);
  }

  /** 페이지 → 확장 요청을 정해진 DTO 모양으로만 만든다. `type` 은 우리가 정한다. */
  function buildDto(action, payload) {
    const data = payload && typeof payload === "object" ? payload : {};
    switch (action) {
      case "MOVE_ITEMS": {
        const items = Array.isArray(data.items)
          ? data.items.filter((x) => typeof x === "string").slice(0, 500)
          : [];
        const target = typeof data.target_section === "string" ? data.target_section : "";
        if (!items.length || !target) return null;
        // 출력은 오직 이 4개 필드. 페이지가 준 다른 키(`type` 포함)는 절대 새어 나가지 않는다.
        return {
          type: "MOVE_ITEMS",
          items,
          target_section: target,
          rebuild_html: data.rebuild_html !== false,
        };
      }
      case "LIST_UNCLASSIFIED":
      case "REBUILD_GALLERY":
      case "PING":
        return { type: action };
      default:
        return null;
    }
  }

  // Node 단위 테스트용 순수 헬퍼(브라우저 content script 에서는 `module` 이 없다).
  if (typeof module !== "undefined" && module.exports) {
    module.exports = {
      buildDto,
      isGalleryLocation,
      resolvePortFrom,
      DEFAULT_PORT,
      MARKER_NAME,
      MARKER_VALUE,
    };
  }
  if (typeof window === "undefined" || typeof document === "undefined") return;
  if (window.__REFCLIP_GALLERY_BRIDGE__) return;

  if (!isGalleryPage()) return;

  window.__REFCLIP_GALLERY_BRIDGE__ = true;
  document.documentElement.dataset.refclipBridge = "1";
  const port = resolvePort();
  document.documentElement.setAttribute("data-refclip-port", String(port));

  window.addEventListener("message", (ev) => {
    if (ev.source !== window || !ev.data || ev.data.__refclip_gallery !== "req") return;
    // 문서가 포트를 명시했다면 지금 서버 포트와 같을 때만 답한다(교차 창 응답 차단).
    // (생성된 갤러리 HTML 은 포트를 보내지 않으므로 없으면 허용 — source 검사가 1차 방어선.)
    if (ev.data.refclip_port != null && ev.data.refclip_port !== port) return;
    const reqId = typeof ev.data.reqId === "string" ? ev.data.reqId.slice(0, 64) : "";
    const action = ev.data.action;

    const reply = (resp) => {
      window.postMessage({ __refclip_gallery: "res", reqId, resp }, "*");
    };
    const dto = buildDto(action, ev.data.payload);
    if (!dto) {
      reply({ ok: false, message: "허용되지 않은 동작" });
      return;
    }
    try {
      chrome.runtime.sendMessage(
        {
          ...dto,
          refclip_session: readMeta("refclip-session"),
          refclip_port: port,
        },
        (resp) => {
        const err = chrome.runtime.lastError;
        reply(
          err ? { ok: false, message: err.message } : resp || { ok: false, message: "응답 없음" }
        );
      });
    } catch (e) {
      reply({ ok: false, message: e?.message || String(e) });
    }
  });

  window.postMessage({ __refclip_gallery: "ready" }, "*");
})();
