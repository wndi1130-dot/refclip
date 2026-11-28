/**
 * RefClip MV3 Background Service Worker (v3).
 *
 * - `chrome.scripting` 자동 주입: 이미 열려 있던 X·핀터레스트 탭에서도 F5 없이 즉시 네모 박스 선택 모드 실행!
 * - Rust Native Messaging Host (`com.refclip.host`) 포트 관리 및 req_id 멀티플렉싱
 * - 다중 일괄 저장(`SAVE_BATCH`): 최대 3건 병렬 원본 확보 + 마지막에 `rebuild_gallery` 1회 실행
 * - 고화질 스트림 우선 스니핑(1080p/720p MP4 > 마스터 m3u8 > 360w) + 백그라운드 탭 폴백
 * - `OPEN_GALLERY`: 이미 열린 `00_모아보기.html` 탭이 있으면 해당 구역으로 이동+새로고침, 없으면 새 탭 열기
 */

const HOST_NAME = "com.refclip.host";
const DEFAULT_SECTIONS = {
  x: "22_X(미분류)",
  pinterest: "23_핀터레스트(미분류)",
};

let nativePort = null;
let reqSeq = 1;
const pending = new Map();
const sniffedStreams = new Map(); // tabId -> [{ url, ts }]

function isCmafInitSegment(url) {
  const u = String(url || "");
  return /(?:\/(?:vid|aud)\/[^/]+\/0\/0\/|\.m4s(?:[?#]|$))/i.test(u);
}

function extractXVideoMediaId(url) {
  const m = String(url || "").match(
    /(?:amplify_video|ext_tw_video|tweet_video)(?:_thumb)?\/(\d{6,24})\//i
  );
  return m ? m[1] : "";
}

function recordStream(tabId, url) {
  if (tabId < 0 || !url || isCmafInitSegment(url)) return;
  let list = sniffedStreams.get(tabId);
  if (!list) {
    list = [];
    sniffedStreams.set(tabId, list);
  }
  const clean = url.split("#")[0];
  const idx = list.findIndex((x) => x.url === clean);
  if (idx >= 0) list.splice(idx, 1);
  list.unshift({ url: clean, mediaId: extractXVideoMediaId(clean), ts: Date.now() });
  if (list.length > 48) list.length = 48;
}

function rankStreamUrl(url) {
  const u = String(url || "");
  if (isCmafInitSegment(u)) return -1;
  if (u.includes(".mp4")) {
    if (u.includes("1080") || u.includes("1600") || u.includes("1920")) return 100;
    if (u.includes("720")) return 90;
    if (u.includes("expMp4")) return 85;
    return 75;
  }
  if (u.includes(".m3u8")) {
    const isVariant =
      /\/(?:avc1|av01|mp4a)\//i.test(u) || u.includes("_360") || u.includes("_480");
    if (!isVariant) return 65; // 마스터 플레이리스트(최고 화질 + 오디오 트랙 포함!)
    if (u.includes("1080") || u.includes("1600") || u.includes("1920")) return 58;
    if (u.includes("720")) return 52;
    if (u.includes("_480")) return 30;
    return 15;
  }
  return 0;
}

function pickBestSniffedStreams(tabId, hostFilter, maxAgeMs = 45_000, requiredMediaId = "") {
  const now = Date.now();
  const list = (sniffedStreams.get(tabId) || [])
    .filter((s) => {
      if (now - s.ts >= maxAgeMs || !s.url.includes(hostFilter)) return false;
      if (isCmafInitSegment(s.url)) return false;
      if (requiredMediaId && s.mediaId !== requiredMediaId) return false;
      return true;
    })
    .sort((a, b) => rankStreamUrl(b.url) - rankStreamUrl(a.url));
  const mp4 = list.find((s) => s.url.includes(".mp4"))?.url || "";
  const hls = list.find((s) => s.url.includes(".m3u8"))?.url || null;
  return { mp4, hls };
}

if (chrome.webRequest?.onBeforeRequest) {
  chrome.webRequest.onBeforeRequest.addListener(
    (details) => {
      if (details.tabId < 0) return;
      const u = details.url || "";
      if (
        (u.includes("pinimg.com/videos/") || u.includes("video.twimg.com/")) &&
        (u.includes(".mp4") || u.includes(".m3u8"))
      ) {
        recordStream(details.tabId, u);
      }
    },
    { urls: ["https://*.pinimg.com/*", "https://video.twimg.com/*"] }
  );
}

chrome.tabs.onRemoved.addListener((tabId) => {
  sniffedStreams.delete(tabId);
});

function ensurePort() {
  if (nativePort) return nativePort;
  nativePort = chrome.runtime.connectNative(HOST_NAME);

  nativePort.onMessage.addListener((msg) => {
    const id = msg?.req_id;
    const entry = pending.get(id);
    if (entry) {
      clearTimeout(entry.timer);
      pending.delete(id);
      entry.resolve(msg);
    }
  });

  nativePort.onDisconnect.addListener(() => {
    const errMsg =
      chrome.runtime.lastError?.message ||
      "RefClip Native Host 연결이 끊어졌습니다. install.ps1 실행 여부를 확인해 주세요.";
    nativePort = null;
    for (const [id, entry] of pending.entries()) {
      clearTimeout(entry.timer);
      entry.reject(new Error(errMsg));
      pending.delete(id);
    }
  });

  return nativePort;
}

const IDEMPOTENT_ACTIONS = new Set([
  "ping",
  "check_saved",
  "list_sections",
  "recent_saves",
  "list_unclassified",
  "open_gallery",
  "rebuild_gallery",
]);

function sendNativeOnce(payload, timeoutMs = 180_000) {
  return new Promise((resolve, reject) => {
    let port;
    try {
      port = ensurePort();
    } catch (e) {
      reject(new Error(`Native Host 연결 실패: ${e.message}`));
      return;
    }
    const req_id = `r${Date.now()}_${reqSeq++}`;
    const timer = setTimeout(() => {
      pending.delete(req_id);
      reject(new Error("저장 작업 시간이 초과되었습니다"));
    }, timeoutMs);

    pending.set(req_id, { resolve, reject, timer });
    try {
      port.postMessage({ ...payload, req_id });
    } catch (e) {
      clearTimeout(timer);
      pending.delete(req_id);
      nativePort = null;
      reject(new Error(`메시지 전송 실패: ${e.message}`));
    }
  });
}

async function sendNative(payload, timeoutMs = 180_000) {
  try {
    return await sendNativeOnce(payload, timeoutMs);
  } catch (err) {
    const msg = String(err?.message || err);
    const isTimeout = msg.includes("시간이 초과");
    if (!isTimeout && IDEMPOTENT_ACTIONS.has(payload?.action)) {
      nativePort = null;
      await new Promise((r) => setTimeout(r, 120));
      return sendNativeOnce(payload, timeoutMs);
    }
    throw err;
  }
}

function sectionForPlatform(platform) {
  return platform === "pinterest" ? DEFAULT_SECTIONS.pinterest : DEFAULT_SECTIONS.x;
}

function isSupportedTabUrl(url) {
  return /https?:\/\/(?:[^/]*pinterest\.[^/]+|(?:www\.|mobile\.)?(?:x\.com|twitter\.com))\//i.test(
    url || ""
  );
}

/**
 * 이미 열려 있던 탭에 content script 가 없거나 이전 버전이면 즉시 주입한다 (F5 불필요).
 */
async function ensureContentScripts(tabId) {
  await chrome.scripting.insertCSS({ target: { tabId }, files: ["src/content.css"] });
  await chrome.scripting.executeScript({
    target: { tabId },
    world: "MAIN",
    files: ["src/page-hook.js"],
  });
  await chrome.scripting.executeScript({
    target: { tabId },
    files: ["src/shared.js", "src/content.js"],
  });
}

async function triggerPickerOnTab(tab) {
  if (!tab?.id) return { ok: false, message: "활성 탭을 찾을 수 없습니다" };
  if (!isSupportedTabUrl(tab.url)) {
    return { ok: false, message: "X(트위터) 또는 핀터레스트 탭에서 실행해 주세요" };
  }
  try {
    const resp = await chrome.tabs.sendMessage(tab.id, {
      type: "REFCLIP_TOGGLE_PICKER",
      forceOn: true,
    });
    if (resp?.ok && resp?.v === 44) return resp;
  } catch {
    // 기존에 열려 있던 탭이거나 확장 새로고침 직후 -> 자동 주입!
  }
  try {
    await ensureContentScripts(tab.id);
    const resp2 = await chrome.tabs.sendMessage(tab.id, {
      type: "REFCLIP_TOGGLE_PICKER",
      forceOn: true,
    });
    return resp2 || { ok: true };
  } catch (e) {
    return {
      ok: false,
      message: `선택 모드 주입 실패: ${e?.message || e}. 탭을 한 번 새로고침(F5)해 주세요.`,
    };
  }
}

async function extractViaBackgroundTab(platform, sourceUrl, sourceId) {
  const url =
    sourceUrl ||
    (platform === "pinterest"
      ? `https://www.pinterest.com/pin/${sourceId}/`
      : `https://x.com/i/web/status/${sourceId}`);
  let bgTab = null;
  try {
    bgTab = await chrome.tabs.create({ url, active: false });
    const tabId = bgTab.id;

    await new Promise((resolve) => {
      let done = false;
      const finish = () => {
        if (done) return;
        done = true;
        chrome.tabs.onUpdated.removeListener(onUpdated);
        clearTimeout(timer);
        resolve();
      };
      const onUpdated = (id, info) => {
        if (id === tabId && info.status === "complete") {
          setTimeout(finish, 1100);
        }
      };
      chrome.tabs.onUpdated.addListener(onUpdated);
      const timer = setTimeout(finish, 9500);
    });

    let extracted = null;
    for (let attempt = 0; attempt < 3; attempt++) {
      try {
        extracted = await chrome.tabs.sendMessage(tabId, {
          type: "REFCLIP_EXTRACT_DETAIL",
          platform,
          sourceId,
        });
        if (extracted && Array.isArray(extracted.media) && extracted.media.length > 0) {
          break;
        }
      } catch {
        // content script 가 아직 붙지 않았으면 즉시 주입 후 재시도
        if (attempt === 0) {
          await ensureContentScripts(tabId).catch(() => {});
        }
      }
      if (attempt < 2) {
        await new Promise((r) => setTimeout(r, 800));
      }
    }

    const filter = platform === "pinterest" ? "pinimg.com/videos/" : "video.twimg.com/";
    const mediaId = extracted?.video_media_id || "";
    const { mp4, hls } =
      pickBestSniffedStreams(tabId, filter, 30_000, mediaId).mp4 ||
      pickBestSniffedStreams(tabId, filter, 30_000, mediaId).hls
        ? pickBestSniffedStreams(tabId, filter, 30_000, mediaId)
        : pickBestSniffedStreams(tabId, filter, 30_000, "");
    if (extracted && (mp4 || hls) && !extracted.media?.some((m) => m.kind !== "photo")) {
      const poster = extracted.poster_url || extracted.media?.[0]?.url || null;
      extracted.media = [
        {
          kind: "video",
          url: mp4,
          fallback_urls: [],
          hls_url: hls,
          poster_url: poster,
        },
      ];
    }
    return extracted;
  } catch {
    return null;
  } finally {
    if (bgTab?.id != null) {
      chrome.tabs.remove(bgTab.id).catch(() => {});
    }
  }
}

async function saveSingleItem(rawPayload, senderTabId, rebuildHtml = true) {
  const payload = { ...rawPayload };
  payload.section = sectionForPlatform(payload.platform);
  payload.rebuild_html = rebuildHtml;

  const videoMediaId = payload.video_media_id || "";
  const posterHint = payload.poster_url || null;
  if (
    payload.expect_video &&
    (!payload.media || payload.media.every((m) => m.kind === "photo")) &&
    senderTabId != null
  ) {
    // X 홈 피드에서는 여러 영상이 자동재생되므로 정확한 video_media_id 일치 시에만 스니핑 스트림 부착!
    // (미일치 시 Rust host 의 syndication/fxtwitter 또는 단건 백그라운드 탭 폴백이 정확한 영상을 확보)
    if (payload.platform === "x" && videoMediaId) {
      const { mp4, hls } = pickBestSniffedStreams(
        senderTabId,
        "video.twimg.com/",
        60_000,
        videoMediaId
      );
      if (mp4 || hls) {
        payload.media = [
          {
            kind: "video",
            url: mp4,
            fallback_urls: [],
            hls_url: hls,
            poster_url: posterHint || payload.media?.[0]?.url || null,
          },
        ];
      }
    } else if (payload.platform === "pinterest" && payload.is_detail_page) {
      const { mp4, hls } = pickBestSniffedStreams(senderTabId, "pinimg.com/videos/", 30_000, "");
      if (mp4 || hls) {
        payload.media = [
          {
            kind: "video",
            url: mp4,
            fallback_urls: [],
            hls_url: hls,
            poster_url: posterHint || payload.media?.[0]?.url || null,
          },
        ];
      }
    }
  }

  const needsBgTab = Boolean(payload.needs_bg_tab);
  delete payload.expect_video;
  delete payload.needs_bg_tab;
  delete payload.video_media_id;
  delete payload.poster_url;
  delete payload.is_detail_page;

  let res = null;
  if (!needsBgTab) {
    res = await sendNative({ action: "save_item", ...payload }, 240_000);
    if (res?.ok) return res;
  }

  if (payload.source_id || payload.source_url) {
    const bgExtracted = await extractViaBackgroundTab(
      payload.platform,
      payload.source_url,
      payload.source_id
    );
    if (bgExtracted && Array.isArray(bgExtracted.media) && bgExtracted.media.length > 0) {
      const enriched = {
        ...payload,
        author: bgExtracted.author || payload.author || "",
        title: bgExtracted.title || payload.title || "",
        media: bgExtracted.media,
      };
      return sendNative({ action: "save_item", ...enriched }, 240_000);
    }
  }

  if (!res) {
    res = await sendNative({ action: "save_item", ...payload }, 240_000);
  }
  return res;
}

async function openGalleryTab(sectionAnchor) {
  // 디바운스 대기 중인 HTML 갱신이 있으면 열기 직전에 즉시 완료해 최신 파일이 바로 보이게 함!
  if (needsRebuild && inFlightSaves === 0) {
    if (rebuildDebounceTimer) {
      clearTimeout(rebuildDebounceTimer);
      rebuildDebounceTimer = null;
    }
    needsRebuild = false;
    try {
      await sendNative({ action: "rebuild_gallery" }, 60_000);
    } catch {
      needsRebuild = true;
    }
  }
  const res = await sendNative(
    { action: "open_gallery", section_anchor: sectionAnchor || null },
    15_000
  );
  if (!res?.ok || !res.data?.url) return res;
  const targetUrl = res.data.url;
  const basePrefix = targetUrl.split("#")[0];

  const tabs = await chrome.tabs.query({ url: `${basePrefix}*` });
  if (tabs.length > 0) {
    const tab = tabs[0];
    await chrome.tabs.update(tab.id, { url: targetUrl, active: true });
    await chrome.tabs.reload(tab.id);
    if (tab.windowId != null) {
      await chrome.windows.update(tab.windowId, { focused: true }).catch(() => {});
    }
  } else {
    await chrome.tabs.create({ url: targetUrl, active: true });
  }
  return res;
}

function createContextMenus() {
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({
      id: "refclip-start-picker",
      title: "RefClip 선택 모드 열기 (여러 개 원본 저장)",
      contexts: ["page", "image", "video", "link"],
      documentUrlPatterns: [
        "https://x.com/*",
        "https://twitter.com/*",
        "https://*.pinterest.com/*",
        "https://*.pinterest.co.kr/*",
        "https://*.pinterest.jp/*",
      ],
    });
  });
}

chrome.runtime.onInstalled.addListener(createContextMenus);
chrome.runtime.onStartup.addListener(createContextMenus);

chrome.contextMenus.onClicked.addListener((info, tab) => {
  if (info.menuItemId === "refclip-start-picker") {
    triggerPickerOnTab(tab).catch(() => {});
  }
});

chrome.commands.onCommand.addListener(async (command) => {
  if (command !== "save-current-page") return;
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  if (tab) triggerPickerOnTab(tab).catch(() => {});
});

let inFlightSaves = 0;
let needsRebuild = false;
let rebuildDebounceTimer = null;

function cancelDebouncedRebuild() {
  if (rebuildDebounceTimer) {
    clearTimeout(rebuildDebounceTimer);
    rebuildDebounceTimer = null;
  }
}

function scheduleDebouncedRebuild() {
  needsRebuild = true;
  cancelDebouncedRebuild();
  rebuildDebounceTimer = setTimeout(async () => {
    rebuildDebounceTimer = null;
    if (inFlightSaves > 0) {
      scheduleDebouncedRebuild();
      return;
    }
    if (!needsRebuild) return;
    needsRebuild = false;
    try {
      await sendNative({ action: "rebuild_gallery" }, 60_000);
    } catch {
      needsRebuild = true;
    }
  }, 650);
}

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  (async () => {
    switch (msg?.type) {
      case "PING":
        return sendNative({ action: "ping" }, 10_000);
      case "LIST_UNCLASSIFIED":
        return sendNative({ action: "list_unclassified" }, 15_000);
      case "MOVE_ITEMS":
        return sendNative(
          {
            action: "move_items",
            items: Array.isArray(msg.items) ? msg.items : [],
            target_section: msg.target_section || "",
            rebuild_html: msg.rebuild_html !== false,
          },
          60_000
        );
      case "REBUILD_GALLERY":
        return sendNative({ action: "rebuild_gallery" }, 60_000);
      case "CHECK_SAVED":
        return sendNative(
          { action: "check_saved", platform: msg.platform, ids: msg.ids || [] },
          10_000
        );
      case "SAVE_ITEM": {
        // 여러 건을 연속 클릭할 때는 HTML 재생성을 마지막 1회로 병합해 중복 실행·지연 0화!
        inFlightSaves++;
        try {
          const deferHtml = inFlightSaves > 1 || needsRebuild;
          const res = await saveSingleItem(msg.payload || {}, sender.tab?.id, !deferHtml);
          if (res?.ok && res.status === "saved") {
            if (deferHtml || !res.data?.gallery_rebuilt) {
              scheduleDebouncedRebuild();
            } else if (inFlightSaves <= 1) {
              needsRebuild = false;
              cancelDebouncedRebuild();
            }
          }
          return res;
        } finally {
          inFlightSaves = Math.max(0, inFlightSaves - 1);
          if (inFlightSaves === 0 && needsRebuild && !rebuildDebounceTimer) {
            scheduleDebouncedRebuild();
          }
        }
      }
      case "SAVE_BATCH": {
        const items = Array.isArray(msg.items) ? msg.items : [];
        if (items.length === 0) {
          return { ok: false, status: "error", message: "선택된 항목이 없습니다" };
        }
        inFlightSaves++;
        try {
          const tabId = sender.tab?.id;
          const results = new Array(items.length);
          let doneCount = 0;
          let savedCount = 0;
          let dupCount = 0;
          let errCount = 0;
          let totalImages = 0;
          let totalVideos = 0;
          let cursor = 0;

          const notifyProgress = () => {
            if (tabId == null) return;
            chrome.tabs
              .sendMessage(tabId, {
                type: "REFCLIP_BATCH_PROGRESS",
                done: doneCount,
                total: items.length,
                saved: savedCount,
                duplicates: dupCount,
                errors: errCount,
              })
              .catch(() => {});
          };

          const concurrency = Math.min(3, items.length);
          const workers = Array.from({ length: concurrency }, async () => {
            while (true) {
              const idx = cursor++;
              if (idx >= items.length) break;
              try {
                const r = await saveSingleItem(items[idx], tabId, false);
                results[idx] = r;
                if (r?.ok && r.status === "saved") {
                  savedCount++;
                  totalImages += Number(r.data?.image_count || 0);
                  totalVideos += Number(r.data?.video_count || 0);
                } else if (r?.ok && r.status === "duplicate") {
                  dupCount++;
                } else {
                  errCount++;
                }
              } catch (e) {
                errCount++;
                results[idx] = { ok: false, status: "error", message: e?.message || String(e) };
              }
              doneCount++;
              notifyProgress();
            }
          });

          await Promise.all(workers);

          let gallerySummary = null;
          if (savedCount > 0) {
            const rb = await sendNative({ action: "rebuild_gallery" }, 60_000);
            gallerySummary = rb?.data?.gallery_summary || null;
            if (rb?.ok && inFlightSaves <= 1) {
              needsRebuild = false;
              cancelDebouncedRebuild();
            }
          }

          const targetSection = sectionForPlatform(items[0].platform);
          const secRes = await sendNative({ action: "list_sections" }, 10_000).catch(() => null);
          const secObj = secRes?.data?.sections?.find((s) => s.dir === targetSection);

          return {
            ok: savedCount > 0 || (dupCount > 0 && errCount === 0),
            status:
              savedCount > 0 ? "saved" : dupCount > 0 && errCount === 0 ? "duplicate" : "error",
            data: {
              total: items.length,
              saved: savedCount,
              duplicates: dupCount,
              errors: errCount,
              images: totalImages,
              videos: totalVideos,
              section: targetSection,
              section_anchor: secObj?.anchor || "",
              gallery_summary: gallerySummary,
              results,
            },
          };
        } finally {
          inFlightSaves = Math.max(0, inFlightSaves - 1);
        }
      }
      case "RECENT_SAVES":
        return sendNative({ action: "recent_saves", limit: msg.limit || 20 }, 10_000);
      case "OPEN_GALLERY":
        return openGalleryTab(msg.section_anchor || null);
      case "START_PICKER_ACTIVE_TAB": {
        const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
        return triggerPickerOnTab(tab);
      }
      default:
        return { ok: false, message: "알 수 없는 요청" };
    }
  })()
    .then((res) => sendResponse(res))
    .catch((err) =>
      sendResponse({ ok: false, status: "error", message: err?.message || String(err) })
    );
  return true;
});
