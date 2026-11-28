//! 안전한 HTTPS 스트리밍 다운로더 (호스트 화이트리스트 + 재시도 + 크기 제한).

use std::io::{Read, Write};
use std::time::Duration;

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const JSON_TIMEOUT: Duration = Duration::from_secs(25);
pub const MEDIA_TIMEOUT: Duration = Duration::from_secs(240);
pub const RETRY_DELAYS: [Duration; 2] = [Duration::from_millis(800), Duration::from_secs(2)];

pub const JSON_MAX_BYTES: u64 = 8 * 1024 * 1024;
pub const MEDIA_MAX_BYTES: u64 = 512 * 1024 * 1024;

const EXACT_ALLOWED_HOSTS: [&str; 6] = [
    "cdn.syndication.twimg.com",
    "pbs.twimg.com",
    "video.twimg.com",
    "ton.twimg.com",
    "api.fxtwitter.com",
    "api.vxtwitter.com",
];

const SUFFIX_ALLOWED_HOSTS: [&str; 4] = [
    ".pinimg.com",
    ".pinterest.com",
    ".pinterest.co.kr",
    ".pinterest.jp",
];

const EXACT_PIN_HOSTS: [&str; 3] = ["pinterest.com", "pinterest.co.kr", "pinterest.jp"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchKind {
    Json,
    Html,
    Media,
}

impl FetchKind {
    pub fn timeout(self) -> Duration {
        match self {
            FetchKind::Json | FetchKind::Html => JSON_TIMEOUT,
            FetchKind::Media => MEDIA_TIMEOUT,
        }
    }

    pub fn max_bytes(self) -> u64 {
        match self {
            FetchKind::Json | FetchKind::Html => JSON_MAX_BYTES,
            FetchKind::Media => MEDIA_MAX_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    DisallowedHost(String),
    Timeout,
    Network(String),
    Sink(String),
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetError::DisallowedHost(u) => write!(f, "허용되지 않은 호스트: {u}"),
            NetError::Timeout => write!(f, "요청 시간 초과"),
            NetError::Network(m) => write!(f, "네트워크 오류: {m}"),
            NetError::Sink(m) => write!(f, "쓰기 오류: {m}"),
        }
    }
}

pub trait HttpFetcher {
    fn get(&self, url: &str, kind: FetchKind, sink: &mut dyn Write) -> Result<u16, NetError>;
}

/// URL 의 호스트가 안전한 허용 목록에 속하는지 검사한다.
/// - 프로덕션에서는 오직 `https://` + 포트 없음 + `@` 없음 + 허용 도메인만 통과.
/// - `allow_loopback` 이 켜진 테스트 모드에서는 `http://127.0.0.1:<port>/...` 도 허용.
pub fn url_allowed(url: &str, allow_loopback: bool) -> bool {
    if allow_loopback {
        if let Some(rest) = url.strip_prefix("http://127.0.0.1:") {
            let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            let port = &rest[..end];
            if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
                return true;
            }
        }
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let auth = &rest[..end];
    if auth.is_empty() || auth.contains('@') || auth.contains(':') {
        return false;
    }
    let lower = auth.to_ascii_lowercase();
    if EXACT_ALLOWED_HOSTS.iter().any(|h| *h == lower) {
        return true;
    }
    if EXACT_PIN_HOSTS.iter().any(|h| *h == lower) {
        return true;
    }
    SUFFIX_ALLOWED_HOSTS
        .iter()
        .any(|suf| lower.ends_with(suf) && lower.len() > suf.len() && !lower.starts_with('.'))
}

pub struct UreqClient {
    agent: ureq::Agent,
    allow_loopback: bool,
}

impl UreqClient {
    pub fn new(allow_loopback: bool) -> Self {
        let cfg = ureq::Agent::config_builder()
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .http_status_as_error(false)
            .max_redirects(0)
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
            .build();
        Self {
            agent: cfg.into(),
            allow_loopback,
        }
    }
}

impl HttpFetcher for UreqClient {
    fn get(&self, url: &str, kind: FetchKind, sink: &mut dyn Write) -> Result<u16, NetError> {
        let mut current = url.to_string();
        for _hop in 0..4 {
            if !url_allowed(&current, self.allow_loopback) {
                return Err(NetError::DisallowedHost(current));
            }
            let mut req = self.agent.get(&current);
            if current.contains("pinimg.com") || current.contains("pinterest.") {
                req = req.header("Referer", "https://www.pinterest.com/");
            } else if current.contains("twimg.com") {
                req = req.header("Referer", "https://x.com/");
            }
            let resp = req
                .config()
                .timeout_global(Some(kind.timeout()))
                .build()
                .call()
                .map_err(|e| match e {
                    ureq::Error::Timeout(_) => NetError::Timeout,
                    other => NetError::Network(other.to_string()),
                })?;
            let status = resp.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) {
                    if let Some(next) = resolve_redirect(&current, loc) {
                        current = next;
                        continue;
                    }
                }
                return Ok(status);
            }
            if status != 200 {
                return Ok(status);
            }
            let mut body = resp.into_body();
            let mut reader = body.with_config().limit(kind.max_bytes()).reader();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        sink.write_all(&buf[..n])
                            .map_err(|e| NetError::Sink(e.to_string()))?;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                        return Err(NetError::Timeout);
                    }
                    Err(e) => return Err(NetError::Network(e.to_string())),
                }
            }
            return Ok(200);
        }
        Err(NetError::Network("리다이렉트 횟수 초과".into()))
    }
}

fn resolve_redirect(base: &str, loc: &str) -> Option<String> {
    if loc.starts_with("https://") || loc.starts_with("http://") {
        return Some(loc.to_string());
    }
    if loc.starts_with('/') {
        let scheme_end = base.find("://")? + 3;
        let path_start = base[scheme_end..]
            .find('/')
            .map(|i| scheme_end + i)
            .unwrap_or(base.len());
        return Some(format!("{}{loc}", &base[..path_start]));
    }
    None
}

/// 5xx 또는 일시적 네트워크 오류 시 짧은 백오프로 최대 2회 재시도.
pub fn fetch_with_retry<S: Write>(
    client: &dyn HttpFetcher,
    url: &str,
    kind: FetchKind,
    fresh: &mut dyn FnMut() -> Result<S, String>,
) -> Result<(u16, S), String> {
    let mut attempt = 0usize;
    loop {
        let mut sink = fresh()?;
        let reason = match client.get(url, kind, &mut sink) {
            Ok(200) => return Ok((200, sink)),
            Ok(st) if st >= 500 || st == 429 => format!("HTTP {st}"),
            Ok(st) => return Ok((st, sink)),
            Err(NetError::DisallowedHost(u)) => return Err(format!("허용되지 않은 호스트: {u}")),
            Err(NetError::Sink(m)) => return Err(format!("쓰기 오류: {m}")),
            Err(NetError::Timeout) => "시간 초과".to_string(),
            Err(NetError::Network(m)) => format!("네트워크 오류: {m}"),
        };
        drop(sink);
        match RETRY_DELAYS.get(attempt) {
            Some(d) => {
                std::thread::sleep(*d);
                attempt += 1;
            }
            None => return Err(format!("{reason} (재시도 {attempt}회 실패)")),
        }
    }
}

pub fn fetch_bytes(
    client: &dyn HttpFetcher,
    url: &str,
    kind: FetchKind,
) -> Result<(u16, Vec<u8>), String> {
    fetch_with_retry(client, url, kind, &mut || Ok(Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_blocks_ssrf_and_allows_x_pinterest() {
        assert!(url_allowed(
            "https://pbs.twimg.com/media/A.jpg?name=orig",
            false
        ));
        assert!(url_allowed(
            "https://video.twimg.com/ext_tw_video/1/vid/a.mp4",
            false
        ));
        assert!(url_allowed(
            "https://cdn.syndication.twimg.com/tweet-result?id=1&token=a",
            false
        ));
        assert!(url_allowed("https://api.fxtwitter.com/status/123", false));
        assert!(url_allowed(
            "https://i.pinimg.com/originals/aa/bb/cc/x.png",
            false
        ));
        assert!(url_allowed(
            "https://v1.pinimg.com/videos/iht/hls/aa/bb/cc/x.m3u8",
            false
        ));
        assert!(url_allowed("https://www.pinterest.com/pin/12345/", false));
        assert!(url_allowed("https://kr.pinterest.com/pin/12345/", false));

        assert!(!url_allowed("http://i.pinimg.com/originals/a.jpg", false));
        assert!(!url_allowed("https://evil.com/a.jpg", false));
        assert!(!url_allowed("https://i.pinimg.com.evil.com/a.jpg", false));
        assert!(!url_allowed("https://i.pinimg.com@evil.com/a.jpg", false));
        assert!(!url_allowed("https://i.pinimg.com:8443/a.jpg", false));
        assert!(!url_allowed("http://127.0.0.1:8080/a.jpg", false));
        assert!(url_allowed("http://127.0.0.1:8080/a.jpg", true));
        assert!(!url_allowed("http://127.0.0.1:8080@evil.com/a.jpg", true));
    }
}
