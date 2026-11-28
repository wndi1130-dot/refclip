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
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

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
}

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
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("range") {
                range = Some(v.trim().to_string());
            }
        }
    }
    Ok(RequestHead {
        method: method.to_string(),
        target: target.to_string(),
        range,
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

/// 수신 루프. 연결마다 스레드 하나, 동시 연결은 `max_conns` 까지.
/// 돌려주는 때는 `accept` 가 복구 불가 오류를 낼 때뿐이다.
pub fn serve(listener: TcpListener, root: PathBuf, max_conns: usize) -> io::Result<()> {
    let root = Arc::new(fs::canonicalize(&root)?);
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
        thread::spawn(move || {
            let _permit = permit;
            let _ = handle_connection(stream, &root);
        });
    }
    Ok(())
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

fn read_head(stream: &mut TcpStream) -> Result<Vec<u8>, u16> {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut tmp = [0u8; 2048];
    loop {
        if let Some(end) = find_head_end(&buf) {
            buf.truncate(end);
            return Ok(buf);
        }
        if buf.len() > MAX_HEAD_BYTES {
            return Err(431);
        }
        match stream.read(&mut tmp) {
            Ok(0) => return Err(400),
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(_) => return Err(408),
        }
    }
}

/// 연결 하나를 처리한다. 끝나면 쓰기 쪽을 닫는다.
pub fn handle_connection(mut stream: TcpStream, root: &Path) -> io::Result<()> {
    stream.set_read_timeout(Some(READ_TIMEOUT))?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let result = respond(&mut stream, root);
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
    result
}

fn respond(stream: &mut TcpStream, root: &Path) -> io::Result<()> {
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
    // 심볼릭 링크·정션으로 뿌리 밖을 가리키는지 실제 경로로 한 번 더 확인한다.
    let real = match fs::canonicalize(&path) {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return simple(404, "Not Found", vec![], "없는 파일\n", head_only, stream)
        }
        Err(_) => return simple(403, "Forbidden", vec![], "열 수 없음\n", head_only, stream),
    };
    if !real.starts_with(root) {
        return simple(403, "Forbidden", vec![], "뿌리 밖\n", head_only, stream);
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
        let index = real.join("index.html");
        if index.is_file() {
            return send_file(stream, &index, req.range.as_deref(), head_only);
        }
        return send_listing(stream, &real, &url_path, head_only);
    }
    send_file(stream, &real, req.range.as_deref(), head_only)
}

fn send_listing(
    stream: &mut TcpStream,
    dir: &Path,
    url_path: &str,
    head_only: bool,
) -> io::Result<()> {
    let mut entries: Vec<(String, bool)> = Vec::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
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
    let r = Response {
        status: 200,
        reason: "OK",
        headers: vec![
            ("Content-Type", "text/html; charset=utf-8".to_string()),
            ("Content-Length", html.len().to_string()),
        ],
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
        assert!(parse_head(b"GET /").is_err());
        assert!(parse_head(b"GET / HTTP/1.1 extra").is_err());
        assert!(parse_head(b"GET / FTP/1.0").is_err());
        assert!(parse_head(b"").is_err());
        assert_eq!(find_head_end(b"GET / HTTP/1.1\r\n\r\nbody"), Some(14));
        assert_eq!(find_head_end(b"GET / HTTP/1.1\r\n"), None);
    }
}
