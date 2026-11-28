//! X (Twitter) 트윗 ID 파싱 및 미디어 해석.
//!
//! 우선순위:
//! 1. 확장의 MAIN world GraphQL 인터셉터가 넘겨준 직접 미디어 (로그인·연령제한·장편영상 포함, 추가 요청 0)
//! 2. `cdn.syndication.twimg.com/tweet-result` (무인증 공식 임베드 API, xref-rs 검증 완료)
//! 3. `api.fxtwitter.com/status/<id>` (syndication 빈 응답/차단 시 공개 폴백)

use serde_json::Value;

use crate::media::{upgrade_x_image_url, url_ext_hint};
use crate::net::{fetch_bytes, FetchKind, HttpFetcher};
use crate::protocol::{IncomingMedia, MediaKind};

const X_HOSTS: [&str; 8] = [
    "x.com",
    "twitter.com",
    "mobile.twitter.com",
    "mobile.x.com",
    "fxtwitter.com",
    "vxtwitter.com",
    "fixupx.com",
    "fixvx.com",
];

#[derive(Debug, Clone)]
pub struct ResolvedPost {
    pub source_id: String,
    pub author: String,
    pub title: String,
    pub media: Vec<IncomingMedia>,
    pub raw_meta: Option<Value>,
}

pub fn valid_tweet_id(s: &str) -> bool {
    (15..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

/// X URL 또는 순수 트윗 ID 에서 15~20자리 글번호를 추출한다.
pub fn extract_tweet_id(raw: &str) -> Option<String> {
    let s = raw.trim();
    if valid_tweet_id(s) {
        return Some(s.to_string());
    }
    let rest = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(s);
    let (host, path) = rest.split_once('/')?;
    let host = host.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if !X_HOSTS.contains(&host) {
        return None;
    }
    let path = path.split(['?', '#']).next().unwrap_or("");
    let segs: Vec<&str> = path.split('/').filter(|x| !x.is_empty()).collect();
    for (i, seg) in segs.iter().enumerate() {
        if *seg == "status" || *seg == "statuses" {
            if let Some(id) = segs.get(i + 1) {
                if valid_tweet_id(id) {
                    return Some((*id).to_string());
                }
            }
        }
    }
    None
}

/// URL 의 `/<W>x<H>/` 경로 조각에서 긴 변 길이를 읽는다.
pub fn dim_from_url(url: &str) -> u32 {
    let parts: Vec<&str> = url.split('/').collect();
    for p in &parts[..parts.len().saturating_sub(1)] {
        if let Some((a, b)) = p.split_once('x') {
            if !a.is_empty()
                && !b.is_empty()
                && a.bytes().all(|c| c.is_ascii_digit())
                && b.bytes().all(|c| c.is_ascii_digit())
            {
                if let (Ok(w), Ok(h)) = (a.parse::<u32>(), b.parse::<u32>()) {
                    return w.max(h);
                }
            }
        }
    }
    0
}

/// `video_info.variants` 에서 최적의 MP4 와 폴백 HLS(.m3u8) URL 을 고른다.
pub fn pick_video_urls(variants: &[Value]) -> (Option<String>, Option<String>) {
    let mut mp4s: Vec<(u64, u32, &str)> = variants
        .iter()
        .filter(|v| v.get("content_type").and_then(Value::as_str) == Some("video/mp4"))
        .filter_map(|v| {
            let url = v.get("url").and_then(Value::as_str)?;
            let bitrate = v.get("bitrate").and_then(Value::as_u64).unwrap_or(0);
            Some((bitrate, dim_from_url(url), url))
        })
        .collect();
    if mp4s.iter().any(|c| c.1 <= 1920) {
        mp4s.retain(|c| c.1 <= 1920);
    }
    mp4s.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    let best_mp4 = mp4s.first().map(|c| c.2.to_string());

    let hls = variants
        .iter()
        .filter(|v| {
            let ct = v.get("content_type").and_then(Value::as_str).unwrap_or("");
            let u = v.get("url").and_then(Value::as_str).unwrap_or("");
            ct.contains("mpegURL") || u.contains(".m3u8")
        })
        .filter_map(|v| v.get("url").and_then(Value::as_str))
        .next()
        .map(str::to_string);

    (best_mp4, hls)
}

fn incoming_media_usable(media: &[IncomingMedia]) -> bool {
    if media.is_empty() {
        return false;
    }
    media.iter().all(|m| {
        if m.kind.is_video_like() {
            let has_mp4 = m.url.starts_with("https://") || m.url.starts_with("http://127.0.0.1:");
            let has_hls = m
                .hls_url
                .as_deref()
                .map(|u| u.starts_with("https://") || u.starts_with("http://127.0.0.1:"))
                .unwrap_or(false);
            has_mp4 || has_hls
        } else {
            m.url.starts_with("https://") || m.url.starts_with("http://127.0.0.1:")
        }
    })
}

fn normalize_incoming(media: Vec<IncomingMedia>) -> Vec<IncomingMedia> {
    media
        .into_iter()
        .map(|mut m| {
            if !m.kind.is_video_like() {
                m.url = upgrade_x_image_url(&m.url);
                m.fallback_urls = m
                    .fallback_urls
                    .into_iter()
                    .map(|u| upgrade_x_image_url(&u))
                    .collect();
            } else if let Some(p) = m.poster_url.as_deref() {
                m.poster_url = Some(upgrade_x_image_url(p));
            }
            m
        })
        .collect()
}

pub fn parse_syndication_json(v: &Value, expected_id: &str) -> Result<ResolvedPost, String> {
    let obj = v.as_object().ok_or("syndication 응답이 JSON 객체가 아님")?;
    if obj.is_empty() {
        return Err("syndication 응답이 빈 객체({})".into());
    }
    if obj.get("__typename").and_then(Value::as_str) == Some("TweetTombstone") {
        return Err("삭제되었거나 비공개 트윗(TweetTombstone)".into());
    }
    if let Some(got) = obj.get("id_str").and_then(Value::as_str) {
        if !expected_id.is_empty() && got != expected_id {
            return Err(format!("트윗 ID 불일치: {got}"));
        }
    }
    let author = obj
        .get("user")
        .and_then(|u| u.get("screen_name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let title = obj
        .get("text")
        .or_else(|| obj.get("full_text"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let mut media = Vec::new();
    push_syndication_media(&mut media, obj.get("mediaDetails"));
    if let Some(q) = obj.get("quoted_tweet") {
        let q_author = q
            .get("user")
            .and_then(|u| u.get("screen_name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        // 자기 인용 글이거나 바깥 트윗에 미디어가 없을 때는 인용 트윗 미디어도 수집
        if media.is_empty() || (!author.is_empty() && q_author.eq_ignore_ascii_case(&author)) {
            push_syndication_media(&mut media, q.get("mediaDetails"));
        }
    }
    // syndication 대체 필드(photos / video.variants / card 이미지) 폴백
    if media.is_empty() {
        if let Some(photos) = obj.get("photos").and_then(Value::as_array) {
            for p in photos {
                if let Some(u) = p.get("url").and_then(Value::as_str) {
                    media.push(IncomingMedia {
                        kind: MediaKind::Photo,
                        url: upgrade_x_image_url(u),
                        fallback_urls: vec![u.to_string()],
                        hls_url: None,
                        poster_url: None,
                        width: p.get("width").and_then(Value::as_u64).map(|n| n as u32),
                        height: p.get("height").and_then(Value::as_u64).map(|n| n as u32),
                    });
                }
            }
        }
    }
    if media.is_empty() {
        if let Some(v) = obj.get("video") {
            let variants = v
                .get("variants")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let (mp4, hls) = pick_video_urls(variants);
            let poster = v
                .get("poster")
                .and_then(Value::as_str)
                .map(upgrade_x_image_url);
            if mp4.is_some() || hls.is_some() {
                media.push(IncomingMedia {
                    kind: MediaKind::Video,
                    url: mp4.unwrap_or_default(),
                    fallback_urls: Vec::new(),
                    hls_url: hls,
                    poster_url: poster,
                    width: None,
                    height: None,
                });
            }
        }
    }
    if media.is_empty() {
        if let Some(card_img) = extract_syndication_card_image(obj) {
            media.push(IncomingMedia {
                kind: MediaKind::Photo,
                url: upgrade_x_image_url(&card_img),
                fallback_urls: vec![card_img],
                hls_url: None,
                poster_url: None,
                width: None,
                height: None,
            });
        }
    }
    if media.is_empty() {
        return Err("트윗에서 사진·영상을 찾지 못했습니다".into());
    }

    Ok(ResolvedPost {
        source_id: expected_id.to_string(),
        author,
        title,
        media,
        raw_meta: Some(v.clone()),
    })
}

fn push_syndication_media(out: &mut Vec<IncomingMedia>, list: Option<&Value>) {
    let Some(arr) = list.and_then(Value::as_array) else {
        return;
    };
    for m in arr {
        let ty = m.get("type").and_then(Value::as_str).unwrap_or("photo");
        let thumb = m
            .get("media_url_https")
            .and_then(Value::as_str)
            .unwrap_or("");
        if ty == "photo" {
            if !thumb.is_empty() {
                out.push(IncomingMedia {
                    kind: MediaKind::Photo,
                    url: upgrade_x_image_url(thumb),
                    fallback_urls: vec![thumb.to_string()],
                    hls_url: None,
                    poster_url: None,
                    width: m
                        .get("original_info")
                        .and_then(|o| o.get("width"))
                        .and_then(Value::as_u64)
                        .map(|n| n as u32),
                    height: m
                        .get("original_info")
                        .and_then(|o| o.get("height"))
                        .and_then(Value::as_u64)
                        .map(|n| n as u32),
                });
            }
        } else {
            let variants = m
                .get("video_info")
                .and_then(|vi| vi.get("variants"))
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let (mp4, hls) = pick_video_urls(variants);
            let kind = if ty == "animated_gif" {
                MediaKind::AnimatedGif
            } else {
                MediaKind::Video
            };
            if mp4.is_some() || hls.is_some() {
                out.push(IncomingMedia {
                    kind,
                    url: mp4.unwrap_or_default(),
                    fallback_urls: Vec::new(),
                    hls_url: hls,
                    poster_url: if thumb.is_empty() {
                        None
                    } else {
                        Some(upgrade_x_image_url(thumb))
                    },
                    width: None,
                    height: None,
                });
            }
        }
    }
}

fn extract_syndication_card_image(obj: &serde_json::Map<String, Value>) -> Option<String> {
    let bv = obj.get("card")?.get("binding_values")?.as_object()?;
    for key in [
        "photo_image_full_size_original",
        "photo_image_full_size_x_large",
        "summary_photo_image_original",
        "thumbnail_image_original",
        "player_image_original",
        "photo_image_full_size_large",
        "thumbnail_image_large",
    ] {
        if let Some(u) = bv
            .get(key)
            .and_then(|v| v.get("image_value"))
            .and_then(|iv| iv.get("url"))
            .and_then(Value::as_str)
        {
            if u.starts_with("https://") {
                return Some(u.to_string());
            }
        }
    }
    None
}

fn push_fxtwitter_media_block(out: &mut Vec<IncomingMedia>, media_obj: Option<&Value>) {
    let Some(m) = media_obj else { return };
    if let Some(all) = m.get("all").and_then(Value::as_array) {
        for item in all {
            let ty = item.get("type").and_then(Value::as_str).unwrap_or("photo");
            let url = item.get("url").and_then(Value::as_str).unwrap_or("");
            if ty == "photo" && !url.is_empty() {
                out.push(IncomingMedia {
                    kind: MediaKind::Photo,
                    url: upgrade_x_image_url(url),
                    fallback_urls: vec![url.to_string()],
                    hls_url: None,
                    poster_url: None,
                    width: item.get("width").and_then(Value::as_u64).map(|n| n as u32),
                    height: item.get("height").and_then(Value::as_u64).map(|n| n as u32),
                });
            } else if (ty == "video" || ty == "gif") && !url.is_empty() {
                let thumb = item
                    .get("thumbnail_url")
                    .and_then(Value::as_str)
                    .map(upgrade_x_image_url);
                let is_hls = url.contains(".m3u8") || url_ext_hint(url).as_deref() == Some("m3u8");
                let variants = item
                    .get("variants")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let (best_v_mp4, best_v_hls) = pick_video_urls(variants);
                out.push(IncomingMedia {
                    kind: if ty == "gif" {
                        MediaKind::AnimatedGif
                    } else {
                        MediaKind::Video
                    },
                    url: best_v_mp4.unwrap_or_else(|| {
                        if is_hls {
                            String::new()
                        } else {
                            url.to_string()
                        }
                    }),
                    fallback_urls: if is_hls {
                        vec![]
                    } else {
                        vec![url.to_string()]
                    },
                    hls_url: best_v_hls.or_else(
                        || {
                            if is_hls {
                                Some(url.to_string())
                            } else {
                                None
                            }
                        },
                    ),
                    poster_url: thumb,
                    width: item.get("width").and_then(Value::as_u64).map(|n| n as u32),
                    height: item.get("height").and_then(Value::as_u64).map(|n| n as u32),
                });
            }
        }
        return;
    }
    if let Some(photos) = m.get("photos").and_then(Value::as_array) {
        for p in photos {
            if let Some(u) = p.get("url").and_then(Value::as_str) {
                out.push(IncomingMedia {
                    kind: MediaKind::Photo,
                    url: upgrade_x_image_url(u),
                    fallback_urls: vec![u.to_string()],
                    hls_url: None,
                    poster_url: None,
                    width: p.get("width").and_then(Value::as_u64).map(|n| n as u32),
                    height: p.get("height").and_then(Value::as_u64).map(|n| n as u32),
                });
            }
        }
    }
    if let Some(videos) = m.get("videos").and_then(Value::as_array) {
        for item in videos {
            if let Some(url) = item.get("url").and_then(Value::as_str) {
                let thumb = item
                    .get("thumbnail_url")
                    .and_then(Value::as_str)
                    .map(upgrade_x_image_url);
                out.push(IncomingMedia {
                    kind: MediaKind::Video,
                    url: url.to_string(),
                    fallback_urls: Vec::new(),
                    hls_url: None,
                    poster_url: thumb,
                    width: item.get("width").and_then(Value::as_u64).map(|n| n as u32),
                    height: item.get("height").and_then(Value::as_u64).map(|n| n as u32),
                });
            }
        }
    }
}

pub fn parse_fxtwitter_json(v: &Value, expected_id: &str) -> Result<ResolvedPost, String> {
    let tweet = v.get("tweet").ok_or("fxtwitter 응답에 tweet 필드가 없음")?;
    let author = tweet
        .get("author")
        .and_then(|a| a.get("screen_name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let title = tweet
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let mut media = Vec::new();
    push_fxtwitter_media_block(&mut media, tweet.get("media"));

    // 1) 인용 트윗 미디어 폴백 (바깥 글에 미디어가 없거나 자기 인용일 때)
    if let Some(q) = tweet.get("quote") {
        let q_author = q
            .get("author")
            .and_then(|a| a.get("screen_name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if media.is_empty() || (!author.is_empty() && q_author.eq_ignore_ascii_case(&author)) {
            push_fxtwitter_media_block(&mut media, q.get("media"));
        }
    }

    // 2) X 아티클(장문 글) 대표 이미지 및 본문 미디어
    if media.is_empty() {
        if let Some(article) = tweet.get("article") {
            if let Some(u) = article
                .get("cover_media")
                .and_then(|cm| cm.get("media_info"))
                .and_then(|mi| mi.get("original_img_url"))
                .and_then(Value::as_str)
            {
                media.push(IncomingMedia {
                    kind: MediaKind::Photo,
                    url: upgrade_x_image_url(u),
                    fallback_urls: vec![u.to_string()],
                    hls_url: None,
                    poster_url: None,
                    width: None,
                    height: None,
                });
            }
            if let Some(ents) = article.get("media_entities").and_then(Value::as_array) {
                for ent in ents {
                    if let Some(u) = ent
                        .get("media_info")
                        .and_then(|mi| mi.get("original_img_url"))
                        .and_then(Value::as_str)
                    {
                        media.push(IncomingMedia {
                            kind: MediaKind::Photo,
                            url: upgrade_x_image_url(u),
                            fallback_urls: vec![u.to_string()],
                            hls_url: None,
                            poster_url: None,
                            width: None,
                            height: None,
                        });
                    }
                }
            }
        }
    }

    if media.is_empty() {
        return Err("트윗(본문·인용·아티클)에 저장할 사진·영상이 없습니다".into());
    }
    Ok(ResolvedPost {
        source_id: expected_id.to_string(),
        author,
        title,
        media,
        raw_meta: Some(v.clone()),
    })
}

/// X URL (`https://x.com/<author>/status/<id>`) 에서 작성자 아이디를 뽑는다.
pub fn extract_author_from_url(raw: &str) -> String {
    let rest = raw
        .trim()
        .strip_prefix("https://")
        .or_else(|| raw.trim().strip_prefix("http://"))
        .unwrap_or(raw.trim());
    let Some((host, path)) = rest.split_once('/') else {
        return String::new();
    };
    let host = host.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if !X_HOSTS.contains(&host) {
        return String::new();
    }
    let path = path.split(['?', '#']).next().unwrap_or("");
    let segs: Vec<&str> = path.split('/').filter(|x| !x.is_empty()).collect();
    if segs.len() >= 3 && (segs[1] == "status" || segs[1] == "statuses") {
        let cand = segs[0].trim_start_matches('@');
        if !cand.is_empty() && !cand.eq_ignore_ascii_case("i") && !cand.eq_ignore_ascii_case("web")
        {
            return cand.to_string();
        }
    }
    String::new()
}

/// X 저장 요청을 최종 미디어 목록으로 해석한다.
pub fn resolve_x_post(
    client: &dyn HttpFetcher,
    source_id: &str,
    source_url: &str,
    author: &str,
    title: &str,
    incoming_media: Vec<IncomingMedia>,
) -> Result<ResolvedPost, String> {
    let id = extract_tweet_id(source_id)
        .or_else(|| extract_tweet_id(source_url))
        .unwrap_or_else(|| source_id.trim().to_string());
    let fallback_author = {
        let a = author.trim().trim_start_matches('@');
        if !a.is_empty() {
            a.to_string()
        } else {
            extract_author_from_url(source_url)
        }
    };

    if incoming_media_usable(&incoming_media) {
        return Ok(ResolvedPost {
            source_id: id,
            author: fallback_author,
            title: title.trim().to_string(),
            media: normalize_incoming(incoming_media),
            raw_meta: None,
        });
    }

    if !valid_tweet_id(&id) {
        return Err(format!("유효한 X 글번호를 찾지 못했습니다: {source_url}"));
    }

    let syn_url = format!("https://cdn.syndication.twimg.com/tweet-result?id={id}&token=a&lang=en");
    let syn_err = match fetch_bytes(client, &syn_url, FetchKind::Json) {
        Ok((200, bytes)) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(v) => match parse_syndication_json(&v, &id) {
                Ok(mut res) => {
                    if res.author.is_empty() {
                        res.author = fallback_author.clone();
                    }
                    if res.title.is_empty() {
                        res.title = title.trim().to_string();
                    }
                    return Ok(res);
                }
                Err(e) => e,
            },
            Err(e) => format!("syndication JSON 파싱 실패: {e}"),
        },
        Ok((st, _)) => format!("syndication HTTP {st}"),
        Err(e) => format!("syndication 요청 실패: {e}"),
    };

    let fx_url = format!("https://api.fxtwitter.com/status/{id}");
    match fetch_bytes(client, &fx_url, FetchKind::Json) {
        Ok((200, bytes)) => {
            let v: Value = serde_json::from_slice(&bytes)
                .map_err(|e| format!("fxtwitter JSON 파싱 실패: {e}"))?;
            let mut res = parse_fxtwitter_json(&v, &id)?;
            if res.author.is_empty() {
                res.author = fallback_author;
            }
            if res.title.is_empty() {
                res.title = title.trim().to_string();
            }
            Ok(res)
        }
        Ok((st, _)) => Err(format!(
            "X 미디어 조회 실패 ({syn_err}; fxtwitter HTTP {st})"
        )),
        Err(e) => Err(format!("X 미디어 조회 실패 ({syn_err}; fxtwitter {e})")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_tweet_id_from_all_url_forms() {
        let id = "2121444034418024496";
        assert_eq!(
            extract_tweet_id(&format!("https://x.com/user/status/{id}/photo/1")).as_deref(),
            Some(id)
        );
        assert_eq!(
            extract_tweet_id(&format!("https://twitter.com/i/web/status/{id}?s=20")).as_deref(),
            Some(id)
        );
        assert_eq!(extract_tweet_id(id).as_deref(), Some(id));
        assert_eq!(extract_tweet_id("https://pinterest.com/pin/123456/"), None);
    }

    #[test]
    fn syndication_extracts_photos_videos_and_same_author_quote() {
        let payload = json!({
            "id_str": "2121444034418024496",
            "text": "motion demo",
            "user": {"screen_name": "designer"},
            "mediaDetails": [
                {"type": "photo", "media_url_https": "https://pbs.twimg.com/media/ABC.jpg"},
                {
                    "type": "video",
                    "media_url_https": "https://pbs.twimg.com/ext_tw_video_thumb/1/pu/img/T.jpg",
                    "video_info": {
                        "variants": [
                            {"content_type": "application/x-mpegURL", "url": "https://video.twimg.com/ext_tw_video/1/pu/pl/a.m3u8"},
                            {"content_type": "video/mp4", "bitrate": 832000, "url": "https://video.twimg.com/ext_tw_video/1/pu/vid/640x360/a.mp4"},
                            {"content_type": "video/mp4", "bitrate": 2176000, "url": "https://video.twimg.com/ext_tw_video/1/pu/vid/1280x720/b.mp4"}
                        ]
                    }
                }
            ]
        });
        let post = parse_syndication_json(&payload, "2121444034418024496").unwrap();
        assert_eq!(post.author, "designer");
        assert_eq!(post.media.len(), 2);
        assert_eq!(
            post.media[0].url,
            "https://pbs.twimg.com/media/ABC.jpg?name=orig"
        );
        assert_eq!(
            post.media[1].url,
            "https://video.twimg.com/ext_tw_video/1/pu/vid/1280x720/b.mp4"
        );
        assert!(post.media[1].hls_url.as_deref().unwrap().ends_with(".m3u8"));
        assert_eq!(
            post.media[1].poster_url.as_deref(),
            Some("https://pbs.twimg.com/ext_tw_video_thumb/1/pu/img/T.jpg?name=orig")
        );
    }

    #[test]
    fn fxtwitter_extracts_quote_and_article_media_when_outer_has_none() {
        let quote_payload = json!({
            "tweet": {
                "author": {"screen_name": "curator"},
                "text": "check this out",
                "quote": {
                    "author": {"screen_name": "artist"},
                    "media": {
                        "all": [{
                            "type": "video",
                            "url": "https://video.twimg.com/amplify_video/1/vid/1280x720/a.mp4",
                            "thumbnail_url": "https://pbs.twimg.com/amplify_video_thumb/1/img/t.jpg"
                        }]
                    }
                }
            }
        });
        let q = parse_fxtwitter_json(&quote_payload, "111111111111111111").unwrap();
        assert_eq!(q.media.len(), 1);
        assert_eq!(q.media[0].kind, MediaKind::Video);

        let article_payload = json!({
            "tweet": {
                "author": {"screen_name": "writer"},
                "text": "Design essay",
                "article": {
                    "cover_media": {
                        "media_info": {
                            "original_img_url": "https://pbs.twimg.com/media/ARTICLE1.jpg"
                        }
                    }
                }
            }
        });
        let a = parse_fxtwitter_json(&article_payload, "222222222222222222").unwrap();
        assert_eq!(a.media.len(), 1);
        assert_eq!(
            a.media[0].url,
            "https://pbs.twimg.com/media/ARTICLE1.jpg?name=orig"
        );
    }
}
