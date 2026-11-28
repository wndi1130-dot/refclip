/**
 * RefClip MAIN-world passive interceptor (`run_at: document_start`).
 *
 * - X (Twitter): `/graphql/`·`/i/api/` 응답 캐싱 + React Fiber 직접 탐색 (`probeFiberForTweet`)
 *   → 탭을 확장 설치/새로고침 전에 열었거나 연령제한·인용글·비공개 트윗이어도 원본 미디어 확보!
 * - Pinterest: Relay/PWS/REST JSON + 초기 SSR `<script>` + React Fiber 직접 탐색
 */
(function () {
  "use strict";

  if (window.__REFCLIP_HOOK_VER__ === 41) return;
  window.__REFCLIP_HOOK_VER__ = 41;

  const MAX_CACHE = 1800;
  const cache = window.__REFCLIP_CACHE__ || (window.__REFCLIP_CACHE__ = new Map());

  function putCache(key, value) {
    if (!key || !value) return;
    if (cache.has(key)) {
      const prev = cache.get(key);
      const prevVid = prev.media?.some((m) => m.kind !== "photo");
      const newVid = value.media?.some((m) => m.kind !== "photo");
      if (prevVid && !newVid) return;
      cache.delete(key);
    }
    cache.set(key, value);
    if (cache.size > MAX_CACHE) {
      const oldest = cache.keys().next().value;
      if (oldest) cache.delete(oldest);
    }
  }

  function upgradeXImg(url) {
    if (!url || !url.includes("pbs.twimg.com/")) return url || "";
    try {
      const u = new URL(url);
      u.searchParams.set("name", "orig");
      return u.toString();
    } catch {
      return url;
    }
  }

  function isJunkPinImg(url) {
    if (!url) return true;
    const l = String(url).toLowerCase();
    return (
      !l.includes("pinimg.com/") ||
      l.includes("_rs/") ||
      l.includes("/30x30/") ||
      l.includes("/75x75/") ||
      l.includes("/140x140/") ||
      l.includes("d53b014d86a6b6761bf649a0ed813c2b")
    );
  }

  function upgradePinImg(url) {
    if (!url || !url.includes("i.pinimg.com/") || isJunkPinImg(url)) return "";
    return url.replace(
      /(https:\/\/i\.pinimg\.com\/)(?:\d+x(?:\d+)?|originals)(\/[^?#]+)/i,
      "$1originals$2"
    );
  }

  function dimFromUrl(url) {
    const m = String(url || "").match(/\/(\d{2,5})x(\d{2,5})\//);
    return m ? Math.max(+m[1] || 0, +m[2] || 0) : 0;
  }

  function pickXVideo(variants) {
    if (!Array.isArray(variants)) return { mp4: "", hls: null };
    let mp4s = variants
      .filter((v) => v && v.content_type === "video/mp4" && typeof v.url === "string")
      .map((v) => ({ url: v.url, bitrate: Number(v.bitrate) || 0, dim: dimFromUrl(v.url) }));
    if (mp4s.some((c) => c.dim <= 1920)) mp4s = mp4s.filter((c) => c.dim <= 1920);
    mp4s.sort((a, b) => b.bitrate - a.bitrate || b.dim - a.dim);
    const hls = variants.find(
      (v) =>
        v &&
        typeof v.url === "string" &&
        (String(v.content_type || "").includes("mpegURL") || v.url.includes(".m3u8"))
    );
    return { mp4: mp4s[0]?.url || "", hls: hls?.url || null };
  }

  function ingestXJson(payload) {
    const visited = new Set();
    function mediaOf(legacy, extraEntities) {
      const ext =
        legacy?.extended_entities?.media ||
        legacy?.entities?.media ||
        (Array.isArray(extraEntities) ? extraEntities : null);
      if (!Array.isArray(ext)) return [];
      const list = [];
      for (const m of ext) {
        if (!m || typeof m !== "object") continue;
        const ty = m.type || "photo";
        const thumb = m.media_url_https || "";
        if (ty === "photo") {
          if (thumb) {
            list.push({
              kind: "photo",
              url: upgradeXImg(thumb),
              fallback_urls: [thumb],
              hls_url: null,
              poster_url: null,
              width: m.original_info?.width || null,
              height: m.original_info?.height || null,
            });
          }
        } else {
          const { mp4, hls } = pickXVideo(m.video_info?.variants || []);
          if (mp4 || hls) {
            list.push({
              kind: ty === "animated_gif" ? "animated_gif" : "video",
              url: mp4,
              fallback_urls: [],
              hls_url: hls,
              poster_url: thumb ? upgradeXImg(thumb) : null,
              width: m.original_info?.width || null,
              height: m.original_info?.height || null,
            });
          }
        }
      }
      return list;
    }

    function unwrap(n) {
      if (!n || typeof n !== "object") return null;
      if (n.__typename === "TweetWithVisibilityResults" && n.tweet) return n.tweet;
      if (n.legacy && (n.rest_id || n.legacy.id_str)) return n;
      if (n.rest_id && Array.isArray(n.media_entities2)) return n;
      if (n.id_str && (n.extended_entities || n.entities)) return { rest_id: n.id_str, legacy: n };
      return null;
    }

    function authorOf(t) {
      return (
        t?.core?.user_results?.result?.legacy?.screen_name ||
        t?.core?.user_results?.result?.core?.screen_name ||
        t?.user?.screen_name ||
        ""
      );
    }

    function walk(node, depth) {
      if (!node || typeof node !== "object" || depth > 28 || visited.has(node)) return;
      visited.add(node);
      const tw = unwrap(node);
      if (tw) {
        const leg = tw.legacy || {};
        const id = String(tw.rest_id || leg.id_str || "");
        if (/^\d{15,20}$/.test(id)) {
          const author = authorOf(tw);
          const media = mediaOf(leg, tw.media_entities2);
          const q = unwrap(tw.quoted_status_result?.result || tw.quoted_status);
          if (q && (media.length === 0 || (author && authorOf(q).toLowerCase() === author.toLowerCase()))) {
            for (const qm of mediaOf(q.legacy || {}, q.media_entities2)) media.push(qm);
          }
          if (media.length > 0) {
            const title =
              tw.note_tweet?.note_tweet_results?.result?.text ||
              leg.full_text ||
              leg.text ||
              "";
            putCache("x:" + id, { source_id: id, author, title, media });
          }
        }
      }
      if (Array.isArray(node)) {
        for (let i = 0; i < node.length; i++) walk(node[i], depth + 1);
      } else {
        const keys = Object.keys(node);
        for (let i = 0; i < keys.length; i++) walk(node[keys[i]], depth + 1);
      }
    }

    walk(payload, 0);
  }

  function pickPinVideo(vList) {
    if (!vList || typeof vList !== "object") return null;
    const entries = Object.values(vList).filter((v) => v && typeof v.url === "string");
    if (!entries.length) return null;
    const mp4s = entries
      .filter((v) => v.url.includes(".mp4"))
      .sort((a, b) => (Number(b.width) || 0) - (Number(a.width) || 0));
    const hls = entries
      .filter((v) => v.url.includes(".m3u8"))
      .sort((a, b) => {
        const score = (u) => (u.includes("_1080") ? 4 : u.includes("_720") ? 3 : !u.includes("_360") ? 2 : 1);
        return (Number(b.width) || 0) - (Number(a.width) || 0) || score(b.url) - score(a.url);
      });
    const best = mp4s[0] || hls[0];
    if (!best) return null;
    return {
      kind: "video",
      url: mp4s[0]?.url || "",
      fallback_urls: mp4s.slice(1).map((v) => v.url),
      hls_url: hls[0]?.url || null,
      poster_url: best.thumbnail && !isJunkPinImg(best.thumbnail) ? best.thumbnail : null,
      width: best.width || null,
      height: best.height || null,
    };
  }

  function ingestPinJson(payload) {
    const visited = new Set();
    function walk(node, depth) {
      if (!node || typeof node !== "object" || depth > 26 || visited.has(node)) return;
      visited.add(node);

      const rawId = node.id || node.entityId;
      if (
        rawId &&
        /^\d{6,24}$/.test(String(rawId)) &&
        (node.images || node.videos || node.story_pin_data || node.imageSpec_orig)
      ) {
        const pinId = String(rawId);
        const media = [];

        const vid = pickPinVideo(node.videos?.video_list || node.videos?.videoList);
        if (vid) {
          if (!vid.poster_url) {
            const candP =
              node.images?.orig?.url ||
              node.imageSpec_orig?.url ||
              node.images?.["736x"]?.url ||
              null;
            vid.poster_url = candP && !isJunkPinImg(candP) ? candP : null;
          }
          media.push(vid);
        }

        const pages = node.story_pin_data?.pages;
        if (Array.isArray(pages) && media.length === 0) {
          for (const page of pages) {
            const blocks = Array.isArray(page?.blocks) ? page.blocks : [];
            for (const blk of blocks) {
              const bVid = pickPinVideo(blk?.video?.video_list || blk?.video?.videoList);
              if (bVid) media.push(bVid);
              else if (blk?.image?.images?.originals?.url || blk?.image?.images?.orig?.url) {
                const u = blk.image.images.originals?.url || blk.image.images.orig?.url;
                if (!isJunkPinImg(u)) {
                  media.push({
                    kind: "photo",
                    url: u,
                    fallback_urls: [],
                    hls_url: null,
                    poster_url: null,
                    width: blk.image.images.originals?.width || null,
                    height: blk.image.images.originals?.height || null,
                  });
                }
              }
            }
          }
        }

        if (media.length === 0) {
          const orig =
            node.images?.orig?.url ||
            node.imageSpec_orig?.url ||
            node.images?.["1200x"]?.url ||
            node.images?.["736x"]?.url ||
            node.imageSpec_736x?.url ||
            "";
          if (orig && !isJunkPinImg(orig)) {
            const fb = [];
            for (const k of ["1200x", "736x", "564x"]) {
              const u = node.images?.[k]?.url;
              if (u && u !== orig && !isJunkPinImg(u)) fb.push(u);
            }
            media.push({
              kind: "photo",
              url: upgradePinImg(orig) || orig,
              fallback_urls: fb,
              hls_url: null,
              poster_url: null,
              width: node.images?.orig?.width || null,
              height: node.images?.orig?.height || null,
            });
          }
        }

        if (media.length > 0) {
          const title = String(
            node.grid_title ||
              node.title ||
              node.seo_alt_text ||
              node.auto_alt_text ||
              node.description ||
              ""
          ).trim();
          const author = node.pinner?.username || node.native_creator?.username || "";
          putCache("pinterest:" + pinId, { source_id: pinId, author, title, media });
        }
      }

      if (Array.isArray(node)) {
        for (let i = 0; i < node.length; i++) walk(node[i], depth + 1);
      } else {
        const keys = Object.keys(node);
        for (let i = 0; i < keys.length; i++) walk(node[keys[i]], depth + 1);
      }
    }

    walk(payload, 0);
  }

  const host = location.hostname.toLowerCase();
  const isX =
    host === "x.com" ||
    host === "twitter.com" ||
    host.endsWith(".x.com") ||
    host.endsWith(".twitter.com");
  const isPin = host.includes("pinterest.");

  function isWatchedUrl(url) {
    if (!url) return false;
    if (isX) return url.includes("/graphql/") || url.includes("/i/api/");
    if (isPin) return url.includes("/resource/") || url.includes("/graphql") || url.includes("/v3/");
    return false;
  }

  function handleJson(url, text) {
    try {
      if (!text || text.length < 2) return;
      if (isX) {
        if (!text.includes("media_url_https") && !text.includes("video_info")) return;
        ingestXJson(JSON.parse(text));
      } else if (isPin) {
        if (!text.includes("pinimg.com")) return;
        ingestPinJson(JSON.parse(text));
      }
    } catch {}
  }

  if (!window.__REFCLIP_NET_WRAPPED__) {
    window.__REFCLIP_NET_WRAPPED__ = true;
    const origFetch = window.fetch;
    if (typeof origFetch === "function") {
      window.fetch = function (...args) {
        const p = origFetch.apply(this, args);
        try {
          const url = args[0] instanceof Request ? args[0].url : String(args[0] || "");
          if (isWatchedUrl(url)) {
            p.then((resp) => {
              if (!resp || !resp.ok) return;
              resp
                .clone()
                .text()
                .then((t) => handleJson(url, t))
                .catch(() => {});
            }).catch(() => {});
          }
        } catch {}
        return p;
      };
    }

    const origOpen = XMLHttpRequest.prototype.open;
    const origSend = XMLHttpRequest.prototype.send;
    XMLHttpRequest.prototype.open = function (method, url, ...rest) {
      this.__refclipUrl = String(url || "");
      return origOpen.call(this, method, url, ...rest);
    };
    XMLHttpRequest.prototype.send = function (...args) {
      try {
        const url = this.__refclipUrl || "";
        if (isWatchedUrl(url)) {
          this.addEventListener("load", function () {
            try {
              if (this.responseType === "" || this.responseType === "text") {
                handleJson(url, this.responseText);
              }
            } catch {}
          });
        }
      } catch {}
      return origSend.apply(this, args);
    };
  }

  function scanInitialPinScripts() {
    if (!isPin) return;
    const scripts = document.querySelectorAll(
      'script[data-relay-response="true"], script#__PWS_INITIAL_PROPS__, script#__PWS_DATA__, script[type="application/json"]'
    );
    for (const s of scripts) {
      const txt = s.textContent || "";
      if (txt.includes("pinimg.com") && txt.length < 8_000_000) {
        try {
          ingestPinJson(JSON.parse(txt));
        } catch {}
      }
    }
  }

  function probeFiberForTweet(tweetId, probeAttr) {
    if (!isX) return null;
    const probed = probeAttr ? document.querySelector(`[data-rc4-probe="${CSS.escape(probeAttr)}"]`) : null;
    const link = tweetId ? document.querySelector(`a[href*="/status/${tweetId}"]`) : null;
    let el = probed || (link ? link.closest("article") || link : document.querySelector("article"));
    for (let hops = 0; el && hops < 10; hops++, el = el.parentElement) {
      const fk = Object.keys(el).find((k) => k.startsWith("__reactFiber$") || k.startsWith("__reactProps$"));
      if (!fk) continue;
      let f = el[fk];
      for (let up = 0; f && up < 22; up++, f = f.return) {
        const props = f.memoizedProps || f;
        for (const cand of [props?.tweet, props?.focalTweet, props?.item?.content?.tweet, props?.data, props?.tweetResult]) {
          if (cand && typeof cand === "object") {
            ingestXJson(cand);
            if (tweetId) {
              const found = cache.get("x:" + tweetId);
              if (found) return found;
            }
          }
        }
      }
    }
    return tweetId ? cache.get("x:" + tweetId) || null : null;
  }

  function probeFiberForPin(pinId, probeAttr) {
    if (!isPin || !pinId) return null;
    const probed = probeAttr ? document.querySelector(`[data-rc4-probe="${CSS.escape(probeAttr)}"]`) : null;
    const link = document.querySelector(`a[href*="/pin/${pinId}"]`);
    let el = probed || (link ? link.closest('[data-test-id="pin"], [data-test-id="pinWrapper"]') || link : null);
    for (let hops = 0; el && hops < 9; hops++, el = el.parentElement) {
      const fk = Object.keys(el).find((k) => k.startsWith("__reactFiber$") || k.startsWith("__reactProps$"));
      if (!fk) continue;
      let f = el[fk];
      for (let up = 0; f && up < 18; up++, f = f.return) {
        const props = f.memoizedProps || f;
        const pinObj = props?.pin || props?.data || props?.pinData;
        if (pinObj && String(pinObj.id || pinObj.entityId || "") === String(pinId)) {
          ingestPinJson(pinObj);
          const found = cache.get("pinterest:" + pinId);
          if (found) return found;
        }
      }
    }
    return null;
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", scanInitialPinScripts, { once: true });
  } else {
    scanInitialPinScripts();
  }

  if (window.__REFCLIP_MSG_HANDLER__) {
    window.removeEventListener("message", window.__REFCLIP_MSG_HANDLER__);
  }
  window.__REFCLIP_MSG_HANDLER__ = (event) => {
    if (event.source !== window || !event.data || event.data.__refclip !== "req") return;
    const { reqId, type, platform, id, probeAttr } = event.data;
    if (type === "lookup") {
      if (platform === "pinterest") scanInitialPinScripts();
      let item = id ? cache.get(`${platform}:${id}`) || null : null;
      if (!item && platform === "pinterest") item = probeFiberForPin(id, probeAttr);
      if (!item && platform === "x") item = probeFiberForTweet(id, probeAttr);
      window.postMessage({ __refclip: "res", reqId, item }, "*");
    }
  };
  window.addEventListener("message", window.__REFCLIP_MSG_HANDLER__);
})();
