//! Pinterest 핀 ID 파싱 및 원본 이미지·영상(MP4/HLS) 해석.
//!
//! 우선순위:
//! 1. 확장의 MAIN world Relay/PWS JSON + DOM/React Fiber + webRequest 스니퍼가 넘긴 미디어
//! 2. 핀 HTML 페이지(`https://www.pinterest.com/pin/<id>/`) 파싱 폴백

use crate::media::pinterest_image_candidates;
use crate::net::{fetch_bytes, FetchKind, HttpFetcher};
use crate::protocol::{IncomingMedia, MediaKind};
use crate::x_resolver::ResolvedPost;

pub fn extract_pin_id(raw: &str) -> Option<String> {
    let s = raw.trim();
    if (6..=24).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()) {
        return Some(s.to_string());
    }
    let clean = s.split(['?', '#']).next().unwrap_or(s);
    if let Some(pos) = clean.find("/pin/") {
        let after = &clean[pos + 5..];
        let seg = after.split('/').next().unwrap_or("");
        // 슬러그 형태(`/pin/some-slug--123456789/`) 와 순수 숫자(`/pin/123456789/`) 모두 처리
        let digits = seg.rsplit("--").next().unwrap_or(seg);
        if (6..=24).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()) {
            return Some(digits.to_string());
        }
    }
    None
}

/// 아바타(`_RS/`, `30x30`, `75x75`)나 핀터레스트 UI 배경 아이콘 URL 인지 판별한다.
pub fn is_junk_pinimg_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("_rs/")
        || lower.contains("/30x30/")
        || lower.contains("/75x75/")
        || lower.contains("/140x140/")
        || lower.contains("d53b014d86a6b6761bf649a0ed813c2b")
}

fn expand_pinterest_media(incoming: Vec<IncomingMedia>) -> Vec<IncomingMedia> {
    incoming
        .into_iter()
        .filter_map(|mut m| {
            if m.kind.is_video_like() {
                let valid_mp4 =
                    m.url.starts_with("https://") || m.url.starts_with("http://127.0.0.1:");
                let valid_hls = m
                    .hls_url
                    .as_deref()
                    .map(|u| u.starts_with("https://") || u.starts_with("http://127.0.0.1:"))
                    .unwrap_or(false);
                if !valid_mp4 && !valid_hls {
                    return None;
                }
                if !valid_mp4 {
                    m.url.clear();
                }
                if let Some(p) = m.poster_url.clone() {
                    if is_junk_pinimg_url(&p) {
                        m.poster_url = None;
                    } else if let Some(first) = pinterest_image_candidates(&p).into_iter().next() {
                        m.poster_url = Some(first);
                    }
                }
                Some(m)
            } else {
                let mut all_cands = Vec::new();
                for raw in std::iter::once(m.url.as_str())
                    .chain(m.fallback_urls.iter().map(String::as_str))
                {
                    if !(raw.starts_with("https://") || raw.starts_with("http://127.0.0.1:")) {
                        continue;
                    }
                    if is_junk_pinimg_url(raw) {
                        continue;
                    }
                    for c in pinterest_image_candidates(raw) {
                        if !is_junk_pinimg_url(&c) && !all_cands.contains(&c) {
                            all_cands.push(c);
                        }
                    }
                }
                if all_cands.is_empty() {
                    return None;
                }
                let primary = all_cands.remove(0);
                m.url = primary;
                m.fallback_urls = all_cands;
                Some(m)
            }
        })
        .collect()
}

/// `i.pinimg.com/.../<hash>.<ext>` 에서 파일 줄기(해시)를 추출한다.
fn pinimg_stem(url: &str) -> Option<&str> {
    let clean = url.split(['?', '#']).next()?;
    let last = clean.rsplit('/').next()?;
    let (stem, _) = last.rsplit_once('.')?;
    if stem.len() >= 12 {
        Some(stem)
    } else {
        None
    }
}

/// `<style>...</style>` 블록을 제거하여 CSS 배경 아이콘 URL 오염을 방지한다.
fn strip_style_blocks(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find("<style") {
        out.push_str(&rest[..start]);
        if let Some(end_rel) = rest[start..].find("</style>") {
            rest = &rest[start + end_rel + "</style>".len()..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// 핀 HTML 문서에서 `pinimg.com` 영상(mp4/m3u8) 및 원본 이미지 URL, og:title 을 추출한다.
pub fn parse_pin_html(html: &str, pin_id: &str) -> Result<ResolvedPost, String> {
    let title = extract_meta_content(html, "og:title")
        .or_else(|| extract_meta_content(html, "twitter:title"))
        .unwrap_or_default();
    let og_image = extract_meta_content(html, "og:image");
    let og_stem = og_image.as_deref().and_then(pinimg_stem);

    let stripped = strip_style_blocks(html);
    let mut mp4_urls = Vec::new();
    let mut m3u8_urls = Vec::new();
    let mut orig_images = Vec::new();

    for raw in scan_pinimg_urls(&stripped) {
        let lower = raw.to_ascii_lowercase();
        if lower.contains("/videos/") && lower.ends_with(".mp4") {
            push_unique(&mut mp4_urls, raw);
        } else if lower.contains("/videos/") && lower.ends_with(".m3u8") {
            push_unique(&mut m3u8_urls, raw);
        } else if lower.contains("i.pinimg.com/originals/")
            && (lower.ends_with(".jpg")
                || lower.ends_with(".jpeg")
                || lower.ends_with(".png")
                || lower.ends_with(".webp")
                || lower.ends_with(".gif"))
        {
            push_unique(&mut orig_images, raw);
        }
    }

    // `og:image` 해시와 정확히 일치하는 originals URL 을 최우선 선택 (CSS/관련핀/아바타 오선택 방지)
    let matched_orig = og_stem.and_then(|stem| {
        orig_images
            .iter()
            .find(|u| pinimg_stem(u) == Some(stem))
            .cloned()
    });
    let best_pin_image = matched_orig
        .or_else(|| og_image.clone())
        .or_else(|| orig_images.first().cloned());

    // 720p/1080p MP4 우선, HLS 도 360w 저화질보다 마스터·720p 우선 정렬
    mp4_urls.sort_by_key(|u| {
        if u.contains("1080") {
            0
        } else if u.contains("720") {
            1
        } else if u.contains("expMp4") {
            2
        } else {
            3
        }
    });
    m3u8_urls.sort_by_key(|u| {
        if u.contains("_1080") {
            0
        } else if u.contains("_720") {
            1
        } else if !u.contains("_360") && !u.contains("_480") {
            2 // 마스터 플레이리스트
        } else {
            3
        }
    });

    let mut media = Vec::new();
    if !mp4_urls.is_empty() || !m3u8_urls.is_empty() {
        let primary_mp4 = mp4_urls.first().cloned().unwrap_or_default();
        let fallback_mp4s = mp4_urls.into_iter().skip(1).collect();
        let hls = m3u8_urls.into_iter().next();
        let poster = best_pin_image
            .as_deref()
            .and_then(|u| pinterest_image_candidates(u).into_iter().next())
            .or(best_pin_image);
        media.push(IncomingMedia {
            kind: MediaKind::Video,
            url: primary_mp4,
            fallback_urls: fallback_mp4s,
            hls_url: hls,
            poster_url: poster,
            width: None,
            height: None,
        });
    } else if let Some(img) = best_pin_image {
        let mut cands = pinterest_image_candidates(&img);
        if let Some(og) = &og_image {
            for c in pinterest_image_candidates(og) {
                push_unique(&mut cands, c);
            }
        }
        let primary = cands.remove(0);
        media.push(IncomingMedia {
            kind: MediaKind::Photo,
            url: primary,
            fallback_urls: cands,
            hls_url: None,
            poster_url: None,
            width: None,
            height: None,
        });
    }

    if media.is_empty() {
        return Err("핀 페이지에서 이미지·영상을 찾지 못했습니다".into());
    }

    Ok(ResolvedPost {
        source_id: pin_id.to_string(),
        author: String::new(),
        title,
        media,
        raw_meta: None,
    })
}

fn push_unique(v: &mut Vec<String>, s: String) {
    if !v.contains(&s) {
        v.push(s);
    }
}

fn scan_pinimg_urls(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let normalized = text.replace("\\u002F", "/").replace("\\/", "/");
    let mut rest = normalized.as_str();
    while let Some(pos) = rest.find("https://") {
        let slice = &rest[pos..];
        let end = slice
            .find(|c: char| {
                matches!(
                    c,
                    '"' | '\'' | '<' | '>' | ' ' | '\n' | '\r' | '\t' | '\\' | ')' | '}'
                )
            })
            .unwrap_or(slice.len());
        let candidate = &slice[..end];
        if candidate.contains("pinimg.com/") {
            let clean = candidate.split('?').next().unwrap_or(candidate).to_string();
            push_unique(&mut out, clean);
        }
        rest = &slice[end.max(8)..];
    }
    out
}

fn extract_meta_content(html: &str, property: &str) -> Option<String> {
    let needle = format!("property=\"{property}\"");
    let alt_needle = format!("name=\"{property}\"");
    let pos = html.find(&needle).or_else(|| html.find(&alt_needle))?;
    // 정확히 해당 `<meta ...>` 태그 경계 안에서만 content 속성을 읽는다.
    let tag_start = html[..pos].rfind('<')?;
    let tag_end = pos + html[pos..].find('>')?;
    let tag = &html[tag_start..=tag_end];
    let cpos = tag.find("content=\"")?;
    let after = &tag[cpos + 9..];
    let end = after.find('"')?;
    let raw = &after[..end];
    let decoded = raw
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    if decoded.trim().is_empty() {
        None
    } else {
        Some(decoded.trim().to_string())
    }
}

pub fn resolve_pinterest_post(
    client: &dyn HttpFetcher,
    source_id: &str,
    source_url: &str,
    author: &str,
    title: &str,
    incoming_media: Vec<IncomingMedia>,
) -> Result<ResolvedPost, String> {
    let id = extract_pin_id(source_id)
        .or_else(|| extract_pin_id(source_url))
        .unwrap_or_else(|| source_id.trim().to_string());

    let expanded = expand_pinterest_media(incoming_media);
    if !expanded.is_empty() {
        return Ok(ResolvedPost {
            source_id: id,
            author: author.trim().to_string(),
            title: title.trim().to_string(),
            media: expanded,
            raw_meta: None,
        });
    }

    if id.is_empty() {
        return Err(format!(
            "유효한 핀터레스트 핀 ID 를 찾지 못했습니다: {source_url}"
        ));
    }

    let pin_url = format!("https://www.pinterest.com/pin/{id}/");
    let (status, bytes) = fetch_bytes(client, &pin_url, FetchKind::Html)?;
    if status != 200 {
        return Err(format!("핀 페이지 조회 실패 (HTTP {status})"));
    }
    let html = String::from_utf8_lossy(&bytes);
    let mut parsed = parse_pin_html(&html, &id)?;
    if !author.trim().is_empty() {
        parsed.author = author.trim().to_string();
    }
    if !title.trim().is_empty() {
        parsed.title = title.trim().to_string();
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_pin_id_variants() {
        assert_eq!(
            extract_pin_id("https://www.pinterest.com/pin/517562182171820862/").as_deref(),
            Some("517562182171820862")
        );
        assert_eq!(
            extract_pin_id("https://kr.pinterest.com/pin/spaceship--517562182171820862/?mt=login")
                .as_deref(),
            Some("517562182171820862")
        );
        assert_eq!(
            extract_pin_id("517562182171820862").as_deref(),
            Some("517562182171820862")
        );
    }

    #[test]
    fn parses_video_and_image_from_pin_html() {
        let html = r#"
            <html><head>
            <style>.parentButton_E{background-image:url(https://i.pinimg.com/originals/d5/3b/01/d53b014d86a6b6761bf649a0ed813c2b.png)}</style>
            <meta property="og:title" content="Sci-fi HUD Motion">
            <meta property="og:image" content="https://i.pinimg.com/736x/aa/bb/cc/aabbccddeeff1122.jpg">
            </head><body>
            <script>{"url":"https:\/\/v1.pinimg.com\/videos\/mc\/720p\/aa\/bb\/cc\/aabbcc.mp4","hls":"https:\/\/v1.pinimg.com\/videos\/iht\/hls\/aa\/bb\/cc\/aabbcc.m3u8","other":"https:\/\/i.pinimg.com\/originals\/99\/99\/99\/unrelated999999.png","orig":"https:\/\/i.pinimg.com\/originals\/aa\/bb\/cc\/aabbccddeeff1122.jpg"}</script>
            </body></html>
        "#;
        let post = parse_pin_html(html, "123456789").unwrap();
        assert_eq!(post.title, "Sci-fi HUD Motion");
        assert_eq!(post.media.len(), 1);
        assert_eq!(post.media[0].kind, MediaKind::Video);
        assert_eq!(
            post.media[0].url,
            "https://v1.pinimg.com/videos/mc/720p/aa/bb/cc/aabbcc.mp4"
        );
        assert_eq!(
            post.media[0].hls_url.as_deref(),
            Some("https://v1.pinimg.com/videos/iht/hls/aa/bb/cc/aabbcc.m3u8")
        );
        assert_eq!(
            post.media[0].poster_url.as_deref(),
            Some("https://i.pinimg.com/originals/aa/bb/cc/aabbccddeeff1122.jpg")
        );
    }

    #[test]
    fn ignores_pinterest_css_gradient_icon_on_photo_pin() {
        let html = r#"
            <html><head>
            <style>.parentButton_E{background-image:url(https://i.pinimg.com/originals/d5/3b/01/d53b014d86a6b6761bf649a0ed813c2b.png)}</style>
            <meta property="og:title" content="Spaceship Blueprint">
            <meta property="og:image" content="https://i.pinimg.com/736x/e8/b5/0e/e8b50e86617d9a4bfb2ff52f5d84b8f0.jpg">
            </head><body>
            <script>{"icon":"https://i.pinimg.com/originals/d5/3b/01/d53b014d86a6b6761bf649a0ed813c2b.png","pin":"https://i.pinimg.com/originals/e8/b5/0e/e8b50e86617d9a4bfb2ff52f5d84b8f0.png"}</script>
            </body></html>
        "#;
        let post = parse_pin_html(html, "517562182171820862").unwrap();
        assert_eq!(
            post.media[0].url,
            "https://i.pinimg.com/originals/e8/b5/0e/e8b50e86617d9a4bfb2ff52f5d84b8f0.png"
        );
    }

    #[test]
    fn rejects_profile_avatar_and_ui_icon_urls() {
        assert!(is_junk_pinimg_url(
            "https://i.pinimg.com/75x75_RS/96/50/b1/9650b1257608e369b097e159b32063ac.jpg"
        ));
        assert!(is_junk_pinimg_url(
            "https://i.pinimg.com/originals/d5/3b/01/d53b014d86a6b6761bf649a0ed813c2b.png"
        ));
        assert!(!is_junk_pinimg_url(
            "https://i.pinimg.com/originals/93/a0/51/93a0516a9d2b4795afd9b65d5178f006.jpg"
        ));
        let expanded = expand_pinterest_media(vec![IncomingMedia {
            kind: MediaKind::Photo,
            url: "https://i.pinimg.com/75x75_RS/96/50/b1/9650b1257608e369b097e159b32063ac.jpg"
                .into(),
            ..Default::default()
        }]);
        assert!(
            expanded.is_empty(),
            "avatar URL must be rejected so pin HTML fallback runs"
        );
    }
}
