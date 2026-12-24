import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const shared = require("../src/shared.js");
const bg = require("../src/background.js");
const bridge = require("../src/gallery-bridge.js");

let passed = 0;
function test(name, fn) {
  fn();
  passed++;
  console.log(`  ok - ${name}`);
}

console.log("Running RefClip Extension JS Unit Tests...");

test("detectPlatform recognizes X and international Pinterest domains", () => {
  assert.equal(shared.detectPlatform("https://x.com/user/status/1234567890123456"), "x");
  assert.equal(shared.detectPlatform("https://twitter.com/home"), "x");
  assert.equal(shared.detectPlatform("https://www.pinterest.com/pin/517562182171820862/"), "pinterest");
  assert.equal(shared.detectPlatform("https://kr.pinterest.com/search/pins/?q=ui"), "pinterest");
  assert.equal(shared.detectPlatform("https://example.com/"), null);
});

test("extractTweetIdFromUrl & extractPinIdFromUrl handle all URL variants", () => {
  assert.equal(
    shared.extractTweetIdFromUrl("https://x.com/ManavuArt/status/2121444034418024496/photo/2"),
    "2121444034418024496"
  );
  assert.equal(
    shared.extractPinIdFromUrl("https://kr.pinterest.com/pin/spaceship--517562182171820862/?mt=1"),
    "517562182171820862"
  );
});

test("upgradeXImageUrl preserves format param and sets name=orig", () => {
  assert.equal(
    shared.upgradeXImageUrl("https://pbs.twimg.com/media/ABC123?format=png&name=small"),
    "https://pbs.twimg.com/media/ABC123?format=png&name=orig"
  );
  assert.equal(
    shared.upgradeXImageUrl("https://pbs.twimg.com/media/ABC123.jpg?name=medium"),
    "https://pbs.twimg.com/media/ABC123.jpg?name=orig"
  );
});

test("upgradePinterestImageUrl converts sized paths to originals and blocks avatars/UI icons", () => {
  assert.equal(
    shared.upgradePinterestImageUrl("https://i.pinimg.com/236x/aa/bb/cc/hash.jpg"),
    "https://i.pinimg.com/originals/aa/bb/cc/hash.jpg"
  );
  assert.equal(
    shared.upgradePinterestImageUrl("https://i.pinimg.com/736x/aa/bb/cc/hash.png?x=1"),
    "https://i.pinimg.com/originals/aa/bb/cc/hash.png?x=1"
  );
  // 프로필 아바타(_RS/, 75x75) 및 핀터레스트 UI 배경 아이콘 차단 검증
  assert.equal(shared.isJunkPinImageUrl("https://i.pinimg.com/75x75_RS/96/50/b1/9650b1257608e369b097e159b32063ac.jpg"), true);
  assert.equal(shared.isJunkPinImageUrl("https://i.pinimg.com/originals/d5/3b/01/d53b014d86a6b6761bf649a0ed813c2b.png"), true);
  assert.equal(shared.upgradePinterestImageUrl("https://i.pinimg.com/75x75_RS/96/50/b1/avatar.jpg"), "");
});

test("extractTweetsFromGraphQL extracts photo + best MP4 + HLS + self-quoted tweet", () => {
  const graphql = {
    data: {
      tweetResult: {
        result: {
          __typename: "TweetWithVisibilityResults",
          tweet: {
            rest_id: "2121444034418024496",
            core: { user_results: { result: { legacy: { screen_name: "motioncraft" } } } },
            legacy: {
              id_str: "2121444034418024496",
              full_text: "3D HUD Shader demo",
              extended_entities: {
                media: [
                  {
                    type: "video",
                    media_url_https: "https://pbs.twimg.com/ext_tw_video_thumb/1/img/T.jpg",
                    video_info: {
                      variants: [
                        { content_type: "application/x-mpegURL", url: "https://video.twimg.com/pl/a.m3u8" },
                        { content_type: "video/mp4", bitrate: 832000, url: "https://video.twimg.com/vid/640x360/lo.mp4" },
                        { content_type: "video/mp4", bitrate: 2176000, url: "https://video.twimg.com/vid/1280x720/hi.mp4" },
                        { content_type: "video/mp4", bitrate: 9000000, url: "https://video.twimg.com/vid/3840x2160/4k.mp4" }
                      ]
                    }
                  }
                ]
              }
            },
            quoted_status_result: {
              result: {
                rest_id: "2121444034418024400",
                core: { user_results: { result: { legacy: { screen_name: "motioncraft" } } } },
                legacy: {
                  id_str: "2121444034418024400",
                  extended_entities: {
                    media: [{ type: "photo", media_url_https: "https://pbs.twimg.com/media/QUOTE.png" }]
                  }
                }
              }
            }
          }
        }
      }
    }
  };

  const map = shared.extractTweetsFromGraphQL(graphql);
  const item = map.get("2121444034418024496");
  assert.ok(item);
  assert.equal(item.author, "motioncraft");
  assert.equal(item.media.length, 2);
  assert.equal(item.media[0].kind, "video");
  assert.equal(item.media[0].url, "https://video.twimg.com/vid/1280x720/hi.mp4");
  assert.equal(item.media[0].hls_url, "https://video.twimg.com/pl/a.m3u8");
  assert.equal(item.media[0].poster_url, "https://pbs.twimg.com/ext_tw_video_thumb/1/img/T.jpg?name=orig");
  assert.equal(item.media[1].kind, "photo");
  assert.equal(item.media[1].url, "https://pbs.twimg.com/media/QUOTE.png?name=orig");
});

test("extractPinsFromJson handles video pins (MP4 + HLS), photo pins, and Idea pins", () => {
  const relay = {
    pins: [
      {
        id: "517562182171820862",
        grid_title: "Blue Spaceship Blueprint",
        pinner: { username: "scifi_art" },
        images: {
          orig: { url: "https://i.pinimg.com/originals/aa/bb/cc/ship.png", width: 2048, height: 1536 },
          "736x": { url: "https://i.pinimg.com/736x/aa/bb/cc/ship.jpg", width: 736, height: 552 }
        }
      },
      {
        id: "999888777666",
        title: "Kinetic Type Loop",
        images: {
          orig: { url: "https://i.pinimg.com/originals/11/22/33/poster.jpg" }
        },
        videos: {
          video_list: {
            V_HLSV4: { url: "https://v1.pinimg.com/videos/iht/hls/11/22/33/v.m3u8", width: 1080, height: 1920 },
            V_720P: { url: "https://v1.pinimg.com/videos/mc/720p/11/22/33/v.mp4", width: 720, height: 1280, thumbnail: "https://i.pinimg.com/videos/thumbnails/originals/11/22/33/t.jpg" }
          }
        }
      }
    ]
  };

  const pins = shared.extractPinsFromJson(relay);
  const p1 = pins.get("517562182171820862");
  assert.equal(p1.media[0].kind, "photo");
  assert.equal(p1.media[0].url, "https://i.pinimg.com/originals/aa/bb/cc/ship.png");

  const p2 = pins.get("999888777666");
  assert.equal(p2.media[0].kind, "video");
  assert.equal(p2.media[0].url, "https://v1.pinimg.com/videos/mc/720p/11/22/33/v.mp4");
  assert.equal(p2.media[0].hls_url, "https://v1.pinimg.com/videos/iht/hls/11/22/33/v.m3u8");
  assert.equal(p2.media[0].poster_url, "https://i.pinimg.com/videos/thumbnails/originals/11/22/33/t.jpg");
});

test("background sanitizeSaveItem and isGalleryBridgeSender enforce SSRF and installed origin gates", () => {
  const clean = bg.sanitizeSaveItem({
    platform: "x",
    source_id: "123456",
    source_url: "https://x.com/u/status/123456",
    media: [
      { kind: "photo", url: "https://pbs.twimg.com/media/ok.jpg" },
      { kind: "photo", url: "http://127.0.0.1:8080/evil.jpg" },
    ],
  });
  assert.equal(clean.media.length, 1);
  assert.equal(clean.media[0].url, "https://pbs.twimg.com/media/ok.jpg");

  // Exact configured port required (default 5191 or custom port, never mismatched port).
  assert.equal(
    bg.isGalleryBridgeSender({ tab: { url: "http://127.0.0.1:5299/00_모아보기.html" }, frameId: 0 }, 5299, "D:\\col"),
    true
  );
  assert.equal(
    bg.isGalleryBridgeSender({ tab: { url: "http://127.0.0.1:5191/00_모아보기.html" }, frameId: 0 }, 5299, "D:\\col"),
    false
  );
  assert.equal(
    bg.isGalleryBridgeSender({ tab: { url: "http://127.0.0.1:5299/00_모아보기.html" }, frameId: 1 }, 5299, "D:\\col"),
    false
  );

  // Installed collection_root exact file:// path match required.
  assert.equal(
    bg.isGalleryBridgeSender(
      { tab: { url: "file:///D:/RefClip/collection/00_%EB%AA%A8%EC%95%84%EB%B3%B4%EA%B8%B0.html" }, frameId: 0 },
      5191,
      "D:\\RefClip\\collection"
    ),
    true
  );
  assert.equal(
    bg.isGalleryBridgeSender(
      { tab: { url: "file:///C:/Temp/00_%EB%AA%A8%EC%95%84%EB%B3%B4%EA%B8%B0.html" }, frameId: 0 },
      5191,
      "D:\\RefClip\\collection"
    ),
    false
  );
  assert.equal(
    bg.isGalleryBridgeSender(
      { tab: { url: "file:///D:/RefClip/collection/00_%EB%AA%A8%EC%95%84%EB%B3%B4%EA%B8%B0.html" }, frameId: 0 },
      5191,
      ""
    ),
    false
  );

  // Bridge DTO drops extra properties like `type`.
  const dto = bridge.buildDto("MOVE_ITEMS", {
    type: "HIJACK",
    items: ["a.jpg"],
    target_section: "04_X",
  });
  assert.deepEqual(dto, {
    type: "MOVE_ITEMS",
    items: ["a.jpg"],
    target_section: "04_X",
    rebuild_html: true,
  });
});

test("popup.html disconnect hint uses the README install command, not a machine-specific path", () => {
  const html = readFileSync(new URL("../src/popup.html", import.meta.url), "utf8");
  assert.equal(
    /[A-Za-z]:[\\/]/.test(html),
    false,
    "popup.html must not contain a drive-letter absolute path"
  );
  const cmd = html.match(/<code class="cmd">([^<]*)<\/code>/);
  assert.ok(cmd, "popup.html must keep the install command line");
  assert.equal(cmd[1].trim(), "powershell -ExecutionPolicy Bypass -File .\\install.ps1");
});

// 호스트는 시작할 때 한 번만 설정을 읽는다. 오류 뒤에 같은 연결을 다시 쓰면 고친 설정이 영영 안 보인다.
{
  let hosts = 0;
  let fixed = false;
  const connectNative = () => {
    hosts++;
    const ok = fixed;
    let onMessage;
    return {
      onMessage: { addListener: (fn) => (onMessage = fn) },
      onDisconnect: { addListener: () => {} },
      disconnect: () => {},
      postMessage: ({ req_id }) =>
        queueMicrotask(() =>
          onMessage(ok ? { ok, req_id, data: {} } : { ok, req_id, message: "설정 오류: trailing comma at line 3" })
        ),
    };
  };
  globalThis.chrome = { runtime: { connectNative } };
  const [first, second] = await Promise.all([bg.sendNative({ action: "ping" }), bg.sendNative({ action: "ping" })]);
  fixed = true;
  const third = await bg.sendNative({ action: "ping" });
  test("a fixed config is read by a fresh host after a config error", () => {
    assert.equal(first.ok, false);
    assert.equal(second.ok, false);
    assert.equal(third.ok, true);
    assert.equal(hosts, 2, "in-flight requests share one host, the next one starts a new host");
  });

  const denied = await bg.verifyGallerySession({}, {}, async () => ({ ok: false, message: "설정 오류: bad.json" }));
  test("the gallery shows the config error instead of an origin error", () => {
    assert.deepEqual(denied, { ok: false, message: "설정 오류: bad.json" });
  });
  delete globalThis.chrome;
}

console.log(`All ${passed} extension JS tests passed!`);
