//! `refserve` 의 본체: HTTP Range 를 지원하는 정적 파일 서버.
//!
//! 판단(Range 해석·경로 해석·Content-Type·요청 머리 해석)은 순수 함수이고,
//! 소켓·파일 입출력은 [`serve`] 와 [`handle_connection`] 에만 있다.
//!
//! Range 규칙(하나로 정함): `bytes=a-b`, `bytes=a-`, `bytes=-n` 만 해석한다.
//! 구간이 여럿이면 **첫 구간만** 쓴다. 문법이 틀렸거나 `bytes` 가 아닌 단위면
//! 머리글을 무시하고 전체(200)를 돌려준다. 문법은 맞는데 파일 밖이면 416.

use std::fmt::Write as _;
use std::fs::{self, File};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::{encode_path, escape_html};

/// 요청 머리 최대 크기.
pub const MAX_HEAD_BYTES: usize = 16 * 1024;
/// 동시에 도는 연결 수 상한.
pub const MAX_CONNECTIONS: usize = 64;
/// 소켓 읽기 제한시간.
pub const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// 소켓 쓰기 제한시간.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(60);
/// 파일을 흘려보내는 조각 크기.
pub const CHUNK: usize = 64 * 1024;

/// Range 해석 결과.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeSpec {
    /// 머리글 없음·무시할 꼴: 전체를 200 으로.
    Full,
    /// 맞는 구간(양 끝 포함, 파일 안으로 잘라 둠): 206.
    Partial { start: u64, end: u64 },
    /// 파일 밖: 416.
    Unsatisfiable,
}

/// 경로를 거부하는 이유.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathReject {
    /// 퍼센트 디코딩·UTF-8 이 틀림(400).
    Malformed,
    /// `..`·역슬래시·NUL·드라이브 문자 등(403).
    Forbidden,
}

/// 해석한 요청 머리.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestHead {
    pub method: String,
    pub target: String,
    pub range: Option<String>,
    pub host: Option<String>,
    pub token: Option<String>,
}

/// 브라우저에 넣는 갤러리 표식 머리글 이름.
pub const GALLERY_IDENTITY_HEADER: &str = "X-RefClip-Server";
/// 갤러리 표식 값.
pub const GALLERY_IDENTITY_VALUE: &str = "refclip-gallery";
/// `index.html` 안에 넣는 표식 메타 이름.
pub const GALLERY_META_NAME: &str = "refclip-gallery";

/// `Range` 머리글 값을 파일 길이에 맞춰 해석한다.
pub fn parse_range(header: Option<&str>, len: u64) -> RangeSpec {
    let Some(h) = header else {
        return RangeSpec::Full;
    };
    let Some((unit, spec)) = h.trim().split_once('=') else {
        return RangeSpec::Full;
    };
    if !unit.trim().eq_ignore_ascii_case("bytes") {
        return RangeSpec::Full;
    }
    let first = spec.split(',').next().unwrap_or("").trim();
    let Some((a, b)) = first.split_once('-') else {
        return RangeSpec::Full;
    };
    let (a, b) = (a.trim(), b.trim());
    let digits = |t: &str| t.bytes().all(|c| c.is_ascii_digit());
    if (a.is_empty() && b.is_empty()) || !digits(a) || !digits(b) {
        return RangeSpec::Full;
    }
    if a.is_empty() {
        let Ok(n) = b.parse::<u64>() else {
            return RangeSpec::Full;
        };
        if n == 0 || len == 0 {
            return RangeSpec::Unsatisfiable;
        }
        return RangeSpec::Partial {
            start: len.saturating_sub(n),
            end: len - 1,
        };
    }
    let Ok(start) = a.parse::<u64>() else {
        return RangeSpec::Full;
    };
    let end_req = if b.is_empty() {
        None
    } else {
        match b.parse::<u64>() {
            Ok(e) => Some(e),
            Err(_) => return RangeSpec::Full,
        }
    };
    if matches!(end_req, Some(e) if e < start) {
        return RangeSpec::Full;
    }
    if start >= len {
        return RangeSpec::Unsatisfiable;
    }
    let end = end_req.map_or(len - 1, |e| e.min(len - 1));
    RangeSpec::Partial { start, end }
}

/// `Host` 머리글 값이 이 서버 자신(`127.0.0.1:<port>`·`localhost:<port>`)을 가리키는지.
///
/// DNS 리바인딩을 막으려고 낯선 `Host`는 403으로 거른다. 포트를 모르면(`port == 0`)
/// 루프백 호스트 이름만 검사하고, 포트가 있으면 정확히 같은 포트만 받는다.
pub fn host_allowed(host: &str, port: u16) -> bool {
    let host = host.trim();
    let (name, port_part) = match host.rsplit_once(':') {
        Some((n, p)) if !p.is_empty() => (n, Some(p)),
        _ => (host, None),
    };
    let name = name.trim();
    let base_ok = name.eq_ignore_ascii_case("127.0.0.1") || name.eq_ignore_ascii_case("localhost");
    if !base_ok {
        return false;
    }
    match (port_part, port) {
        (None, 0) => true,
        (None, _) => false,
        (Some(p), want) => match p.parse::<u16>() {
            Ok(got) => want == 0 || got == want,
            Err(_) => false,
        },
    }
}

static SESSION_TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

/// 이번 실행에만 쓰는 짧은 세션 토큰(16진수 32자). 밖에서 예측할 수 없고,
/// 서버가 새로 뜰 때마다 새로 만든다.
pub fn new_session_token() -> String {
    let seq = SESSION_TOKEN_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    hasher.write_u128(now);
    hasher.write_u32(std::process::id());
    hasher.write_u64(seq);
    let a = hasher.finish();
    let mut hasher2 = std::collections::hash_map::RandomState::new().build_hasher();
    hasher2.write_u64(a);
    hasher2.write_u128(now.rotate_left(17));
    hasher2.write_u64(seq.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let b = hasher2.finish();
    format!("{a:016x}{b:016x}")
}

/// 순수 Rust RFC 6234 SHA-256 (외부 크레이트 무의존).
fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = input.to_vec();
    let bit_len = (msg.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for block in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, ch) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*ch);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h = [
            h[0].wrapping_add(a),
            h[1].wrapping_add(b),
            h[2].wrapping_add(c),
            h[3].wrapping_add(d),
            h[4].wrapping_add(e),
            h[5].wrapping_add(f),
            h[6].wrapping_add(g),
            h[7].wrapping_add(hh),
        ];
    }
    let mut out = String::with_capacity(64);
    for word in h {
        let _ = write!(out, "{word:08x}");
    }
    out
}

/// Native Host 와 `refserve` 간 독립 신뢰 근거: 디스크 세션 비밀(`identity_secret`)과
/// 챌린지(`nonce`)로 `/__refclip/identity?nonce=...` 응답 증명을 만든다 (`P1-R2-04`).
pub fn compute_identity_proof(identity_secret: &str, nonce: &str) -> String {
    sha256_hex(format!("refclip-identity:{identity_secret}:{nonce}").as_bytes())
}

/// 루트 폴더에 저장되는 숨김 세션 파일 이름(HTTP 요청으로는 항상 403 차단).
pub const SERVE_SESSION_FILE: &str = ".refclip_serve_session.json";

fn constant_time_str_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let len = ab.len().max(bb.len());
    let mut diff: u8 = if ab.len() == bb.len() { 0 } else { 1 };
    for i in 0..len {
        let x = *ab.get(i).unwrap_or(&0);
        let y = *bb.get(i).unwrap_or(&0);
        diff |= x ^ y;
    }
    diff == 0 && !ab.is_empty()
}

fn query_param<'a>(target: &'a str, key: &str) -> Option<&'a str> {
    let (_, query) = target.split_once('?')?;
    let query = query.split('#').next().unwrap_or(query);
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v);
            }
        }
    }
    None
}

/// `index.html` 머리에 넣을 갤러리 표식/세션 토큰 메타 태그.
///
/// 확장 `gallery-bridge.js`는 이 표식이 있을 때만 동작하고, 변경 요청에는
/// 이 토큰을 함께 보낸다.
pub fn gallery_meta_markup(token: &str, port: u16) -> String {
    format!(
        "<meta name=\"{GALLERY_META_NAME}\" content=\"{}\">\n\
         <meta name=\"refclip-session\" content=\"{}\">\n\
         <meta name=\"refclip-port\" content=\"{port}\">\n",
        escape_html(GALLERY_IDENTITY_VALUE),
        escape_html(token)
    )
}

/// 요청 대상(`/a/b?x#y`)을 뿌리 아래 경로로 바꾼다. 파일 시스템은 건드리지 않는다.
pub fn resolve_path(root: &Path, target: &str) -> Result<PathBuf, PathReject> {
    let path = target.split(['?', '#']).next().unwrap_or("");
    if !path.starts_with('/') {
        return Err(PathReject::Malformed);
    }
    let bytes = path.as_bytes();
    let mut decoded: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3).ok_or(PathReject::Malformed)?;
            let hex = std::str::from_utf8(hex).map_err(|_| PathReject::Malformed)?;
            let v = u8::from_str_radix(hex, 16).map_err(|_| PathReject::Malformed)?;
            decoded.push(v);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let text = String::from_utf8(decoded).map_err(|_| PathReject::Malformed)?;
    let mut out = root.to_path_buf();
    for seg in text.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        let bad = seg == ".."
            || seg.starts_with('.')
            || seg.contains(['\\', '\0', ':'])
            || seg.ends_with('.')
            || seg.ends_with(' ');
        if bad {
            return Err(PathReject::Forbidden);
        }
        out.push(seg);
    }
    Ok(out)
}

/// 확장자별 Content-Type.
pub fn content_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "txt" | "md" | "tsv" => "text/plain; charset=utf-8",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// 요청 머리 바이트(끝 빈 줄 미포함)를 해석한다.
pub fn parse_head(head: &[u8]) -> Result<RequestHead, &'static str> {
    let text = std::str::from_utf8(head).map_err(|_| "머리가 UTF-8 이 아님")?;
    let mut lines = text.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("요청 줄이 틀림");
    };
    if method.is_empty() || target.is_empty() || !version.starts_with("HTTP/1.") {
        return Err("요청 줄이 틀림");
    }
    let mut range = None;
    let mut host = None;
    let mut token = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            if key.eq_ignore_ascii_case("range") {
                range = Some(v.trim().to_string());
            } else if key.eq_ignore_ascii_case("host") {
                host = Some(v.trim().to_string());
            } else if key.eq_ignore_ascii_case("x-refclip-session") {
                token = Some(v.trim().to_string());
            }
        }
    }
    Ok(RequestHead {
        method: method.to_string(),
        target: target.to_string(),
        range,
        host,
        token,
    })
}

/// 머리 끝(`\r\n\r\n`) 직전 위치(머리 길이)를 찾는다.
pub fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// 연결 수 세는 문.
struct Gate {
    count: Mutex<usize>,
    cv: Condvar,
}

struct Permit(Arc<Gate>);

impl Drop for Permit {
    fn drop(&mut self) {
        let mut n = self.0.count.lock().unwrap_or_else(|e| e.into_inner());
        *n = n.saturating_sub(1);
        self.0.cv.notify_one();
    }
}

fn acquire(gate: &Arc<Gate>, max: usize) -> Permit {
    let mut n = gate.count.lock().unwrap_or_else(|e| e.into_inner());
    while *n >= max {
        n = gate.cv.wait(n).unwrap_or_else(|e| e.into_inner());
    }
    *n += 1;
    Permit(Arc::clone(gate))
}

struct ServeSessionGuard {
    path: PathBuf,
    identity_secret: String,
}

impl Drop for ServeSessionGuard {
    fn drop(&mut self) {
        if let Ok(cur) = fs::read_to_string(&self.path) {
            if cur.contains(&self.identity_secret) {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

fn write_serve_session_file(
    root: &Path,
    port: u16,
    identity_secret: &str,
    page_token: &str,
) -> io::Result<ServeSessionGuard> {
    let path = root.join(SERVE_SESSION_FILE);
    let tmp = root.join(format!(".refclip_serve_session.tmp.{}", std::process::id()));
    let body = format!(
        "{{\"port\":{port},\"identity_secret\":\"{identity_secret}\",\"page_token\":\"{page_token}\",\"pid\":{}}}\n",
        std::process::id()
    );
    fs::write(&tmp, body.as_bytes())?;
    if let Err(e) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(ServeSessionGuard {
        path,
        identity_secret: identity_secret.to_string(),
    })
}

fn canonical_rel_allowed(root: &Path, real: &Path) -> bool {
    let Ok(rel) = real.strip_prefix(root) else {
        return false;
    };
    !rel.components().any(|c| {
        matches!(
            c,
            std::path::Component::Normal(s)
                if s.to_str().is_some_and(|n| n.starts_with('.'))
                    || s.to_string_lossy().starts_with('.')
        )
    })
}

fn active_web_security_headers(path: &Path) -> Vec<(&'static str, String)> {
    let is_active = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            let lower = ext.to_ascii_lowercase();
            matches!(
                lower.as_str(),
                "html" | "htm" | "xhtml" | "svg" | "js" | "mjs"
            )
        });
    if is_active {
        vec![
            ("Content-Security-Policy", "sandbox".to_string()),
            ("X-Frame-Options", "DENY".to_string()),
            ("Cross-Origin-Resource-Policy", "same-origin".to_string()),
        ]
    } else {
        vec![]
    }
}

fn is_approved_root_gallery(root: &Path, real_file: &Path) -> bool {
    real_file.parent() == Some(root)
        && real_file
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "00_모아보기.html" || n == "index.html")
}

/// 수신 루프. 연결마다 스레드 하나, 동시 연결은 `max_conns` 까지.
/// 돌려주는 때는 `accept` 가 복구 불가 오류를 낼 때뿐이다.
pub fn serve(listener: TcpListener, root: PathBuf, max_conns: usize) -> io::Result<()> {
    let listener = Arc::new(listener);
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let root = Arc::new(fs::canonicalize(&root)?);
    let identity_secret = Arc::new(new_session_token());
    let page_token = Arc::new(new_session_token());
    let _session_guard = write_serve_session_file(&root, port, &identity_secret, &page_token)?;
    let gate = Arc::new(Gate {
        count: Mutex::new(0),
        cv: Condvar::new(),
    });
    let max = max_conns.max(1);
    for conn in listener.incoming() {
        let stream = match conn {
            Ok(s) => s,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionAborted | io::ErrorKind::Interrupted
                ) =>
            {
                continue
            }
            Err(e) => return Err(e),
        };
        let permit = acquire(&gate, max);
        let root = Arc::clone(&root);
        let identity_secret = Arc::clone(&identity_secret);
        let page_token = Arc::clone(&page_token);
        thread::spawn(move || {
            let _permit = permit;
            let _ = handle_connection(stream, &root, port, &identity_secret, &page_token);
        });
    }
    Ok(())
}

/// 요청 하나를 처리할 때 필요한 서버 신원.
#[derive(Clone, Copy)]
struct ServerIdentity<'a> {
    /// 이 서버가 실제로 열린 포트(`0` 이면 포트 검사를 느슨하게).
    port: u16,
    /// 디스크·서버 간 챌린지 증명 전용 비밀 (`/__refclip/identity`).
    identity_secret: &'a str,
    /// 승인된 루트 갤러리 HTML 에만 주입하는 브릿지 세션 토큰 (`/__refclip/verify`).
    page_token: &'a str,
}

struct Response {
    status: u16,
    reason: &'static str,
    headers: Vec<(&'static str, String)>,
}

fn write_head(out: &mut impl Write, r: &Response) -> io::Result<()> {
    let mut s = String::new();
    let _ = write!(s, "HTTP/1.1 {} {}\r\n", r.status, r.reason);
    for (k, v) in &r.headers {
        let _ = write!(s, "{k}: {v}\r\n");
    }
    s.push_str("Connection: close\r\n\r\n");
    out.write_all(s.as_bytes())
}

fn simple(
    status: u16,
    reason: &'static str,
    extra: Vec<(&'static str, String)>,
    body: &str,
    head_only: bool,
    out: &mut impl Write,
) -> io::Result<()> {
    let mut headers = vec![
        ("Content-Type", "text/plain; charset=utf-8".to_string()),
        ("Content-Length", body.len().to_string()),
    ];
    headers.extend(extra);
    write_head(
        out,
        &Response {
            status,
            reason,
            headers,
        },
    )?;
    if !head_only {
        out.write_all(body.as_bytes())?;
    }
    Ok(())
}

/// 머리 길이가 상한 안인지. 끝 위치(`find_head_end` 결과)는 `\r\n\r\n` 앞까지라
/// 바이트 수 그대로다. 넘으면 431을 위해 `false`.
pub fn head_within_limit(end: usize) -> bool {
    end <= MAX_HEAD_BYTES
}

fn read_head(stream: &mut TcpStream) -> Result<Vec<u8>, u16> {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut tmp = [0u8; 2048];
    loop {
        // 먼저 끝(`\r\n\r\n`)을 찾고, 그 길이가 상한 안일 때만 잘라 돌려준다.
        // (자르기 전에 크기 검사를 하므로 상한을 넘긴 머리는 슬라이스하지 않는다.)
        if let Some(end) = find_head_end(&buf) {
            if !head_within_limit(end) {
                return Err(431);
            }
            buf.truncate(end);
            return Ok(buf);
        }
        // 아직 끝이 없는데 이미 상한을 넘겼으면 더 읽지 않고 431.
        if buf.len() > MAX_HEAD_BYTES {
            return Err(431);
        }
        match stream.read(&mut tmp) {
            Ok(0) => return Err(400),
            Ok(n) => {
                // 한 번에 상한을 훌쩍 넘겨 받아도 버퍼가 무한정 커지지 않게 자른다.
                let room = MAX_HEAD_BYTES.saturating_add(4) - buf.len();
                if room == 0 {
                    return Err(431);
                }
                let take = n.min(room);
                buf.extend_from_slice(&tmp[..take]);
                if take < n {
                    return Err(431);
                }
            }
            Err(_) => return Err(408),
        }
    }
}

/// 연결 하나를 처리한다. 끝나면 쓰기 쪽을 닫는다.
pub fn handle_connection(
    mut stream: TcpStream,
    root: &Path,
    port: u16,
    identity_secret: &str,
    page_token: &str,
) -> io::Result<()> {
    stream.set_read_timeout(Some(READ_TIMEOUT))?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let result = respond(
        &mut stream,
        root,
        ServerIdentity {
            port,
            identity_secret,
            page_token,
        },
    );
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
    result
}

fn respond(stream: &mut TcpStream, root: &Path, id: ServerIdentity<'_>) -> io::Result<()> {
    let head = match read_head(stream) {
        Ok(h) => h,
        Err(431) => {
            return simple(
                431,
                "Request Header Fields Too Large",
                vec![],
                "머리가 너무 큽니다\n",
                false,
                stream,
            )
        }
        Err(408) => return Ok(()),
        Err(_) => return simple(400, "Bad Request", vec![], "잘못된 요청\n", false, stream),
    };
    let req = match parse_head(&head) {
        Ok(r) => r,
        Err(_) => return simple(400, "Bad Request", vec![], "잘못된 요청\n", false, stream),
    };
    // DNS 리바인딩 차단: `Host`가 이 서버(루프백:포트)가 아니면 403.
    if !req
        .host
        .as_deref()
        .is_some_and(|h| host_allowed(h, id.port))
    {
        return simple(
            403,
            "Forbidden",
            vec![],
            "허용되지 않는 Host\n",
            false,
            stream,
        );
    }
    // 화면 표시용 신원 머리글(브릿지가 자기 신원을 확인하는 데 쓴다).
    let identity = vec![(GALLERY_IDENTITY_HEADER, GALLERY_IDENTITY_VALUE.to_string())];
    let head_only = match req.method.as_str() {
        "GET" => false,
        "HEAD" => true,
        _ => {
            return simple(
                405,
                "Method Not Allowed",
                vec![("Allow", "GET, HEAD".to_string())],
                "GET·HEAD 만 됩니다\n",
                false,
                stream,
            );
        }
    };
    let raw_path = req.target.split(['?', '#']).next().unwrap_or("/");
    // P1-06 / P1-R2-04: native host가 `GET /__refclip/identity?nonce=...` 로 실제 RefClip 서버 및 디스크 비밀 보유를 검증한다.
    if raw_path == "/__refclip/identity" {
        let nonce = query_param(&req.target, "nonce").unwrap_or("").trim();
        let body = if !nonce.is_empty()
            && nonce.len() <= 128
            && nonce
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            let proof = compute_identity_proof(id.identity_secret, nonce);
            format!("{{\"ok\":true,\"service\":\"refclip-gallery\",\"proof\":\"{proof}\"}}\n")
        } else {
            "{\"ok\":true,\"service\":\"refclip-gallery\"}\n".to_string()
        };
        return write_json_endpoint(stream, 200, "OK", &body, head_only, &identity);
    }
    // P2-04: 확장 background 가 페이지 메타의 refclip-session 토큰 진위를 검증한다.
    if raw_path == "/__refclip/verify" {
        let supplied = query_param(&req.target, "token").unwrap_or("");
        if constant_time_str_eq(supplied, id.page_token) {
            return write_json_endpoint(stream, 200, "OK", "{\"ok\":true}\n", head_only, &identity);
        }
        return write_json_endpoint(
            stream,
            403,
            "Forbidden",
            "{\"ok\":false}\n",
            head_only,
            &identity,
        );
    }
    let path = match resolve_path(root, &req.target) {
        Ok(p) => p,
        Err(PathReject::Malformed) => {
            return simple(
                400,
                "Bad Request",
                vec![],
                "잘못된 경로\n",
                head_only,
                stream,
            )
        }
        Err(PathReject::Forbidden) => {
            return simple(
                403,
                "Forbidden",
                vec![],
                "허용되지 않는 경로\n",
                head_only,
                stream,
            )
        }
    };
    // 심볼릭 링크·정션으로 뿌리 밖 또는 숨김 도트파일을 가리키는지 정규화 후 재확인한다 (`P1-R2-04`).
    let real = match fs::canonicalize(&path) {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return simple(404, "Not Found", vec![], "없는 파일\n", head_only, stream)
        }
        Err(_) => return simple(403, "Forbidden", vec![], "열 수 없음\n", head_only, stream),
    };
    if !canonical_rel_allowed(root, &real) {
        return simple(
            403,
            "Forbidden",
            vec![],
            "허용되지 않는 경로\n",
            head_only,
            stream,
        );
    }
    let meta = match fs::metadata(&real) {
        Ok(m) => m,
        Err(_) => return simple(404, "Not Found", vec![], "없는 파일\n", head_only, stream),
    };
    let url_path = req
        .target
        .split(['?', '#'])
        .next()
        .unwrap_or("/")
        .to_string();
    if meta.is_dir() {
        if !url_path.ends_with('/') {
            return simple(
                301,
                "Moved Permanently",
                vec![("Location", format!("{url_path}/"))],
                "",
                head_only,
                stream,
            );
        }
        // `index.html` 도 정션·심볼릭 링크로 뿌리 밖이나 도트파일을 가리킬 수 있다.
        let index = real.join("index.html");
        if let Ok(real_index) = fs::canonicalize(&index) {
            if !canonical_rel_allowed(root, &real_index) {
                return simple(
                    403,
                    "Forbidden",
                    vec![],
                    "허용되지 않는 경로\n",
                    head_only,
                    stream,
                );
            }
            if real_index.is_file() {
                // P1-R2-04: 정규화된 실제 index 파일 자체가 승인된 루트 파일일 때만 토큰 메타를 주입한다.
                // (루트 index.html 이 하위 폴더 문서를 가리키는 별칭/심볼릭 링크이면 sandbox 파일로 내린다.)
                if real == *root && is_approved_root_gallery(root, &real_index) {
                    return send_index_with_marker(
                        stream,
                        &real_index,
                        req.range.as_deref(),
                        head_only,
                        id.page_token,
                        id.port,
                        &identity,
                    );
                }
                return send_file(
                    stream,
                    &real_index,
                    req.range.as_deref(),
                    head_only,
                    &identity,
                );
            }
        }
        return send_listing(stream, &real, &url_path, head_only, &identity);
    }
    // P1-06: native host가 직접 여는 루트 `/00_모아보기.html` 및 `/index.html` 요청에도
    // 갤러리 표식 + 세션 토큰 메타를 주입한다.
    if is_approved_root_gallery(root, &real) {
        return send_index_with_marker(
            stream,
            &real,
            req.range.as_deref(),
            head_only,
            id.page_token,
            id.port,
            &identity,
        );
    }
    send_file(stream, &real, req.range.as_deref(), head_only, &identity)
}

fn write_json_endpoint(
    stream: &mut TcpStream,
    status: u16,
    reason: &'static str,
    body: &str,
    head_only: bool,
    extra: &[(&'static str, String)],
) -> io::Result<()> {
    let mut headers = vec![
        (
            "Content-Type",
            "application/json; charset=utf-8".to_string(),
        ),
        ("Content-Length", body.len().to_string()),
        ("Cache-Control", "no-store".to_string()),
    ];
    headers.extend(extra.iter().cloned());
    write_head(
        stream,
        &Response {
            status,
            reason,
            headers,
        },
    )?;
    if !head_only {
        stream.write_all(body.as_bytes())?;
    }
    Ok(())
}

/// `index.html` 을 보낸다. Range 가 없을 때만 갤러리 표식(정체성 머리 + 세션 토큰
/// 메타)을 끼워 넣는다. 파일이 `MAX_MARKER_BYTES` 보다 크면 그냥 원본을 보낸다.
fn send_index_with_marker(
    stream: &mut TcpStream,
    path: &Path,
    range: Option<&str>,
    head_only: bool,
    token: &str,
    port: u16,
    extra: &[(&'static str, String)],
) -> io::Result<()> {
    if range.is_some() {
        return send_file(stream, path, range, head_only, extra);
    }
    let raw = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return simple(404, "Not Found", vec![], "없는 파일\n", head_only, stream)
        }
        Err(_) => return simple(403, "Forbidden", vec![], "열 수 없음\n", head_only, stream),
    };
    if raw.len() > MAX_MARKER_BYTES {
        return send_file(stream, path, None, head_only, extra);
    }
    let html = String::from_utf8_lossy(&raw);
    let mut body = String::with_capacity(html.len() + 196);
    let markup = gallery_meta_markup(token, port);
    // 표식 meta 는 서버가 실제로 연 포트(refclip-port)를 담는다. `<head>` 안에 넣어야
    // 확장 브릿지가 문서 파싱 단계에서 바로 읽는다(없으면 `<html>` 바로 뒤).
    let head_open = html.to_ascii_lowercase().find("<head>");
    let anchor = head_open.or_else(|| html.to_ascii_lowercase().find("<head "));
    if let Some(pos) = anchor {
        let close = html[pos..]
            .find('>')
            .map(|i| pos + i + 1)
            .unwrap_or(html.len());
        body.push_str(&html[..close]);
        body.push('\n');
        body.push_str(&markup);
        body.push_str(&html[close..]);
    } else if let Some(pos) = html.to_ascii_lowercase().find("<html") {
        let after = html[pos..]
            .find('>')
            .map(|i| pos + i + 1)
            .unwrap_or(html.len());
        body.push_str(&html[..after]);
        body.push('\n');
        body.push_str(&markup);
        body.push_str(&html[after..]);
    } else {
        body.push_str(&markup);
        body.push_str(&html);
    }
    let mut headers = vec![
        ("Content-Type", "text/html; charset=utf-8".to_string()),
        ("Content-Length", body.len().to_string()),
        ("Accept-Ranges", "bytes".to_string()),
        ("Cache-Control", "no-store".to_string()),
        ("X-Frame-Options", "DENY".to_string()),
        (
            "Content-Security-Policy",
            "frame-ancestors 'none'".to_string(),
        ),
    ];
    headers.extend(extra.iter().cloned());
    write_head(
        stream,
        &Response {
            status: 200,
            reason: "OK",
            headers,
        },
    )?;
    if !head_only {
        stream.write_all(body.as_bytes())?;
    }
    Ok(())
}

/// 이 크기까지만 `index.html` 을 통째로 읽어 표식을 끼운다(너무 큰 파일은 그대로 흘려보낸다).
const MAX_MARKER_BYTES: usize = 8 * 1024 * 1024;

fn send_listing(
    stream: &mut TcpStream,
    dir: &Path,
    url_path: &str,
    head_only: bool,
    extra: &[(&'static str, String)],
) -> io::Result<()> {
    let mut entries: Vec<(String, bool)> = Vec::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let is_dir = e.path().is_dir();
        entries.push((name, is_dir));
    }
    entries.sort();
    let title = escape_html(url_path);
    let mut html = format!(
        "<!doctype html><html lang=\"ko\"><meta charset=\"utf-8\"><title>{title}</title><h1>{title}</h1><ul>\n"
    );
    if url_path != "/" {
        html.push_str("<li><a href=\"../\">../</a></li>\n");
    }
    for (name, is_dir) in &entries {
        let suffix = if *is_dir { "/" } else { "" };
        let _ = writeln!(
            html,
            "<li><a href=\"{}{suffix}\">{}{suffix}</a></li>",
            encode_path(name),
            escape_html(name)
        );
    }
    html.push_str("</ul></html>\n");
    let mut headers = vec![
        ("Content-Type", "text/html; charset=utf-8".to_string()),
        ("Content-Length", html.len().to_string()),
    ];
    headers.extend(extra.iter().cloned());
    let r = Response {
        status: 200,
        reason: "OK",
        headers,
    };
    write_head(stream, &r)?;
    if !head_only {
        stream.write_all(html.as_bytes())?;
    }
    Ok(())
}

fn send_file(
    stream: &mut TcpStream,
    path: &Path,
    range: Option<&str>,
    head_only: bool,
    extra: &[(&'static str, String)],
) -> io::Result<()> {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return simple(404, "Not Found", vec![], "없는 파일\n", head_only, stream)
        }
        Err(_) => return simple(403, "Forbidden", vec![], "열 수 없음\n", head_only, stream),
    };
    let len = file.metadata()?.len();
    let ctype = content_type(path).to_string();
    let (status, reason, start, count, mut headers) = match parse_range(range, len) {
        RangeSpec::Full => (200, "OK", 0, len, vec![]),
        RangeSpec::Partial { start, end } => (
            206,
            "Partial Content",
            start,
            end - start + 1,
            vec![("Content-Range", format!("bytes {start}-{end}/{len}"))],
        ),
        RangeSpec::Unsatisfiable => {
            return simple(
                416,
                "Range Not Satisfiable",
                vec![
                    ("Content-Range", format!("bytes */{len}")),
                    ("Accept-Ranges", "bytes".to_string()),
                ],
                "범위 밖\n",
                head_only,
                stream,
            );
        }
    };
    headers.push(("Content-Type", ctype));
    headers.push(("Content-Length", count.to_string()));
    headers.push(("Accept-Ranges", "bytes".to_string()));
    headers.extend(active_web_security_headers(path));
    headers.extend(extra.iter().cloned());
    write_head(
        stream,
        &Response {
            status,
            reason,
            headers,
        },
    )?;
    if head_only || count == 0 {
        return Ok(());
    }
    file.seek(SeekFrom::Start(start))?;
    let mut remaining = count;
    let mut buf = vec![0u8; CHUNK];
    while remaining > 0 {
        let want = remaining.min(CHUNK as u64) as usize;
        let n = file.read(&mut buf[..want])?;
        if n == 0 {
            break;
        }
        stream.write_all(&buf[..n])?;
        remaining -= n as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: u64 = 100;

    #[test]
    fn range_forms() {
        assert_eq!(parse_range(None, L), RangeSpec::Full);
        assert_eq!(
            parse_range(Some("bytes=2-5"), L),
            RangeSpec::Partial { start: 2, end: 5 }
        );
        assert_eq!(
            parse_range(Some("bytes=90-"), L),
            RangeSpec::Partial { start: 90, end: 99 }
        );
        assert_eq!(
            parse_range(Some("bytes=-10"), L),
            RangeSpec::Partial { start: 90, end: 99 }
        );
        assert_eq!(
            parse_range(Some("bytes=-500"), L),
            RangeSpec::Partial { start: 0, end: 99 }
        );
        assert_eq!(
            parse_range(Some("bytes=50-500"), L),
            RangeSpec::Partial { start: 50, end: 99 }
        );
        assert_eq!(
            parse_range(Some(" bytes=0-0 "), L),
            RangeSpec::Partial { start: 0, end: 0 }
        );
    }

    #[test]
    fn range_multiple_uses_first() {
        assert_eq!(
            parse_range(Some("bytes=0-1, 5-9"), L),
            RangeSpec::Partial { start: 0, end: 1 }
        );
    }

    #[test]
    fn range_malformed_is_ignored() {
        for h in [
            "",
            "bytes",
            "bytes=",
            "bytes=a-b",
            "bytes=5-2",
            "items=0-1",
            "bytes=--3",
            "bytes=1-2-3",
            "bytes=-",
        ] {
            assert_eq!(parse_range(Some(h), L), RangeSpec::Full, "{h}");
        }
    }

    #[test]
    fn range_out_of_bounds() {
        assert_eq!(parse_range(Some("bytes=100-"), L), RangeSpec::Unsatisfiable);
        assert_eq!(
            parse_range(Some("bytes=200-300"), L),
            RangeSpec::Unsatisfiable
        );
        assert_eq!(parse_range(Some("bytes=-0"), L), RangeSpec::Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=0-"), 0), RangeSpec::Unsatisfiable);
    }

    #[test]
    fn path_ok_and_decoding() {
        let root = Path::new("R");
        assert_eq!(resolve_path(root, "/").unwrap(), PathBuf::from("R"));
        assert_eq!(
            resolve_path(root, "/a/b.txt?x=1#f").unwrap(),
            root.join("a").join("b.txt")
        );
        assert_eq!(
            resolve_path(root, "/%EA%B0%80%20%EB%82%98.mp4").unwrap(),
            root.join("가 나.mp4")
        );
        assert_eq!(
            resolve_path(root, "//a///b/./c").unwrap(),
            root.join("a").join("b").join("c")
        );
    }

    #[test]
    fn path_rejects() {
        let root = Path::new("R");
        for t in [
            "/../x",
            "/%2e%2e/x",
            "/%2E%2E%2Fx",
            "/a\\..\\b",
            "/a%5Cb",
            "/C:/x",
            "/c%3A/x",
            "/a%00b",
            "/a/../../b",
            "/.../x",
            "/a./b",
            "/a /b",
        ] {
            assert_eq!(resolve_path(root, t), Err(PathReject::Forbidden), "{t}");
        }
        assert_eq!(resolve_path(root, "x"), Err(PathReject::Malformed));
        assert_eq!(resolve_path(root, "/%FF"), Err(PathReject::Malformed));
        assert_eq!(resolve_path(root, "/%4"), Err(PathReject::Malformed));
    }

    #[test]
    fn content_types() {
        let t = |n: &str| content_type(Path::new(n));
        assert_eq!(t("a.HTML"), "text/html; charset=utf-8");
        assert_eq!(t("a.css"), "text/css; charset=utf-8");
        assert_eq!(t("a.js"), "text/javascript; charset=utf-8");
        assert_eq!(t("a.json"), "application/json; charset=utf-8");
        assert_eq!(t("a.md"), "text/plain; charset=utf-8");
        assert_eq!(t("a.tsv"), "text/plain; charset=utf-8");
        assert_eq!(t("a.txt"), "text/plain; charset=utf-8");
        assert_eq!(t("a.jpg"), "image/jpeg");
        assert_eq!(t("a.jpeg"), "image/jpeg");
        assert_eq!(t("a.png"), "image/png");
        assert_eq!(t("a.webp"), "image/webp");
        assert_eq!(t("a.gif"), "image/gif");
        assert_eq!(t("a.avif"), "image/avif");
        assert_eq!(t("a.svg"), "image/svg+xml");
        assert_eq!(t("a.mp4"), "video/mp4");
        assert_eq!(t("a.m4v"), "video/mp4");
        assert_eq!(t("a.webm"), "video/webm");
        assert_eq!(t("a.pdf"), "application/pdf");
        assert_eq!(t("a.zip"), "application/octet-stream");
        assert_eq!(t("noext"), "application/octet-stream");
    }

    #[test]
    fn head_parsing() {
        let h = parse_head(b"GET /a%20b?q=1 HTTP/1.1\r\nHost: x\r\nrAnGe: bytes=1-2").unwrap();
        assert_eq!(h.method, "GET");
        assert_eq!(h.target, "/a%20b?q=1");
        assert_eq!(h.range.as_deref(), Some("bytes=1-2"));
        assert_eq!(h.host.as_deref(), Some("x"));
        assert!(parse_head(b"GET /").is_err());
        assert!(parse_head(b"GET / HTTP/1.1 extra").is_err());
        assert!(parse_head(b"GET / FTP/1.0").is_err());
        assert!(parse_head(b"").is_err());
        assert_eq!(find_head_end(b"GET / HTTP/1.1\r\n\r\nbody"), Some(14));
        assert_eq!(find_head_end(b"GET / HTTP/1.1\r\n"), None);
    }

    #[test]
    fn host_check_blocks_dns_rebinding() {
        assert!(host_allowed("127.0.0.1:5191", 5191));
        assert!(host_allowed("localhost:5191", 5191));
        assert!(host_allowed("LOCALHOST:5191", 5191));
        // 다른 포트·낯선 호스트는 403 거리.
        assert!(!host_allowed("127.0.0.1:8080", 5191));
        assert!(!host_allowed("evil.example:5191", 5191));
        assert!(!host_allowed("127.0.0.1.evil.example:5191", 5191));
        assert!(!host_allowed("localhost", 5191));
        assert!(!host_allowed("", 5191));
        assert!(!host_allowed("127.0.0.1:notaport", 5191));
        // 포트를 모르면(0) 호스트 이름만 느슨히 본다.
        assert!(host_allowed("127.0.0.1", 0));
        assert!(host_allowed("localhost:1234", 0));
    }

    #[test]
    fn header_size_boundary() {
        assert!(head_within_limit(0));
        assert!(head_within_limit(MAX_HEAD_BYTES));
        assert!(!head_within_limit(MAX_HEAD_BYTES + 1));
    }

    #[test]
    fn session_token_is_hex_and_unique() {
        let a = new_session_token();
        let b = new_session_token();
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
        let markup = gallery_meta_markup(&a, 5191);
        assert!(markup.contains("name=\"refclip-gallery\""));
        assert!(markup.contains(&a));
        assert!(markup.contains("name=\"refclip-port\" content=\"5191\""));

        // P1-R2-04: 정규화된 실제 index 경로가 루트 직속 파일일 때만 승인 갤러리로 인정한다.
        let r = Path::new("/tmp/root");
        assert!(is_approved_root_gallery(r, &r.join("index.html")));
        assert!(is_approved_root_gallery(r, &r.join("00_모아보기.html")));
        assert!(!is_approved_root_gallery(
            r,
            &r.join("sub").join("index.html")
        ));
        assert!(!is_approved_root_gallery(r, &r.join("other.html")));
    }
}
