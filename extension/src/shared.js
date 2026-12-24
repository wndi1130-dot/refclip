/**
 * RefClip 공유 순수 유틸 (content.js, popup.js, 그리고 Node 단위 테스트에서 공용 사용).
 */
(function (root) {
  "use strict";

  const X_HOSTS = new Set([
    "x.com",
    "www.x.com",
    "twitter.com",
    "www.twitter.com",
    "mobile.twitter.com",
    "mobile.x.com",
    "fxtwitter.com",
    "vxtwitter.com",
  ]);

  const DEFAULT_SECTIONS = {
    x: "22_X(미분류)",
    pinterest: "23_핀터레스트(미분류)",
  };

  function detectPlatform(urlStr) {
    try {
      const u = new URL(urlStr);
      const h = u.hostname.toLowerCase();
      if (X_HOSTS.has(h)) return "x";
      if (h === "pinterest.com" || h.endsWith(".pinterest.com") || h.includes(".pinterest.")) {
        return "pinterest";
      }
      return null;
    } catch {
      return null;
    }
  }

  function extractTweetIdFromUrl(urlStr) {
    if (!urlStr) return null;
    const m = String(urlStr).match(/\/(?:status|statuses)\/(\d{15,20})(?:[/?#]|$)/);
    return m ? m[1] : null;
  }

  function extractPinIdFromUrl(urlStr) {
    if (!urlStr) return null;
    const m = String(urlStr).match(/\/pin\/(?:[^/?#]*--)?(\d{6,24})(?:[/?#]|$)/);
    return m ? m[1] : null;
  }

  function isJunkPinImageUrl(urlStr) {
    if (!urlStr) return true;
    const lower = String(urlStr).toLowerCase();
    if (!lower.includes("pinimg.com/")) return true;
    return (
      lower.includes("_rs/") ||
      lower.includes("/30x30/") ||
      lower.includes("/75x75/") ||
      lower.includes("/140x140/") ||
      lower.includes("d53b014d86a6b6761bf649a0ed813c2b")
    );
  }

  function upgradeXImageUrl(urlStr) {
    if (!urlStr || !urlStr.includes("pbs.twimg.com/")) return urlStr || "";
    try {
      const u = new URL(urlStr);
      u.searchParams.set("name", "orig");
      return u.toString();
    } catch {
      return urlStr;
    }
  }

  function upgradePinterestImageUrl(urlStr) {
    if (!urlStr || !urlStr.includes("i.pinimg.com/") || isJunkPinImageUrl(urlStr)) return "";
    return urlStr.replace(
      /(https:\/\/i\.pinimg\.com\/)(?:\d+x(?:\d+)?|originals)(\/[^?#]+)/i,
      "$1originals$2"
    );
  }

  function dimFromUrl(urlStr) {
    const m = String(urlStr || "").match(/\/(\d{2,5})x(\d{2,5})\//);
    if (!m) return 0;
    return Math.max(parseInt(m[1], 10) || 0, parseInt(m[2], 10) || 0);
  }

  // --- MAIN-world `page-hook.js` 응답 검증 (P1-05) ---
  // page-hook 은 신뢰할 수 없는 페이지 컨텍스트(MAIN world)에서 응답한다. 실제 저장 전에
  // https + X/핀터레스트 CDN 도메인 + 안전한 ID + 미디어 배열 상한(24)을 다시 확인한다.
  const SAFE_MEDIA_MAX = 24;
  const SAFE_ID_RE = /^[A-Za-z0-9_-]{1,32}$/;
  const SAFE_MEDIA_KINDS = new Set(["photo", "video", "animated_gif"]);
  const CDN_HOSTS = new Set([
    "pbs.twimg.com",
    "video.twimg.com",
    "abs.twimg.com",
    "i.pinimg.com",
    "v.pinimg.com",
    "v1.pinimg.com",
    "videos.pinimg.com",
  ]);

  function isAllowedCdnUrl(urlStr) {
    if (typeof urlStr !== "string" || !urlStr) return false;
    try {
      const u = new URL(urlStr);
      if (u.protocol !== "https:") return false;
      // 허용 CDN 호스트만. 접미사 매칭으로 `evilpinimg.com` 같은 유사 도메인도 막는다.
      return CDN_HOSTS.has(u.hostname.toLowerCase());
    } catch {
      return false;
    }
  }

  /** page-hook 응답 항목을 안전한 저장 payload 미디어로만 정규화한다(최대 24건). */
  function sanitizeHookedMedia(mediaList) {
    if (!Array.isArray(mediaList)) return [];
    const out = [];
    for (const m of mediaList) {
      if (out.length >= SAFE_MEDIA_MAX) break;
      if (!m || typeof m !== "object") continue;
      const url = isAllowedCdnUrl(m.url) ? m.url : "";
      const hls = isAllowedCdnUrl(m.hls_url) ? m.hls_url : null;
      if (!url && !hls) continue;
      const kind = SAFE_MEDIA_KINDS.has(m.kind) ? m.kind : "photo";
      out.push({
        kind,
        url,
        fallback_urls: Array.isArray(m.fallback_urls)
          ? m.fallback_urls.filter(isAllowedCdnUrl).slice(0, 4)
          : [],
        hls_url: hls,
        poster_url: isAllowedCdnUrl(m.poster_url) ? m.poster_url : null,
      });
    }
    return out;
  }

  /** page-hook 응답이 저장 가능한 모양인지 검사해 정규화한다. 실패 시 null. */
  function sanitizeHookedItem(raw) {
    if (!raw || typeof raw !== "object") return null;
    const sourceId = typeof raw.source_id === "string" ? raw.source_id : "";
    if (!SAFE_ID_RE.test(sourceId)) return null;
    const media = sanitizeHookedMedia(raw.media);
    if (media.length === 0) return null;
    return {
      source_id: sourceId,
      author: typeof raw.author === "string" ? raw.author.slice(0, 128) : "",
      title: typeof raw.title === "string" ? raw.title.slice(0, 2048) : "",
      media,
    };
  }

  function pickBestXVideo(variants) {
    if (!Array.isArray(variants)) return { mp4: "", hls: null };
    let mp4s = variants
      .filter((v) => v && v.content_type === "video/mp4" && typeof v.url === "string")
      .map((v) => ({
        url: v.url,
        bitrate: Number(v.bitrate) || 0,
        dim: dimFromUrl(v.url),
      }));
    if (mp4s.some((c) => c.dim <= 1920)) {
      mp4s = mp4s.filter((c) => c.dim <= 1920);
    }
    mp4s.sort((a, b) => b.bitrate - a.bitrate || b.dim - a.dim);

    const hlsObj = variants.find(
      (v) =>
        v &&
        typeof v.url === "string" &&
        (String(v.content_type || "").includes("mpegURL") || v.url.includes(".m3u8"))
    );
    return {
      mp4: mp4s[0] ? mp4s[0].url : "",
      hls: hlsObj ? hlsObj.url : null,
    };
  }

  function extractTweetsFromGraphQL(payload) {
    const results = new Map();
    const visited = new Set();

    function extractMediaList(legacy) {
      const ext = legacy?.extended_entities?.media || legacy?.entities?.media;
      if (!Array.isArray(ext)) return [];
      const out = [];
      for (const m of ext) {
        if (!m || typeof m !== "object") continue;
        const type = m.type || "photo";
        const thumb = m.media_url_https || "";
        if (type === "photo") {
          if (thumb) {
            out.push({
              kind: "photo",
              url: upgradeXImageUrl(thumb),
              fallback_urls: [thumb],
              hls_url: null,
              poster_url: null,
              width: m.original_info?.width || null,
              height: m.original_info?.height || null,
            });
          }
        } else {
          const { mp4, hls } = pickBestXVideo(m.video_info?.variants || []);
          if (mp4 || hls) {
            out.push({
              kind: type === "animated_gif" ? "animated_gif" : "video",
              url: mp4,
              fallback_urls: [],
              hls_url: hls,
              poster_url: thumb ? upgradeXImageUrl(thumb) : null,
              width: m.original_info?.width || null,
              height: m.original_info?.height || null,
            });
          }
        }
      }
      return out;
    }

    function unwrapTweet(node) {
      if (!node || typeof node !== "object") return null;
      if (node.__typename === "TweetWithVisibilityResults" && node.tweet) {
        return node.tweet;
      }
      if (node.legacy && (node.rest_id || node.legacy.id_str)) {
        return node;
      }
      return null;
    }

    function getAuthor(tweet) {
      return (
        tweet?.core?.user_results?.result?.legacy?.screen_name ||
        tweet?.core?.user_results?.result?.core?.screen_name ||
        tweet?.author?.screen_name ||
        ""
      );
    }

    function walk(node, depth) {
      if (!node || typeof node !== "object" || depth > 28 || visited.has(node)) return;
      visited.add(node);

      const tw = unwrapTweet(node);
      if (tw) {
        const legacy = tw.legacy || {};
        const id = String(tw.rest_id || legacy.id_str || "");
        if (/^\d{15,20}$/.test(id)) {
          const author = getAuthor(tw);
          const media = extractMediaList(legacy);

          const qNode = unwrapTweet(tw.quoted_status_result?.result);
          if (qNode && author && getAuthor(qNode).toLowerCase() === author.toLowerCase()) {
            const qMedia = extractMediaList(qNode.legacy || {});
            for (const qm of qMedia) media.push(qm);
          }

          if (media.length > 0) {
            const text =
              tw.note_tweet?.note_tweet_results?.result?.text ||
              legacy.full_text ||
              legacy.text ||
              "";
            results.set(id, {
              source_id: id,
              author,
              title: text,
              media,
            });
          }
        }
      }

      if (Array.isArray(node)) {
        for (let i = 0; i < node.length; i++) walk(node[i], depth + 1);
      } else {
        for (const key of Object.keys(node)) {
          walk(node[key], depth + 1);
        }
      }
    }

    walk(payload, 0);
    return results;
  }

  function extractPinsFromJson(payload) {
    const results = new Map();
    const visited = new Set();

    function pickPinVideo(videoList) {
      if (!videoList || typeof videoList !== "object") return null;
      const entries = Object.values(videoList).filter((v) => v && typeof v.url === "string");
      if (entries.length === 0) return null;

      const mp4s = entries
        .filter((v) => v.url.includes(".mp4"))
        .sort((a, b) => (Number(b.width) || 0) - (Number(a.width) || 0));
      const hls = entries
        .filter((v) => v.url.includes(".m3u8"))
        .sort((a, b) => (Number(b.width) || 0) - (Number(a.width) || 0));

      const best = mp4s[0] || hls[0];
      if (!best) return null;
      return {
        kind: "video",
        url: mp4s[0] ? mp4s[0].url : "",
        fallback_urls: mp4s.slice(1).map((v) => v.url),
        hls_url: hls[0] ? hls[0].url : null,
        poster_url: best.thumbnail && !isJunkPinImageUrl(best.thumbnail) ? best.thumbnail : null,
        width: best.width || null,
        height: best.height || null,
      };
    }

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

        const vList = node.videos?.video_list || node.videos?.videoList;
        const vid = pickPinVideo(vList);
        if (vid) {
          if (!vid.poster_url) {
            const candPoster =
              node.images?.orig?.url ||
              node.imageSpec_orig?.url ||
              node.images?.["736x"]?.url ||
              null;
            if (candPoster && !isJunkPinImageUrl(candPoster)) {
              vid.poster_url = candPoster;
            }
          }
          media.push(vid);
        }

        const pages = node.story_pin_data?.pages;
        if (Array.isArray(pages) && media.length === 0) {
          for (const page of pages) {
            const blocks = Array.isArray(page?.blocks) ? page.blocks : [];
            for (const blk of blocks) {
              const bVid = pickPinVideo(blk?.video?.video_list || blk?.video?.videoList);
              if (bVid) {
                media.push(bVid);
              } else {
                const imgUrl =
                  blk?.image?.images?.originals?.url || blk?.image?.images?.orig?.url;
                if (imgUrl && !isJunkPinImageUrl(imgUrl)) {
                  media.push({
                    kind: "photo",
                    url: imgUrl,
                    fallback_urls: [],
                    hls_url: null,
                    poster_url: null,
                    width: blk.image.images.originals?.width || null,
                    height: blk.image.images.originals?.height || null,
                  });
                }
              }
            }
            if (page?.image?.images?.originals?.url && blocks.length === 0) {
              const u = page.image.images.originals.url;
              if (!isJunkPinImageUrl(u)) {
                media.push({
                  kind: "photo",
                  url: u,
                  fallback_urls: [],
                  hls_url: null,
                  poster_url: null,
                  width: page.image.images.originals.width || null,
                  height: page.image.images.originals.height || null,
                });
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
          if (orig && !isJunkPinImageUrl(orig)) {
            const fallbacks = [];
            for (const k of ["1200x", "736x", "564x"]) {
              const u = node.images?.[k]?.url;
              if (u && u !== orig && !isJunkPinImageUrl(u)) fallbacks.push(u);
            }
            media.push({
              kind: "photo",
              url: upgradePinterestImageUrl(orig) || orig,
              fallback_urls: fallbacks,
              hls_url: null,
              poster_url: null,
              width: node.images?.orig?.width || node.imageSpec_orig?.width || null,
              height: node.images?.orig?.height || node.imageSpec_orig?.height || null,
            });
          }
        }

        if (media.length > 0) {
          const title =
            node.grid_title ||
            node.title ||
            node.seo_alt_text ||
            node.auto_alt_text ||
            node.description ||
            "";
          const author = node.pinner?.username || node.native_creator?.username || "";
          const prev = results.get(pinId);
          const prevHasVid = prev?.media?.some((m) => m.kind === "video");
          const curHasVid = media.some((m) => m.kind === "video");
          if (
            !prev ||
            (!prevHasVid && curHasVid) ||
            (curHasVid === prevHasVid && String(title).length > (prev.title || "").length)
          ) {
            results.set(pinId, {
              source_id: pinId,
              author,
              title: String(title || "").trim(),
              media,
            });
          }
        }
      }

      if (Array.isArray(node)) {
        for (let i = 0; i < node.length; i++) walk(node[i], depth + 1);
      } else {
        for (const key of Object.keys(node)) {
          walk(node[key], depth + 1);
        }
      }
    }

    walk(payload, 0);
    return results;
  }

  const api = {
    DEFAULT_SECTIONS,
    detectPlatform,
    extractTweetIdFromUrl,
    extractPinIdFromUrl,
    isJunkPinImageUrl,
    upgradeXImageUrl,
    upgradePinterestImageUrl,
    dimFromUrl,
    pickBestXVideo,
    extractTweetsFromGraphQL,
    extractPinsFromJson,
    isAllowedCdnUrl,
    sanitizeHookedMedia,
    sanitizeHookedItem,
    SAFE_MEDIA_MAX,
  };

  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  } else {
    root.RefClipShared = api;
  }
})(typeof globalThis !== "undefined" ? globalThis : self);
