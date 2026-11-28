use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::thread;

use refgallery::serve::serve;

struct Fixture {
    dir: PathBuf,
    outside: PathBuf,
    port: u16,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
        let _ = fs::remove_file(&self.outside);
    }
}

fn big_bytes() -> Vec<u8> {
    (0..3_000_000u32).map(|i| (i % 251) as u8).collect()
}

fn start(tag: &str) -> Fixture {
    let dir = std::env::temp_dir().join(format!("refserve 시험 {tag} {}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("하위 폴더")).unwrap();
    fs::write(dir.join("가 나.txt"), b"0123456789").unwrap();
    fs::write(dir.join("하위 폴더").join("속 파일.md"), b"hi").unwrap();
    fs::write(dir.join("big.bin"), big_bytes()).unwrap();
    let outside = dir.parent().unwrap().join(format!("outside-{tag}.txt"));
    fs::write(&outside, b"secret").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let root = dir.clone();
    thread::spawn(move || {
        let _ = serve(listener, root, 8);
    });
    Fixture { dir, outside, port }
}

fn raw(port: u16, req: &str) -> (String, Vec<u8>) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.write_all(req.as_bytes()).unwrap();
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).unwrap();
    let pos = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("머리 끝 없음");
    (
        String::from_utf8_lossy(&buf[..pos]).into_owned(),
        buf[pos + 4..].to_vec(),
    )
}

fn get(port: u16, path: &str, extra: &str) -> (String, Vec<u8>) {
    raw(
        port,
        &format!("GET {path} HTTP/1.1\r\nHost: x\r\n{extra}\r\n"),
    )
}

fn has(head: &str, line: &str) -> bool {
    head.lines().any(|l| l.eq_ignore_ascii_case(line))
}

const NA: &str = "/%EA%B0%80%20%EB%82%98.txt";

#[test]
fn full_get_has_accept_ranges() {
    let f = start("full");
    let (h, b) = get(f.port, NA, "");
    assert!(h.starts_with("HTTP/1.1 200"), "{h}");
    assert!(has(&h, "Accept-Ranges: bytes"), "{h}");
    assert!(has(&h, "Content-Type: text/plain; charset=utf-8"), "{h}");
    assert!(has(&h, "Connection: close"), "{h}");
    assert_eq!(b, b"0123456789");
}

#[test]
fn range_gives_206() {
    let f = start("range");
    let (h, b) = get(f.port, NA, "Range: bytes=2-5\r\n");
    assert!(h.starts_with("HTTP/1.1 206"), "{h}");
    assert!(has(&h, "Content-Range: bytes 2-5/10"), "{h}");
    assert!(has(&h, "Content-Length: 4"), "{h}");
    assert_eq!(b, b"2345");
}

#[test]
fn range_out_of_bounds_gives_416() {
    let f = start("r416");
    let (h, _) = get(f.port, NA, "Range: bytes=50-60\r\n");
    assert!(h.starts_with("HTTP/1.1 416"), "{h}");
    assert!(has(&h, "Content-Range: bytes */10"), "{h}");
}

#[test]
fn head_has_no_body() {
    let f = start("head");
    let (h, b) = raw(f.port, &format!("HEAD {NA} HTTP/1.1\r\nHost: x\r\n\r\n"));
    assert!(h.starts_with("HTTP/1.1 200"), "{h}");
    assert!(has(&h, "Content-Length: 10"), "{h}");
    assert!(has(&h, "Accept-Ranges: bytes"), "{h}");
    assert!(b.is_empty());
}

#[test]
fn path_escape_is_refused() {
    let f = start("escape");
    for p in [
        "/../outside-escape.txt",
        "/%2e%2e/outside-escape.txt",
        "/a%5C..%5Cb",
    ] {
        let (h, b) = get(f.port, p, "");
        assert!(h.starts_with("HTTP/1.1 403"), "{p}: {h}");
        assert!(!String::from_utf8_lossy(&b).contains("secret"));
    }
}

#[test]
fn missing_is_404() {
    let f = start("n404");
    let (h, _) = get(f.port, "/%EC%97%86%EC%9D%8C.txt", "");
    assert!(h.starts_with("HTTP/1.1 404"), "{h}");
}

#[test]
fn post_is_405() {
    let f = start("post");
    let (h, _) = raw(
        f.port,
        "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n",
    );
    assert!(h.starts_with("HTTP/1.1 405"), "{h}");
    assert!(has(&h, "Allow: GET, HEAD"), "{h}");
}

#[test]
fn directory_listing_names_files() {
    let f = start("list");
    let (h, b) = get(f.port, "/", "");
    assert!(h.starts_with("HTTP/1.1 200"), "{h}");
    let body = String::from_utf8(b).unwrap();
    assert!(body.contains("가 나.txt"), "{body}");
    assert!(
        body.contains("href=\"%EA%B0%80%20%EB%82%98.txt\""),
        "{body}"
    );
    assert!(body.contains("하위 폴더/"), "{body}");
    let (h, _) = get(f.port, "/%ED%95%98%EC%9C%84%20%ED%8F%B4%EB%8D%94", "");
    assert!(h.starts_with("HTTP/1.1 301"), "{h}");
}

#[test]
fn index_html_wins_over_listing() {
    let f = start("index");
    fs::write(f.dir.join("하위 폴더").join("index.html"), b"<p>idx</p>").unwrap();
    let (h, b) = get(f.port, "/%ED%95%98%EC%9C%84%20%ED%8F%B4%EB%8D%94/", "");
    assert!(h.starts_with("HTTP/1.1 200"), "{h}");
    assert_eq!(b, b"<p>idx</p>");
}

#[test]
fn big_file_tail_range() {
    let f = start("big");
    let all = big_bytes();
    let (h, b) = get(f.port, "/big.bin", "Range: bytes=2500000-2700123\r\n");
    assert!(h.starts_with("HTTP/1.1 206"), "{h}");
    assert_eq!(b, &all[2_500_000..=2_700_123]);
    let (h, b) = get(f.port, "/big.bin", "Range: bytes=-1000\r\n");
    assert!(
        has(&h, "Content-Range: bytes 2999000-2999999/3000000"),
        "{h}"
    );
    assert_eq!(b, &all[2_999_000..]);
}

#[test]
fn oversized_head_is_refused() {
    let f = start("huge");
    let req = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(20_000));
    let mut s = TcpStream::connect(("127.0.0.1", f.port)).unwrap();
    let _ = s.write_all(req.as_bytes());
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    assert!(String::from_utf8_lossy(&buf).starts_with("HTTP/1.1 431"));
}

#[test]
fn many_parallel_requests_with_small_limit() {
    let f = start("par");
    let port = f.port;
    let hs: Vec<_> = (0..24)
        .map(|_| thread::spawn(move || get(port, NA, "Range: bytes=0-3\r\n").1))
        .collect();
    for h in hs {
        assert_eq!(h.join().unwrap(), b"0123");
    }
}
