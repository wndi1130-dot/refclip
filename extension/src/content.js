/**
 * RefClip v4 — Zero-Lag Document-Space Persistent Overlay Picker (`rc4-*` 네임스페이스).
 *
 * 해결한 문제들:
 * 1. 스크롤 지연/밀림 완전 제거: `position: absolute` 문서 좌표 레이어(`#rc4-layer`)로 Chrome GPU 스크롤과 1:1 동기화!
 * 2. 클릭 먹통 완전 해결: 기존 박스를 `textContent=""`로 부수지 않고 영구 풀(`Map<key, boxEl>`)로 재사용 + `pointerdown` 즉시 반응!
 * 3. 사이드바·검색창·숨은 비디오 오탐 제거: 핀터레스트 좌측 레일(< 64px)·상단 검색바·투명/숨김 요소 엄격 필터링 + 헤더 하단 클리핑!
 * 4. `+` 아이콘 픽셀 정중앙 SVG 원형 배지(30×30)!
 * 5. 우측 중앙 `RefClip 선택` 런처에 `×` 숨기기 버튼 추가!
 * 6. 거대 검은 토스트 충돌 방지: `rc4-*` 전용 클래스 + `top: 70px; bottom: auto; height: auto` 명시 + 이전 버전 잔여 DOM 자동 제거!
 */
(function () {
  "use strict";

  // 이전 버전(v1~v3)이 열어 둔 탭에 남아 있으면 잔여 DOM 정리
  for (const sel of [
    "#rc-picker-layer",
    "#rc4-layer",
    ".rc-dock",
    ".rc4-dock",
    ".rc-toast",
    ".rc4-toast",
    ".rc-edge-launcher",
    ".rc4-edge",
    ".rc-x-wrap",
    ".rc-pin-btn",
    ".rc-quick-btn",
    ".rc4-quick-btn",
    ".rc-popover",
  ]) {
    document.querySelectorAll(sel).forEach((el) => el.remove());
  }
  document.documentElement.classList.remove("rc-picker-on", "rc4-picker-on");

  if (window.__REFCLIP_V4_CLEANUP__) {
    try {
      window.__REFCLIP_V4_CLEANUP__();
    } catch {}
  }

  const Shared = window.RefClipShared;
  if (!Shared) return;

  const platform = Shared.detectPlatform(location.href);
  if (!platform) return;

  const SVG_PLUS =
    '<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" aria-hidden="true"><path d="M8 3.2v9.6M3.2 8h9.6"/></svg>';
  const SVG_CHECK =
    '<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3.2 8.4l3.1 3.2L12.8 4.6"/></svg>';

  const savedSet = new Set();
  const checkedSet = new Set();
  const pendingCheckIds = new Set();
  let checkTimer = null;

  let pickerActive = false;
  let launcherDismissed = false;
  let lastUrlHref = location.href;

  // key -> TargetRecord (현재 체크 선택된 항목)
  const selectedItems = new Map();
  // 현재 백그라운드 저장 진행 중인 key 집합 (다른 카드 선택·저장을 절대 막지 않음!)
  const savingKeys = new Set();
  // key -> { boxEl, badgeEl, kindEl, hintEl, target, lastRect } (영구 DOM 풀 — 리페인트 시 파괴 안 함!)
  const boxPool = new Map();
  let lastVisibleCount = 0;

  let hookSeq = 1;
  const hookWaiters = new Map();

  function onWindowMessage(event) {
    if (event.source !== window || !event.data || event.data.__refclip !== "res") return;
    const waiter = hookWaiters.get(event.data.reqId);
    if (waiter) {
      clearTimeout(waiter.timer);
      hookWaiters.delete(event.data.reqId);
      // MAIN world(page-hook) 응답은 신뢰할 수 없다. 저장에 쓰기 전에 재검증한다.
      waiter.resolve(Shared.sanitizeHookedItem(event.data.item));
    }
  }
  window.addEventListener("message", onWindowMessage);

  function lookupFromPageHook(plat, id, probeEl) {
    return new Promise((resolve) => {
      if (!id && !probeEl) return resolve(null);
      const reqId = `h${hookSeq++}`;
      let probeAttr = "";
      if (probeEl && probeEl.isConnected) {
        probeAttr = reqId;
        probeEl.setAttribute("data-rc4-probe", probeAttr);
      }
      const timer = setTimeout(() => {
        hookWaiters.delete(reqId);
        if (probeEl && probeEl.isConnected) probeEl.removeAttribute("data-rc4-probe");
        resolve(null);
      }, 380);
      hookWaiters.set(reqId, {
        resolve: (val) => {
          if (probeEl && probeEl.isConnected) probeEl.removeAttribute("data-rc4-probe");
          resolve(val);
        },
        timer,
      });
      window.postMessage(
        { __refclip: "req", reqId, type: "lookup", platform: plat, id: id || "", probeAttr },
        "*"
      );
    });
  }

  function sendBg(msg) {
    return new Promise((resolve) => {
      try {
        chrome.runtime.sendMessage(msg, (resp) => {
          if (chrome.runtime.lastError) {
            resolve({ ok: false, status: "error", message: chrome.runtime.lastError.message });
          } else {
            resolve(resp || { ok: false, status: "error", message: "응답 없음" });
          }
        });
      } catch (e) {
        resolve({ ok: false, status: "error", message: e.message });
      }
    });
  }

  async function fetchPinterestPinApi(pinId) {
    if (!pinId || !/^\d{6,24}$/.test(String(pinId)) || platform !== "pinterest") return null;
    try {
      const data = JSON.stringify({
        options: { id: String(pinId), field_set_key: "detailed" },
        context: {},
      });
      const url = `${location.origin}/resource/PinResource/get/?source_url=${encodeURIComponent(
        `/pin/${pinId}/`
      )}&data=${encodeURIComponent(data)}`;
      const resp = await fetch(url, {
        credentials: "include",
        headers: {
          "X-Requested-With": "XMLHttpRequest",
          Accept: "application/json, text/javascript, */*; q=0.01",
        },
      });
      if (!resp.ok) return null;
      const json = await resp.json();
      const pinData = json?.resource_response?.data;
      if (!pinData) return null;
      const map = Shared.extractPinsFromJson(pinData);
      return map.get(String(pinId)) || null;
    } catch {
      return null;
    }
  }

  function isExcludedNavEl(el) {
    return Boolean(
      el.closest(
        'header, nav, [role="navigation"], [data-test-id="header"], [data-test-id="header-background"], [data-test-id*="avatar" i], [data-test-id*="profile" i], [data-test-id*="pinner" i], [data-test-id*="creator" i], [aria-label*="프로필"], [aria-label*="Profile" i], .rc4-dock, .rc4-toast, .rc4-edge, #rc4-layer'
      )
    );
  }

  function isCircularAvatar(el) {
    if (!el || el.tagName !== "IMG") return false;
    let cur = el;
    for (let i = 0; cur && i < 3; i++, cur = cur.parentElement) {
      const r = cur.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) continue;
      if (Math.abs(r.width - r.height) > Math.max(r.width, r.height) * 0.14) continue;
      const br = getComputedStyle(cur).borderRadius || "";
      if (br.includes("%")) {
        const pct = parseFloat(br);
        if (pct >= 45) return true;
      } else {
        const px = parseFloat(br);
        if (px >= Math.min(r.width, r.height) * 0.45 && r.width <= 260) return true;
      }
    }
    return false;
  }

  /**
   * 핀터레스트·X 카드 내부 이미지/영상이 부모 `overflow: hidden/clip` 둥근 박스 밖으로
   * 삐져나온 영역을 잘라, 실제로 눈에 보이는 정확한 카드 사각형만 돌려준다.
   */
  function getVisibleClippedRect(el) {
    const base = el.getBoundingClientRect();
    let left = base.left;
    let top = base.top;
    let right = base.right;
    let bottom = base.bottom;
    let cur = el.parentElement;
    for (let d = 0; cur && d < 7 && cur !== document.body; d++, cur = cur.parentElement) {
      const cs = getComputedStyle(cur);
      const ox = cs.overflowX;
      const oy = cs.overflowY;
      if (ox === "hidden" || ox === "clip" || ox === "auto" || ox === "scroll") {
        const cr = cur.getBoundingClientRect();
        if (cr.width > 0) {
          left = Math.max(left, cr.left);
          right = Math.min(right, cr.right);
        }
      }
      if (oy === "hidden" || oy === "clip" || oy === "auto" || oy === "scroll") {
        const cr = cur.getBoundingClientRect();
        if (cr.height > 0) {
          top = Math.max(top, cr.top);
          bottom = Math.min(bottom, cr.bottom);
        }
      }
    }
    return {
      left,
      top,
      right,
      bottom,
      width: Math.max(0, right - left),
      height: Math.max(0, bottom - top),
    };
  }

  function isActuallyVisible(el) {
    if (!el || !el.isConnected) return false;
    const cs = getComputedStyle(el);
    if (cs.display === "none" || cs.visibility === "hidden" || parseFloat(cs.opacity) < 0.08) {
      return false;
    }
    return true;
  }

  /**
   * 화면에 열려 있는 모달([role="dialog"], [aria-modal="true"]) 영역을 수집해,
   * 모달 뒤쪽에 가려진 배경 피드 카드가 모달 위로 노란 박스를 뚫고 나오지 않게 막는다.
   */
  function getVisibleModals() {
    const out = [];
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    for (const m of document.querySelectorAll('[role="dialog"], [aria-modal="true"]')) {
      if (!isActuallyVisible(m) || m.closest("#rc4-layer, .rc4-dock, .rc4-toast")) continue;
      const r = m.getBoundingClientRect();
      if (r.width >= 240 && r.height >= 240 && r.right > 0 && r.bottom > 0 && r.left < vw && r.top < vh) {
        out.push({ el: m, rect: r });
      }
    }
    return out;
  }

  function isOccludedByModal(el, rect, modals) {
    if (!modals || modals.length === 0) return false;
    const cx = rect.left + rect.width / 2;
    const cy = rect.top + rect.height / 2;
    for (const { el: mEl, rect: mr } of modals) {
      if (mEl.contains(el)) continue; // 모달 자체 내부의 미디어(예: X 사진 라이트박스)는 허용!
      // 요소 중심점이 모달 안에 있거나 모달과 면적의 30% 이상 겹치면 가려진 배경 카드로 간주
      const centerInside = cx >= mr.left && cx <= mr.right && cy >= mr.top && cy <= mr.bottom;
      if (centerInside) return true;
      const ox = Math.max(0, Math.min(rect.right, mr.right) - Math.max(rect.left, mr.left));
      const oy = Math.max(0, Math.min(rect.bottom, mr.bottom) - Math.max(rect.top, mr.top));
      const area = Math.max(1, rect.width * rect.height);
      if ((ox * oy) / area >= 0.28) return true;
    }
    return false;
  }

  let cachedChromeMetrics = { ts: 0, headerBottom: 0, leftRail: 0 };

  function measureSiteChrome(force = false) {
    const now = Date.now();
    if (!force && now - cachedChromeMetrics.ts < 400) return cachedChromeMetrics;
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    let headerBottom = 0;
    let leftRail = 0;

    // 실제 fixed/sticky 상단 헤더·카테고리 바 및 좌측 세로 네비게이션 레일 동적 실측
    // (로그인/비로그인 핀터레스트·X 모두 하드코딩 없이 0px 정확도로 감지!)
    const candidates = document.querySelectorAll(
      "header, nav, [role='navigation'], [role='tablist'], [data-test-id]"
    );
    for (let i = 0; i < candidates.length; i++) {
      const el = candidates[i];
      if (el.id === "rc4-layer" || el.className?.toString?.().includes("rc4-")) continue;
      const cs = getComputedStyle(el);
      const pos = cs.position;
      if (pos !== "fixed" && pos !== "sticky") continue;
      if (cs.display === "none" || cs.visibility === "hidden" || parseFloat(cs.opacity) < 0.05) continue;
      const r = el.getBoundingClientRect();
      if (r.width < 20 || r.height < 20) continue;

      // 상단 고정/스티키 바 (검색창, 카테고리 필터바, X 추천/팔로잉·게시 바)
      if (
        r.width > vw * 0.45 &&
        r.top >= -4 &&
        r.top <= 95 &&
        r.height >= 24 &&
        r.height <= 155 &&
        r.bottom <= 165
      ) {
        if (r.bottom > headerBottom) headerBottom = Math.round(r.bottom);
      }

      // 좌측 고정 세로 레일 (로그인 핀터레스트 아이콘 바 등 — 비로그인 화면에 없으면 0 유지!)
      if (
        platform === "pinterest" &&
        r.left >= -4 &&
        r.left <= 6 &&
        r.width >= 48 &&
        r.width <= 96 &&
        r.height > vh * 0.55
      ) {
        if (r.right > leftRail) leftRail = Math.round(r.right);
      }
    }
    // 핀터레스트 카테고리 바처럼 data-test-id 가 없는 sticky/fixed 상단 바 보완 스캔 (RefClip 자체 UI 제외!)
    if (platform === "pinterest") {
      for (const el of document.querySelectorAll("div, section, ul")) {
        if (
          el.id === "rc4-layer" ||
          el.closest(".rc4-dock, .rc4-toast, .rc4-edge, [role='dialog'], [aria-modal='true']")
        ) {
          continue;
        }
        const cs = getComputedStyle(el);
        if (cs.position !== "sticky" && cs.position !== "fixed") continue;
        if (cs.display === "none" || cs.visibility === "hidden" || parseFloat(cs.opacity) < 0.05) continue;
        const r = el.getBoundingClientRect();
        if (
          r.width > vw * 0.48 &&
          r.top >= -4 &&
          r.top <= 115 &&
          r.height >= 28 &&
          r.height <= 170 &&
          r.bottom <= 185
        ) {
          if (r.bottom > headerBottom) headerBottom = Math.round(r.bottom);
        }
      }
    }

    if (platform === "pinterest" && headerBottom < 60) {
      const hdr =
        document.querySelector('[data-test-id="header-background"]') ||
        document.querySelector('[data-test-id="header"]') ||
        document.querySelector("header");
      if (hdr) {
        const r = hdr.getBoundingClientRect();
        if (r.height > 20 && r.height < 140 && r.top <= 10) headerBottom = Math.round(r.bottom);
      }
    } else if (platform === "x" && headerBottom < 48) {
      headerBottom = 53;
    }

    cachedChromeMetrics = { ts: now, headerBottom, leftRail };
    return cachedChromeMetrics;
  }

  function getStickyHeaderBottom() {
    return measureSiteChrome().headerBottom;
  }

  function getLeftRailRight() {
    return measureSiteChrome().leftRail;
  }

  function extractXVideoMediaId(url) {
    const m = String(url || "").match(
      /(?:amplify_video|ext_tw_video|tweet_video)(?:_thumb)?\/(\d{6,24})\//i
    );
    return m ? m[1] : "";
  }

  function pinimgHashOf(url) {
    const clean = String(url || "").split(/[?#]/)[0];
    const file = clean.split("/").pop() || "";
    const stem = file.split(".")[0] || "";
    return stem.length >= 12 ? stem : "";
  }

  function findPinLinkNear(el) {
    const directA = el.closest?.('a[href*="/pin/"]');
    if (directA) {
      const id = Shared.extractPinIdFromUrl(directA.href);
      if (id) return { id, url: directA.href };
    }
    let cur = el.parentElement;
    for (let depth = 0; cur && depth < 7; depth++, cur = cur.parentElement) {
      if (cur === document.body) break;
      const links = cur.querySelectorAll('a[href*="/pin/"]');
      if (links.length === 1) {
        const id = Shared.extractPinIdFromUrl(links[0].href);
        if (id) return { id, url: links[0].href };
      } else if (links.length > 1) {
        break;
      }
    }
    const pageId = Shared.extractPinIdFromUrl(location.href);
    if (pageId) return { id: pageId, url: location.href };
    return null;
  }

  function containerLooksLikePinVideo(el) {
    if (!el) return false;
    if (el.tagName === "VIDEO") return true;
    const pinCard =
      el.closest?.('[data-test-id="pin"], [data-test-id="pinWrapper"], [role="listitem"]') ||
      el.parentElement?.parentElement;
    if (!pinCard) return false;
    const vid = pinCard.querySelector("video");
    if (vid && isActuallyVisible(vid)) {
      const vr = vid.getBoundingClientRect();
      if (vr.width >= 80 && vr.height >= 80) return true;
    }
    for (const s of pinCard.querySelectorAll("div, span")) {
      if (s.children.length === 0 && /^\d{1,2}:\d{2}$/.test((s.textContent || "").trim())) {
        return true;
      }
    }
    return false;
  }

  function getTweetInfo(article) {
    const timeLink = article.querySelector("time")?.closest("a[href]");
    if (timeLink) {
      const id = Shared.extractTweetIdFromUrl(timeLink.href);
      if (id) return { id, url: timeLink.href };
    }
    const statusLinks = Array.from(article.querySelectorAll('a[href*="/status/"]'));
    // /analytics 링크보다 실제 글/미디어 링크 우선
    statusLinks.sort((a, b) => (a.href.includes("/analytics") ? 1 : 0) - (b.href.includes("/analytics") ? 1 : 0));
    for (const a of statusLinks) {
      const id = Shared.extractTweetIdFromUrl(a.href);
      if (id) return { id, url: a.href };
    }
    // 중요: 상세 페이지 아래쪽 답글/관련 트윗에 현재 URL 글번호를 잘못 덮어쓰는 거짓 중복 방지!
    const pageId = Shared.extractTweetIdFromUrl(location.href);
    const firstArticle = document.querySelector("article");
    if (pageId && article === firstArticle) {
      return { id: pageId, url: location.href };
    }
    return null;
  }

  const X_MEDIA_SELECTOR = [
    "video",
    'img[src*="pbs.twimg.com/media/"]',
    'img[src*="pbs.twimg.com/card_img/"]',
    'img[src*="pbs.twimg.com/ext_tw_video_thumb/"]',
    'img[src*="pbs.twimg.com/amplify_video_thumb/"]',
    'img[src*="pbs.twimg.com/tweet_video_thumb/"]',
  ].join(", ");

  function extractXArticleText(article) {
    if (!article) return "";
    const tid = article.querySelector('[data-testid="tweetText"]');
    if (tid?.innerText?.trim()) return tid.innerText.trim();
    const langNode = article.querySelector("div[lang], span[lang]");
    return langNode?.innerText?.trim() || "";
  }

  /**
   * 화면 주변(뷰포트 ±300px 버퍼)의 실제 미디어 요소들을 문서 좌표(scrollX/scrollY 포함)로 수집한다.
   */
  function discoverTargets() {
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const sx = window.scrollX;
    const sy = window.scrollY;
    const headerBottom = getStickyHeaderBottom();
    const leftRail = getLeftRailRight();
    const openModals = getVisibleModals();
    const byKey = new Map();

    if (platform === "pinterest") {
      const nodes = document.querySelectorAll('img[src*="pinimg.com/"], video');
      for (const el of nodes) {
        if (isExcludedNavEl(el) || !isActuallyVisible(el) || isCircularAvatar(el)) continue;
        // 카드의 overflow:hidden 둥근 마스크 기준 실제 보이는 영역으로 클리핑!
        const rect = getVisibleClippedRect(el);
        if (rect.width < 95 || rect.height < 95) continue;
        if (rect.left < leftRail - 4 || rect.right > vw + 40) continue;
        if (rect.bottom < headerBottom + 24 || rect.top > vh + 260) continue;
        if (isOccludedByModal(el, rect, openModals)) continue;

        const isVideoEl = el.tagName === "VIDEO";
        const src = isVideoEl ? el.poster || "" : el.currentSrc || el.src || "";
        if (!isVideoEl) {
          if (Shared.isJunkPinImageUrl(src)) continue;
          const alt = (el.alt || "").trim().toLowerCase();
          if (
            alt === "내 프로필" ||
            alt === "프로필" ||
            alt === "my profile" ||
            alt === "profile" ||
            alt.includes("프로필 사진") ||
            alt.includes("profile picture")
          ) {
            continue;
          }
          if (el.naturalWidth > 0 && (el.naturalWidth < 120 || el.naturalHeight < 120)) continue;
        }

        const pinInfo = findPinLinkNear(el);
        // 핀 링크가 없는 마케팅 히어로 배너·보드 커버·프로필·광고 이미지는 제외 (실제 핀 카드·핀 상세만 허용!)
        if (!pinInfo) {
          if (
            !el.closest?.(
              '[data-test-id="pin"], [data-test-id="pinWrapper"], [data-test-id="pin-closeup-image"], [data-test-id="gated-pin-image"], [data-test-id="gated-pin-rep"]'
            )
          ) {
            continue;
          }
          if (
            el.closest?.(
              '[data-test-id="board-card"], [data-test-id*="pinner"], [data-test-id*="profile-header"]'
            )
          ) {
            continue;
          }
          const anyLink = el.closest?.("a[href]");
          if (anyLink) {
            const href = anyLink.getAttribute("href") || "";
            if (href && !href.includes("/pin/")) continue;
          }
        }
        const hash = pinimgHashOf(src);
        const sourceId = pinInfo?.id || (hash ? `img_${hash.slice(0, 16)}` : "");
        if (!sourceId) continue;

        const visHeight = rect.bottom - Math.max(rect.top, headerBottom);
        if (visHeight < 65) continue;

        const rawTitle = (!isVideoEl ? el.alt : "") || "";
        const cleanTitle = /^(포함된 이미지:|이 이미지에 포함될 수 있는 내용:|내 프로필|profile)/i.test(
          rawTitle.trim()
        )
          ? ""
          : rawTitle.trim();

        const docRect = {
          left: Math.round(rect.left + sx),
          top: Math.round(rect.top + sy),
          width: Math.round(rect.width),
          height: Math.round(rect.height),
          clipOffsetY:
            rect.top < headerBottom
              ? Math.min(Math.round(headerBottom - rect.top + 4), Math.max(0, Math.round(rect.height - 52)))
              : 0,
        };
        const isVideo = isVideoEl || containerLooksLikePinVideo(el);
        const area = rect.width * rect.height;
        const prev = byKey.get(sourceId);
        if (!prev || area > prev.area || (isVideo && !prev.isVideo)) {
          byKey.set(sourceId, {
            key: sourceId,
            sourceId: pinInfo?.id || sourceId,
            url: pinInfo?.url || location.href,
            element: el,
            docRect,
            area,
            thumb: src,
            directImgUrl: !isVideoEl && !Shared.isJunkPinImageUrl(src) ? src : "",
            title: cleanTitle,
            isVideo,
          });
        }
      }
    } else if (platform === "x") {
      for (const article of document.querySelectorAll("article")) {
        const artRect = article.getBoundingClientRect();
        if (artRect.bottom < headerBottom + 24 || artRect.top > vh + 260) continue;

        const mediaNodes = Array.from(article.querySelectorAll(X_MEDIA_SELECTOR)).filter((m) => {
          if (!isActuallyVisible(m)) return false;
          if (m.tagName === "IMG" && (m.src || "").includes("profile_images/")) return false;
          const r = getVisibleClippedRect(m);
          return r.width >= 70 && r.height >= 70;
        });
        if (mediaNodes.length === 0) continue;

        const info = getTweetInfo(article);
        if (!info) continue;

        // 트윗 하단 액션바(좋아요·리트윗·+ X(미분류)) 위쪽으로 상자를 엄격 제한해 버튼 가림/침범 방지
        const actionBar = article.querySelector('[role="group"]:last-of-type');
        const barRect = actionBar ? actionBar.getBoundingClientRect() : null;
        const maxAllowedB =
          barRect && barRect.top > artRect.top + 48
            ? Math.min(artRect.bottom, barRect.top - 4)
            : artRect.bottom;

        let minL = Infinity,
          minT = Infinity,
          maxR = -Infinity,
          maxB = -Infinity;
        for (const m of mediaNodes) {
          const r = getVisibleClippedRect(m);
          // 트윗 본체·액션바 위쪽 영역 안쪽으로 엄격 제한 (다른 트윗 침범 방지)
          const l = Math.max(r.left, artRect.left);
          const t = Math.max(r.top, artRect.top);
          const ri = Math.min(r.right, artRect.right);
          const b = Math.min(r.bottom, maxAllowedB);
          if (ri - l < 50 || b - t < 50) continue;
          minL = Math.min(minL, l);
          minT = Math.min(minT, t);
          maxR = Math.max(maxR, ri);
          maxB = Math.max(maxB, b);
        }
        if (!isFinite(minL)) continue;

        const visHeight = maxB - Math.max(minT, headerBottom);
        if (maxR - minL < 80 || visHeight < 65) continue;
        if (
          isOccludedByModal(
            article,
            { left: minL, top: minT, right: maxR, bottom: maxB, width: maxR - minL, height: maxB - minT },
            openModals
          )
        ) {
          continue;
        }

        const docRect = {
          left: Math.round(minL + sx),
          top: Math.round(minT + sy),
          width: Math.round(maxR - minL),
          height: Math.round(maxB - minT),
          clipOffsetY: minT < headerBottom ? Math.min(Math.round(headerBottom - minT + 4), Math.max(0, Math.round(maxB - minT - 52))) : 0,
        };

        const vid = article.querySelector("video");
        const img = article.querySelector(
          'img[src*="pbs.twimg.com/media/"], img[src*="pbs.twimg.com/card_img/"], img[src*="pbs.twimg.com/amplify_video_thumb/"], img[src*="pbs.twimg.com/ext_tw_video_thumb/"]'
        );
        const isVideo = Boolean(vid);
        byKey.set(info.id, {
          key: info.id,
          sourceId: info.id,
          url: info.url,
          element: article,
          docRect,
          area: docRect.width * docRect.height,
          thumb: (vid && vid.poster) || img?.src || "",
          directImgUrl: img?.src || "",
          title: extractXArticleText(article),
          isVideo,
        });
      }
    }

    return Array.from(byKey.values());
  }

  async function buildXPayload(entry) {
    const article = entry.element?.isConnected ? entry.element : null;
    const info = (article && getTweetInfo(article)) || { id: entry.sourceId, url: entry.url };
    if (!info?.id) return null;

    const authorMatch =
      info.url.match(/x\.com\/([^/]+)\/status\//i) ||
      info.url.match(/twitter\.com\/([^/]+)\/status\//i);
    const urlAuthor = authorMatch && authorMatch[1] !== "i" ? authorMatch[1] : "";

    // 1순위: MAIN world GraphQL 캐시 + 해당 <article> 의 React Fiber 직접 탐색!
    const hooked = await lookupFromPageHook("x", info.id, article);
    if (hooked && Array.isArray(hooked.media) && hooked.media.length > 0) {
      return {
        platform: "x",
        source_url: info.url,
        source_id: info.id,
        author: hooked.author || urlAuthor,
        title: hooked.title || entry.title || "",
        media: hooked.media,
      };
    }

    const author = urlAuthor;
    const title = extractXArticleText(article) || entry.title || "";
    const vidEl = article?.querySelector("video") || null;
    const hasVideo = entry.isVideo || Boolean(vidEl);
    const thumbImg = article?.querySelector(
      'img[src*="pbs.twimg.com/amplify_video_thumb/"], img[src*="pbs.twimg.com/ext_tw_video_thumb/"], img[src*="pbs.twimg.com/tweet_video_thumb/"]'
    );
    const posterRaw = (vidEl && vidEl.poster) || thumbImg?.src || entry.thumb || "";
    const videoMediaId = extractXVideoMediaId(posterRaw);
    const posterUrl = posterRaw && posterRaw.includes("pbs.twimg.com/") ? Shared.upgradeXImageUrl(posterRaw) : null;

    const media = [];
    if (!hasVideo && article) {
      const seen = new Set();
      for (const img of article.querySelectorAll(
        'img[src*="pbs.twimg.com/media/"], img[src*="pbs.twimg.com/card_img/"]'
      )) {
        const orig = Shared.upgradeXImageUrl(img.src);
        if (orig && !seen.has(orig)) {
          seen.add(orig);
          media.push({
            kind: "photo",
            url: orig,
            fallback_urls: [img.src],
            hls_url: null,
            poster_url: null,
          });
        }
      }
    }

    return {
      platform: "x",
      source_url: info.url,
      source_id: info.id,
      author,
      title,
      expect_video: hasVideo,
      video_media_id: videoMediaId,
      poster_url: posterUrl,
      is_detail_page: Shared.extractTweetIdFromUrl(location.href) === info.id,
      media,
    };
  }

  async function buildPinterestPayload(entry) {
    const rawId = entry.sourceId || "";
    const isRealPinId = /^\d{6,24}$/.test(rawId);
    const pinUrl =
      entry.url && entry.url.includes("/pin/")
        ? entry.url
        : isRealPinId
        ? `${location.origin}/pin/${rawId}/`
        : location.href;

    const probeEl = entry.element?.isConnected ? entry.element : null;
    let resolved = isRealPinId ? await lookupFromPageHook("pinterest", rawId, probeEl) : null;
    // page-hook(Main world) 응답은 이미 onWindowMessage 에서 sanitize 되었으나,
    // 같은 페이지 출처의 API 응답도 한 번 더 정규화한다.
    if (resolved) {
      resolved = {
        ...resolved,
        media: Shared.sanitizeHookedMedia(resolved.media),
      };
    }

    const hasVideoInResolved = resolved?.media?.some((m) => m.kind !== "photo");
    if (isRealPinId && (!resolved || (entry.isVideo && !hasVideoInResolved))) {
      const apiPin = await fetchPinterestPinApi(rawId);
      if (apiPin && apiPin.media?.length > 0) {
        resolved = { ...apiPin, media: Shared.sanitizeHookedMedia(apiPin.media) };
      }
    }

    if (resolved && Array.isArray(resolved.media) && resolved.media.length > 0) {
      return {
        platform: "pinterest",
        source_url: pinUrl,
        source_id: rawId,
        author: resolved.author || "",
        title: resolved.title || entry.title || "",
        media: resolved.media,
      };
    }

    const media = [];
    if (!entry.isVideo && entry.directImgUrl && !Shared.isJunkPinImageUrl(entry.directImgUrl)) {
      const origUrl = Shared.upgradePinterestImageUrl(entry.directImgUrl);
      if (origUrl) {
        media.push({
          kind: "photo",
          url: origUrl,
          fallback_urls: [entry.directImgUrl],
          hls_url: null,
          poster_url: null,
        });
      }
    }

    return {
      platform: "pinterest",
      source_url: pinUrl,
      source_id: rawId,
      author: "",
      title: entry.title || "",
      expect_video: Boolean(entry.isVideo),
      is_detail_page: Shared.extractPinIdFromUrl(location.href) === rawId,
      needs_bg_tab: Boolean(isRealPinId && media.length === 0 && entry.isVideo),
      media,
    };
  }

  function syncXQuickButtonStates() {
    if (platform !== "x") return;
    for (const btn of document.querySelectorAll(".rc4-quick-btn[data-rc-id]")) {
      if (btn.dataset.rcState === "saving") continue;
      const id = btn.dataset.rcId;
      if (savedSet.has(id)) {
        btn.dataset.rcState = "saved";
        btn.textContent = "✓ 저장됨";
      } else if (btn.dataset.rcState === "saved") {
        btn.dataset.rcState = "idle";
        btn.textContent = "+ X(미분류)";
      }
    }
  }

  // --- 저장 여부 일괄 확인 ---
  function queueSavedCheck(id) {
    if (!id || !/^\d{6,24}$/.test(id) || checkedSet.has(id)) return;
    checkedSet.add(id);
    pendingCheckIds.add(id);
    if (checkTimer) return;
    checkTimer = setTimeout(async () => {
      checkTimer = null;
      const ids = Array.from(pendingCheckIds);
      pendingCheckIds.clear();
      if (ids.length === 0) return;
      const res = await sendBg({ type: "CHECK_SAVED", platform, ids });
      if (res?.ok && Array.isArray(res.data?.saved_ids)) {
        const nowSaved = new Set(res.data.saved_ids);
        for (const idItem of ids) {
          if (nowSaved.has(idItem)) savedSet.add(idItem);
          else savedSet.delete(idItem);
        }
        syncXQuickButtonStates();
        if (pickerActive) syncOverlayBoxes();
      }
    }, 180);
  }

  // --- 토스트 알림 (`rc4-toast`, top 고정·height 자동, 절대 세로로 늘어나지 않음!) ---
  let toastEl = null;
  let toastTimer = null;

  function hideToast() {
    if (toastTimer) {
      clearTimeout(toastTimer);
      toastTimer = null;
    }
    if (toastEl) toastEl.classList.remove("rc4-show");
  }

  function showToast(kind, title, detail, actions = []) {
    if (!toastEl || !toastEl.isConnected) {
      toastEl = document.createElement("div");
      toastEl.className = "rc4-toast";
      toastEl.setAttribute("role", "status");
      toastEl.setAttribute("aria-live", "polite");
      document.documentElement.appendChild(toastEl);
    }
    if (toastTimer) {
      clearTimeout(toastTimer);
      toastTimer = null;
    }
    toastEl.textContent = "";
    toastEl.className = `rc4-toast rc4-${kind} rc4-show`;

    const head = document.createElement("div");
    head.className = "rc4-toast-head";
    const strong = document.createElement("strong");
    strong.textContent = title;
    const closeBtn = document.createElement("button");
    closeBtn.type = "button";
    closeBtn.className = "rc4-toast-close";
    closeBtn.textContent = "×";
    closeBtn.addEventListener("click", hideToast);
    head.appendChild(strong);
    head.appendChild(closeBtn);
    toastEl.appendChild(head);

    if (detail) {
      const d = document.createElement("div");
      d.className = "rc4-toast-detail";
      d.textContent = detail;
      toastEl.appendChild(d);
    }
    if (actions.length > 0) {
      const row = document.createElement("div");
      row.className = "rc4-toast-actions";
      for (const act of actions) {
        const b = document.createElement("button");
        b.type = "button";
        b.className = act.primary ? "rc4-toast-btn rc4-primary" : "rc4-toast-btn";
        b.textContent = act.label;
        b.addEventListener("click", (e) => {
          if (!e.isTrusted) return; // 합성 클릭(force 재저장 등) 차단
          act.onClick();
        });
        row.appendChild(b);
      }
      toastEl.appendChild(row);
    }
    if (kind === "saved" || kind === "duplicate") {
      toastTimer = setTimeout(hideToast, 6000);
    }
  }

  // --- 문서 좌표 영구 오버레이 레이어 (#rc4-layer) — GPU 1:1 스크롤, 0ms 반응 ---
  let overlayLayer = null;

  function ensureOverlayLayer() {
    if (overlayLayer && overlayLayer.isConnected) return overlayLayer;
    overlayLayer = document.createElement("div");
    overlayLayer.id = "rc4-layer";
    document.documentElement.appendChild(overlayLayer);
    updateLayerClipPath();
    return overlayLayer;
  }

  function updateLayerClipPath() {
    if (!overlayLayer || !pickerActive) return;
    const { headerBottom, leftRail } = measureSiteChrome();
    const docH = Math.max(
      document.documentElement.scrollHeight,
      document.body?.scrollHeight || 0,
      window.scrollY + window.innerHeight + 600
    );
    overlayLayer.style.height = `${docH}px`;
    const topInset = Math.max(0, Math.round(window.scrollY + headerBottom));
    overlayLayer.style.clipPath = `inset(${topInset}px 0px 0px ${Math.max(0, leftRail)}px)`;
  }

  async function saveInstantTarget(target, force = false) {
    if (!target || savingKeys.has(target.key)) return;
    savingKeys.add(target.key);
    selectedItems.delete(target.key);
    updateDockUI();
    updateEdgeStatus();
    refreshBoxStatesOnly();
    try {
      const payload =
        platform === "pinterest"
          ? await buildPinterestPayload(target)
          : await buildXPayload(target);
      if (!payload) {
        showToast("error", "원본 정보를 읽지 못했습니다", "잠시 후 다시 시도해 주세요");
        return;
      }
      if (force) payload.force = true;
      const res = await sendBg({ type: "SAVE_ITEM", payload });
      if (res?.ok && res.status === "saved") {
        savedSet.add(target.sourceId);
        showToast(
          "saved",
          `${platform === "pinterest" ? "핀터레스트" : "X"} 원본 저장 완료`,
          res.data?.message || res.message || "",
          [
            {
              label: "모아보기 HTML 확인",
              primary: true,
              onClick: () =>
                sendBg({
                  type: "OPEN_GALLERY",
                  section_anchor: res.data?.section_anchor || null,
                }),
            },
          ]
        );
      } else if (res?.ok && res.status === "duplicate") {
        savedSet.add(target.sourceId);
        const dupDetail =
          res.data?.duplicate_reason || res.data?.message || res.message || "이미 저장된 파일입니다";
        showToast("duplicate", "이미 저장된 래퍼런스", dupDetail, [
          {
            label: "그래도 저장",
            primary: false,
            onClick: () => {
              hideToast();
              saveInstantTarget(target, true);
            },
          },
          {
            label: "모아보기 HTML 확인",
            primary: true,
            onClick: () =>
              sendBg({
                type: "OPEN_GALLERY",
                section_anchor: res.data?.section_anchor || null,
              }),
          },
        ]);
      } else {
        showToast("error", "저장 실패", res?.message || "오류가 발생했습니다");
      }
    } finally {
      savingKeys.delete(target.key);
      updateDockUI();
      updateEdgeStatus();
      syncXQuickButtonStates();
      refreshBoxStatesOnly();
    }
  }

  function toggleSelection(key, target) {
    // 다른 항목이 백그라운드 저장 중이어도 이 항목 선택은 절대 막지 않음!
    if (savingKeys.has(key)) return;
    if (selectedItems.has(key)) {
      selectedItems.delete(key);
    } else {
      selectedItems.set(key, target);
    }
    updateDockUI();
    refreshBoxStatesOnly();
  }

  function refreshBoxStatesOnly() {
    const orderMap = new Map(Array.from(selectedItems.keys()).map((k, i) => [k, i + 1]));
    for (const [key, rec] of boxPool.entries()) {
      const isSaving = savingKeys.has(key);
      const selNum = orderMap.get(key);
      const isSaved = savedSet.has(rec.target.sourceId);
      rec.boxEl.classList.toggle("rc4-saving", isSaving);
      rec.boxEl.classList.toggle("rc4-selected", !isSaving && Boolean(selNum));
      rec.boxEl.classList.toggle("rc4-already", !isSaving && Boolean(isSaved && !selNum));
      if (isSaving) {
        rec.badgeEl.innerHTML = "<span>…</span>";
        rec.hintEl.textContent = "저장 중…";
        rec.hintEl.classList.remove("rc4-instant-btn");
      } else if (selNum) {
        rec.badgeEl.innerHTML = `<span>${selNum}</span>`;
        rec.hintEl.textContent = "✓ 선택됨";
        rec.hintEl.classList.remove("rc4-instant-btn");
      } else if (isSaved) {
        rec.badgeEl.innerHTML = SVG_CHECK;
        rec.hintEl.textContent = "이미 저장됨";
        rec.hintEl.classList.remove("rc4-instant-btn");
      } else {
        rec.badgeEl.innerHTML = SVG_PLUS;
        rec.hintEl.textContent = "바로 저장";
        rec.hintEl.classList.add("rc4-instant-btn");
      }
    }
  }

  function syncOverlayBoxes() {
    if (!pickerActive) return;
    measureSiteChrome(true);
    const layer = ensureOverlayLayer();
    updateLayerClipPath();
    const targets = discoverTargets();
    lastVisibleCount = targets.length;

    const activeKeys = new Set();
    for (const t of targets) {
      activeKeys.add(t.key);
      queueSavedCheck(t.sourceId);

      // 선택된 항목의 최신 DOM 참조 갱신
      if (selectedItems.has(t.key)) {
        selectedItems.set(t.key, t);
      }

      let rec = boxPool.get(t.key);
      if (!rec || !rec.boxEl.isConnected) {
        const boxEl = document.createElement("div");
        boxEl.className = "rc4-box";

        const badgeEl = document.createElement("span");
        badgeEl.className = "rc4-badge";
        badgeEl.innerHTML = SVG_PLUS;
        boxEl.appendChild(badgeEl);

        const kindEl = document.createElement("span");
        kindEl.className = "rc4-kind";
        kindEl.textContent = "영상";
        kindEl.hidden = !t.isVideo;
        boxEl.appendChild(kindEl);

        const hintEl = document.createElement("button");
        hintEl.type = "button";
        hintEl.className = "rc4-hint rc4-instant-btn";
        hintEl.textContent = "바로 저장";
        boxEl.appendChild(hintEl);

        const keyCopy = t.key;
        hintEl.addEventListener(
          "pointerdown",
          (e) => {
            if (!e.isTrusted) return; // 스크립트로 만든 합성 클릭 차단
            if (e.button !== 0 || !hintEl.classList.contains("rc4-instant-btn")) return;
            e.preventDefault();
            e.stopPropagation();
            e.stopImmediatePropagation();
            const curRec = boxPool.get(keyCopy);
            if (curRec) saveInstantTarget(curRec.target, false);
          },
          true
        );
        hintEl.addEventListener(
          "click",
          (e) => {
            e.preventDefault();
            e.stopPropagation();
            e.stopImmediatePropagation();
          },
          true
        );

        // pointerdown 즉시 처리 -> DOM 리페인트 중에도 클릭 100% 성공!
        boxEl.addEventListener(
          "pointerdown",
          (e) => {
            if (!e.isTrusted) return; // 스크립트로 만든 합성 클릭 차단
            if (e.button !== 0) return;
            if (e.target === hintEl && hintEl.classList.contains("rc4-instant-btn")) return;
            e.preventDefault();
            e.stopPropagation();
            e.stopImmediatePropagation();
            const curRec = boxPool.get(keyCopy);
            if (curRec) toggleSelection(keyCopy, curRec.target);
          },
          true
        );
        boxEl.addEventListener(
          "click",
          (e) => {
            e.preventDefault();
            e.stopPropagation();
            e.stopImmediatePropagation();
          },
          true
        );

        layer.appendChild(boxEl);
        rec = { boxEl, badgeEl, kindEl, hintEl, target: t, lastRect: null };
        boxPool.set(t.key, rec);
      } else {
        rec.target = t;
        rec.kindEl.hidden = !t.isVideo;
      }

      const r = t.docRect;
      const prev = rec.lastRect;
      if (
        !prev ||
        Math.abs(prev.left - r.left) >= 2 ||
        Math.abs(prev.top - r.top) >= 2 ||
        Math.abs(prev.width - r.width) >= 2 ||
        Math.abs(prev.height - r.height) >= 2 ||
        Math.abs((prev.clipOffsetY || 0) - (r.clipOffsetY || 0)) >= 2
      ) {
        rec.boxEl.style.transform = `translate3d(${r.left}px, ${r.top}px, 0)`;
        rec.boxEl.style.width = `${r.width}px`;
        rec.boxEl.style.height = `${r.height}px`;
        const nudge = r.clipOffsetY || 0;
        rec.badgeEl.style.transform = nudge > 0 ? `translateY(${nudge}px)` : "";
        rec.kindEl.style.transform = nudge > 0 ? `translateY(${nudge}px)` : "";
        rec.lastRect = r;
      }
    }

    // 화면 밖으로 멀어진 박스만 풀에서 제거
    for (const [key, rec] of boxPool.entries()) {
      if (!activeKeys.has(key)) {
        rec.boxEl.remove();
        boxPool.delete(key);
      }
    }

    refreshBoxStatesOnly();
    updateDockSubText();
  }

  // --- 오른쪽 상단 가로형 플로팅 독 ---
  let dockEl = null;
  let dockCountEl = null;
  let dockStatusEl = null;
  let dockSaveBtn = null;
  let dockClearBtn = null;
  let dockThumbsEl = null;

  function ensureDock() {
    if (dockEl && dockEl.isConnected) return dockEl;
    dockEl = document.createElement("div");
    dockEl.className = "rc4-dock";
    dockEl.setAttribute("role", "region");
    dockEl.innerHTML = `
      <div class="rc4-dock-left">
        <span class="rc4-dock-dot" aria-hidden="true"></span>
        <div class="rc4-dock-meta">
          <div class="rc4-dock-title">무엇을 저장할까요? <span class="rc4-dock-bucket">${
            platform === "pinterest" ? "핀터레스트 (미분류)" : "X (미분류)"
          }</span></div>
          <div class="rc4-dock-sub" id="rc4DockStatus">네모 박스를 눌러 1개 이상 선택하세요</div>
        </div>
      </div>
      <div class="rc4-dock-thumbs" id="rc4DockThumbs"></div>
      <div class="rc4-dock-actions">
        <span class="rc4-dock-count" id="rc4DockCount">0개</span>
        <button type="button" class="rc4-dock-btn" id="rc4DockClear">초기화</button>
        <button type="button" class="rc4-dock-btn rc4-primary" id="rc4DockSave" disabled>원본 저장</button>
        <button type="button" class="rc4-dock-close" id="rc4DockClose" title="선택 모드 닫기 (ESC)">×</button>
      </div>
    `;
    document.documentElement.appendChild(dockEl);

    dockCountEl = dockEl.querySelector("#rc4DockCount");
    dockStatusEl = dockEl.querySelector("#rc4DockStatus");
    dockSaveBtn = dockEl.querySelector("#rc4DockSave");
    dockClearBtn = dockEl.querySelector("#rc4DockClear");
    dockThumbsEl = dockEl.querySelector("#rc4DockThumbs");

    dockClearBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      selectedItems.clear();
      updateDockUI();
      refreshBoxStatesOnly();
    });

    dockEl.querySelector("#rc4DockClose").addEventListener("click", (e) => {
      e.stopPropagation();
      setPickerMode(false);
    });

    dockSaveBtn.addEventListener("click", (e) => {
      if (!e.isTrusted) return; // 스크립트 합성 클릭 차단
      e.stopPropagation();
      runBatchSave();
    });

    return dockEl;
  }

  function updateDockSubText() {
    if (!dockStatusEl) return;
    const count = selectedItems.size;
    const busyN = savingKeys.size;
    if (busyN > 0 && count > 0) {
      dockStatusEl.textContent = `백그라운드 ${busyN}건 저장 중 · 새로 ${count}개 선택됨 (계속 추가 가능)`;
    } else if (busyN > 0) {
      dockStatusEl.textContent = `백그라운드 ${busyN}건 저장 중… 기다리지 않고 다음 항목을 바로 고르세요`;
    } else if (count > 0) {
      dockStatusEl.textContent = `${count}개 선택됨 · Enter 또는 [원본 저장] 클릭`;
    } else if (lastVisibleCount > 0) {
      dockStatusEl.textContent = `화면에서 ${lastVisibleCount}개 감지됨 · 박스 클릭(다중) 또는 [바로 저장]`;
    } else {
      dockStatusEl.textContent = "이미지·영상이 있는 곳으로 스크롤하면 네모 박스가 뜹니다";
    }
  }

  function updateDockUI() {
    if (!dockEl) return;
    const count = selectedItems.size;
    dockCountEl.textContent = `${count}개`;
    dockSaveBtn.disabled = count === 0;
    dockClearBtn.disabled = count === 0;
    dockSaveBtn.textContent = count > 0 ? `${count}개 원본 저장` : "원본 저장";
    updateDockSubText();

    dockThumbsEl.textContent = "";
    let shown = 0;
    for (const item of selectedItems.values()) {
      if (shown >= 5) break;
      if (item.thumb) {
        const img = document.createElement("img");
        img.className = "rc4-dock-thumb";
        img.src = item.thumb;
        img.alt = "";
        dockThumbsEl.appendChild(img);
        shown++;
      }
    }
    if (count > 5) {
      const more = document.createElement("span");
      more.className = "rc4-dock-more";
      more.textContent = `+${count - 5}`;
      dockThumbsEl.appendChild(more);
    }
  }

  // --- 오른쪽 가장자리 미니 런처 (끄기 × 버튼 + 닫힌 상태 백그라운드 저장 진행 표시!) ---
  let edgeEl = null;
  let edgeLabelEl = null;
  function ensureEdgeLauncher(forceShow = false) {
    if ((!forceShow && launcherDismissed) || (edgeEl && edgeEl.isConnected)) return;
    edgeEl = document.createElement("div");
    edgeEl.className = "rc4-edge";

    const openBtn = document.createElement("button");
    openBtn.type = "button";
    openBtn.className = "rc4-edge-open";
    openBtn.title = "RefClip 선택 모드 열기 (Alt+S)";
    openBtn.innerHTML = `<span class="rc4-edge-dot"></span><span class="rc4-edge-label">RefClip 선택</span>`;
    edgeLabelEl = openBtn.querySelector(".rc4-edge-label");
    openBtn.addEventListener("click", (e) => {
      e.preventDefault();
      e.stopPropagation();
      setPickerMode(true);
    });

    const hideBtn = document.createElement("button");
    hideBtn.type = "button";
    hideBtn.className = "rc4-edge-hide";
    hideBtn.title = "이 버튼 숨기기 (툴바 아이콘 또는 Alt+S 로 언제든 다시 열 수 있어요)";
    hideBtn.setAttribute("aria-label", "RefClip 선택 버튼 숨기기");
    hideBtn.textContent = "×";
    hideBtn.addEventListener("click", (e) => {
      e.preventDefault();
      e.stopPropagation();
      launcherDismissed = true;
      edgeEl.remove();
      edgeEl = null;
      edgeLabelEl = null;
    });

    edgeEl.appendChild(openBtn);
    edgeEl.appendChild(hideBtn);
    document.documentElement.appendChild(edgeEl);
  }

  function updateEdgeStatus() {
    const busyN = savingKeys.size;
    if (!pickerActive && busyN > 0) {
      ensureEdgeLauncher(true);
      if (edgeEl) {
        edgeEl.classList.remove("rc4-hidden");
        edgeEl.classList.add("rc4-busy");
        if (edgeLabelEl) edgeLabelEl.textContent = `저장 중 ${busyN}건…`;
      }
      return;
    }
    if (edgeEl && edgeEl.isConnected) {
      edgeEl.classList.remove("rc4-busy");
      if (edgeLabelEl) edgeLabelEl.textContent = "RefClip 선택";
      if (launcherDismissed && busyN === 0) {
        edgeEl.remove();
        edgeEl = null;
        edgeLabelEl = null;
      } else {
        edgeEl.classList.toggle("rc4-hidden", pickerActive);
      }
    }
  }

  function setPickerMode(on) {
    pickerActive = Boolean(on);
    document.documentElement.classList.toggle("rc4-picker-on", pickerActive);
    updateEdgeStatus();
    if (pickerActive) {
      // 선택 모드를 다시 열 때마다 디스크 실재 여부를 최신화(삭제·타탭 저장 반영)
      checkedSet.clear();
      ensureDock();
      ensureOverlayLayer();
      dockEl.classList.add("rc4-show");
      updateDockUI();
      syncOverlayBoxes();
    } else {
      if (dockEl) dockEl.classList.remove("rc4-show");
      for (const rec of boxPool.values()) rec.boxEl.remove();
      boxPool.clear();
      if (overlayLayer) overlayLayer.textContent = "";
      selectedItems.clear();
    }
  }

  async function runBatchSave() {
    if (selectedItems.size === 0) return;

    // 현재 선택만 스냅샷 떠서 즉시 비우고 백그라운드로 보냄 -> 다른 항목 바로 선택 가능!
    const entries = Array.from(selectedItems.values());
    const keys = entries.map((e) => e.key);
    selectedItems.clear();
    for (const k of keys) savingKeys.add(k);
    updateDockUI();
    updateEdgeStatus();
    refreshBoxStatesOnly();

    try {
      const payloads = [];
      for (let i = 0; i < entries.length; i++) {
        const p =
          platform === "pinterest"
            ? await buildPinterestPayload(entries[i])
            : await buildXPayload(entries[i]);
        if (p) payloads.push(p);
      }

      if (payloads.length === 0) {
        showToast("error", "원본 정보를 읽지 못했습니다", "항목을 다시 선택해 주세요");
        return;
      }

      const res = await sendBg({ type: "SAVE_BATCH", items: payloads });
      const d = res?.data || {};
      if (Array.isArray(d.results)) {
        for (let i = 0; i < d.results.length; i++) {
          const r = d.results[i];
          const sid = r?.data?.source_id || payloads[i]?.source_id;
          if (sid && (r?.status === "saved" || r?.status === "duplicate")) {
            savedSet.add(sid);
          }
        }
      }

      if (d.saved > 0) {
        const parts = [];
        if (d.images > 0) parts.push(`이미지 ${d.images}장`);
        if (d.videos > 0) parts.push(`영상 ${d.videos}개`);
        if (d.duplicates > 0) parts.push(`중복 건너뜀 ${d.duplicates}건`);
        if (d.errors > 0) parts.push(`실패 ${d.errors}건`);
        const detail = [`${d.section} → ${parts.join(" · ")}`, d.gallery_summary]
          .filter(Boolean)
          .join("\n");
        showToast("saved", `${d.saved}건 원본 저장 완료`, detail, [
          {
            label: "모아보기 HTML 확인",
            primary: true,
            onClick: () =>
              sendBg({ type: "OPEN_GALLERY", section_anchor: d.section_anchor || null }),
          },
        ]);
      } else if (d.duplicates > 0 && d.errors === 0) {
        const firstReason =
          d.results?.find((r) => r?.status === "duplicate")?.data?.duplicate_reason ||
          "중복 파일이라 건너뛰었습니다";
        const firstEntry = entries[0];
        showToast("duplicate", `선택한 ${d.duplicates}건 모두 이미 저장됨`, firstReason, [
          ...(entries.length === 1 && firstEntry
            ? [
                {
                  label: "그래도 저장",
                  primary: false,
                  onClick: () => {
                    hideToast();
                    saveInstantTarget(firstEntry, true);
                  },
                },
              ]
            : []),
          {
            label: "모아보기 HTML 확인",
            primary: true,
            onClick: () =>
              sendBg({ type: "OPEN_GALLERY", section_anchor: d.section_anchor || null }),
          },
        ]);
      } else {
        const firstErr =
          d.results?.find((r) => !r?.ok)?.message || res?.message || "알 수 없는 오류";
        showToast("error", "저장 실패", firstErr);
      }
    } finally {
      for (const k of keys) savingKeys.delete(k);
      updateDockUI();
      updateEdgeStatus();
      syncXQuickButtonStates();
      refreshBoxStatesOnly();
    }
  }

  // X 액션바 단건 버튼
  function wireXQuickButtons() {
    if (platform !== "x") return;
    for (const article of document.querySelectorAll("article")) {
      if (article.dataset.rc4ActionWired === "1") continue;
      const hasMedia = Array.from(article.querySelectorAll(X_MEDIA_SELECTOR)).some(
        (m) => !(m.tagName === "IMG" && (m.src || "").includes("profile_images/"))
      );
      if (!hasMedia) continue;
      const info = getTweetInfo(article);
      const bar = article.querySelector('[role="group"]:last-of-type');
      if (!info || !bar) continue;

      article.dataset.rc4ActionWired = "1";
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "rc4-quick-btn";
      btn.dataset.rcId = info.id;
      btn.dataset.rcState = savedSet.has(info.id) ? "saved" : "idle";
      btn.textContent = savedSet.has(info.id) ? "✓ 저장됨" : "+ X(미분류)";
      btn.addEventListener("click", async (e) => {
        if (!e.isTrusted) return; // 스크립트 합성 클릭 차단
        e.preventDefault();
        e.stopPropagation();
        if (btn.dataset.rcState === "saving") return;
        const doSave = async (force = false) => {
          btn.dataset.rcState = "saving";
          btn.textContent = "저장 중…";
          const payload = await buildXPayload({
            sourceId: info.id,
            url: info.url,
            element: article,
            isVideo: Boolean(article.querySelector("video")),
            title: extractXArticleText(article),
          });
          if (payload && force) payload.force = true;
          const res = await sendBg({ type: "SAVE_ITEM", payload });
          if (res?.ok && res.status === "saved") {
            savedSet.add(info.id);
            btn.dataset.rcState = "saved";
            btn.textContent = "✓ 저장됨";
            showToast("saved", "X (미분류) 저장 완료", res.data?.message || res.message || "", [
              {
                label: "모아보기 HTML 확인",
                primary: true,
                onClick: () =>
                  sendBg({
                    type: "OPEN_GALLERY",
                    section_anchor: res.data?.section_anchor || null,
                  }),
              },
            ]);
          } else if (res?.ok && res.status === "duplicate") {
            savedSet.add(info.id);
            btn.dataset.rcState = "saved";
            btn.textContent = "✓ 저장됨";
            showToast(
              "duplicate",
              "이미 저장된 트윗",
              res.data?.duplicate_reason || res.data?.message || res.message || "",
              [
                {
                  label: "그래도 저장",
                  primary: false,
                  onClick: () => {
                    hideToast();
                    doSave(true);
                  },
                },
                {
                  label: "모아보기 HTML 확인",
                  primary: true,
                  onClick: () =>
                    sendBg({
                      type: "OPEN_GALLERY",
                      section_anchor: res.data?.section_anchor || null,
                    }),
                },
              ]
            );
          } else {
            btn.dataset.rcState = "error";
            btn.textContent = "재시도";
            showToast("error", "저장 실패", res?.message || "오류가 발생했습니다");
          }
        };
        doSave(false);
      });
      bar.appendChild(btn);
      queueSavedCheck(info.id);
    }
  }

  // 스로틀된 동기화 (스크롤 중에는 문서 좌표라 GPU가 이미 완벽 추적 -> 120ms 주기로 신규/이탈 카드만 동기화!)
  let syncTimer = 0;
  let clipRaf = 0;
  function scheduleSync(delayMs = 90) {
    if (!pickerActive || syncTimer) return;
    syncTimer = setTimeout(() => {
      syncTimer = 0;
      syncOverlayBoxes();
    }, delayMs);
  }

  function onScroll() {
    if (!pickerActive) return;
    if (!clipRaf) {
      clipRaf = requestAnimationFrame(() => {
        clipRaf = 0;
        updateLayerClipPath();
      });
    }
    scheduleSync(85);
  }
  function onResize() {
    cachedChromeMetrics.ts = 0;
    scheduleSync(50);
  }
  function onKeydown(e) {
    if (!pickerActive) return;
    if (!e.isTrusted) return; // 스크립트로 만든 합성 키 입력 차단
    if (e.key === "Escape") {
      setPickerMode(false);
    } else if (e.key === "Enter" && selectedItems.size > 0) {
      e.preventDefault();
      runBatchSave();
    }
  }

  function onMediaLoad() {
    if (pickerActive) scheduleSync(60);
  }

  ensureEdgeLauncher();
  wireXQuickButtons();

  window.addEventListener("scroll", onScroll, { passive: true, capture: true });
  window.addEventListener("resize", onResize, { passive: true });
  document.addEventListener("keydown", onKeydown);
  document.addEventListener("load", onMediaLoad, true);

  // 핀터레스트 Masonry 의 style="transform" 재배치 및 X SPA 경로 이동 자동 동기화
  const layoutHeartbeat = setInterval(() => {
    if (location.href !== lastUrlHref) {
      lastUrlHref = location.href;
      cachedChromeMetrics.ts = 0;
      if (pickerActive) syncOverlayBoxes();
      return;
    }
    if (pickerActive) syncOverlayBoxes();
  }, 420);

  const observer = new MutationObserver(() => {
    wireXQuickButtons();
    if (pickerActive) scheduleSync(120);
  });
  observer.observe(document.documentElement, { childList: true, subtree: true });

  function onRuntimeMsg(msg, _sender, sendResponse) {
    if (msg?.type === "REFCLIP_TOGGLE_PICKER") {
      setPickerMode(msg.forceOn ? true : !pickerActive);
      sendResponse({ ok: true, v: 44, active: pickerActive, visibleCount: lastVisibleCount });
      return true;
    }
    if (msg?.type === "REFCLIP_BATCH_PROGRESS") {
      if (dockStatusEl) {
        dockStatusEl.textContent = `원본 저장 진행 중… (${msg.done} / ${msg.total} · 완료 ${msg.saved})`;
      }
      sendResponse({ ok: true });
      return false;
    }
    if (msg?.type === "REFCLIP_EXTRACT_DETAIL") {
      (async () => {
        if (platform === "pinterest") {
          const targets = discoverTargets();
          const best = targets.sort((a, b) => b.area - a.area)[0];
          return buildPinterestPayload(
            best || {
              sourceId: msg.sourceId || Shared.extractPinIdFromUrl(location.href) || "",
              url: location.href,
              isVideo: Boolean(document.querySelector("video")),
            }
          );
        }
        const art = document.querySelector("article");
        return buildXPayload({
          sourceId: msg.sourceId || Shared.extractTweetIdFromUrl(location.href) || "",
          url: location.href,
          element: art,
          isVideo: Boolean(art?.querySelector("video")),
        });
      })()
        .then((res) => sendResponse(res))
        .catch(() => sendResponse(null));
      return true;
    }
  }
  chrome.runtime.onMessage.addListener(onRuntimeMsg);

  window.__REFCLIP_V4_CLEANUP__ = () => {
    clearInterval(layoutHeartbeat);
    if (syncTimer) {
      clearTimeout(syncTimer);
      syncTimer = 0;
    }
    if (clipRaf) {
      cancelAnimationFrame(clipRaf);
      clipRaf = 0;
    }
    if (checkTimer) {
      clearTimeout(checkTimer);
      checkTimer = null;
    }
    if (toastTimer) {
      clearTimeout(toastTimer);
      toastTimer = null;
    }
    for (const [, waiter] of hookWaiters.entries()) {
      clearTimeout(waiter.timer);
      waiter.resolve(null);
    }
    hookWaiters.clear();
    observer.disconnect();
    window.removeEventListener("message", onWindowMessage);
    window.removeEventListener("scroll", onScroll, true);
    window.removeEventListener("resize", onResize);
    document.removeEventListener("keydown", onKeydown);
    document.removeEventListener("load", onMediaLoad, true);
    chrome.runtime.onMessage.removeListener(onRuntimeMsg);
  };
})();
