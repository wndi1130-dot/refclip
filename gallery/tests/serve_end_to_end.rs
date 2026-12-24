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

/// 이 서버가 받아들이는 `Host` 머리(127.0.0.1:<실제 포트>).
fn local_host(port: u16) -> String {
    format!("127.0.0.1:{port}")
}

fn get(port: u16, path: &str, extra: &str) -> (String, Vec<u8>) {
    raw(
        port,
        &format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\n{extra}\r\n",
            local_host(port)
        ),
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
    let (h, b) = raw(
        f.port,
        &format!("HEAD {NA} HTTP/1.1\r\nHost: {}\r\n\r\n", local_host(f.port)),
    );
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
        &format!(
            "POST / HTTP/1.1\r\nHost: {}\r\nContent-Length: 0\r\n\r\n",
            local_host(f.port)
        ),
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
    let body = String::from_utf8(b).unwrap();
    assert!(body.contains("<p>idx</p>"), "{body}");
    // 파일 목록이 아니라 index.html 이 이긴다.
    assert!(!body.contains("속 파일.md"), "{body}");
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
fn foreign_host_is_403() {
    let f = start("host");
    // DNS 리바인딩: 낯선 도메인이 127.0.0.1 로 풀려도 Host 가 서버가 아니면 403.
    for h in ["evil.example:5191", "127.0.0.1:1", "localhost:1"] {
        let (head, body) = raw(f.port, &format!("GET / HTTP/1.1\r\nHost: {h}\r\n\r\n"));
        assert!(head.starts_with("HTTP/1.1 403"), "{h}: {head}");
        assert!(!String::from_utf8_lossy(&body).contains("가 나.txt"));
    }
    // 자기 자신의 Host 는 통과.
    let (head, _) = get(f.port, "/", "");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
}

#[test]
fn localhost_host_is_ok() {
    let f = start("localhost");
    let (head, body) = raw(
        f.port,
        &format!("GET {NA} HTTP/1.1\r\nHost: localhost:{}\r\n\r\n", f.port),
    );
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(body, b"0123456789");
}

#[test]
fn index_html_gets_gallery_marker() {
    let f = start("marker");
    // 루트 목록에서도 .refclip_serve_session.json 등 dotfile 이 숨겨지는지 함께 확인.
    let (h_list, b_list) = get(f.port, "/", "");
    assert!(h_list.starts_with("HTTP/1.1 200"), "{h_list}");
    assert!(
        !String::from_utf8_lossy(&b_list).contains(".refclip_serve_session"),
        "root listing must hide .refclip_serve_session.json"
    );

    // P1-R2-04: 루트 index.html(`/`)에는 갤러리 표식·세션 메타가 주입되고, 하위 폴더 index.html 은 원문 그대로 제공.
    fs::write(
        f.dir.join("index.html"),
        b"<!doctype html><html lang=\"ko\"><head><meta charset=\"utf-8\"></head><body>root</body></html>",
    )
    .unwrap();
    let sub = f.dir.join("하위 폴더");
    fs::write(
        sub.join("index.html"),
        b"<!doctype html><html lang=\"ko\"><head><meta charset=\"utf-8\"></head><body>x</body></html>",
    )
    .unwrap();
    let (h, b) = get(f.port, "/", "");
    assert!(h.starts_with("HTTP/1.1 200"), "{h}");
    assert!(has(&h, "X-RefClip-Server: refclip-gallery"), "{h}");
    let body = String::from_utf8(b).unwrap();
    assert!(
        body.contains("<meta name=\"refclip-gallery\" content=\"refclip-gallery\">"),
        "{body}"
    );
    assert!(
        body.contains("<meta name=\"refclip-session\" content=\""),
        "{body}"
    );
    assert!(body.contains("<meta charset=\"utf-8\">"), "{body}");

    let (hs, bs) = get(f.port, "/%ED%95%98%EC%9C%84%20%ED%8F%B4%EB%8D%94/", "");
    assert!(hs.starts_with("HTTP/1.1 200"), "{hs}");
    let sub_body = String::from_utf8(bs).unwrap();
    assert!(!sub_body.contains("refclip-gallery"), "{sub_body}");
    assert!(!sub_body.contains("refclip-session"), "{sub_body}");
}

/// 윈도 정션(`mklink /J`)을 만들 수 있으면 `true`. 권한이 없으면 `false`(시험 건너뜀).
fn make_junction(link: &std::path::Path, target: &std::path::Path) -> bool {
    std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[test]
fn index_html_junction_escape_is_refused() {
    let f = start("junc");
    // 뿌리 밖 폴더 하나를 만들어 index.html 을 둔다.
    let outside_dir = f
        .dir
        .parent()
        .unwrap()
        .join(format!("outside-index-{}", std::process::id()));
    let _ = fs::remove_dir_all(&outside_dir);
    fs::create_dir_all(&outside_dir).unwrap();
    fs::write(
        outside_dir.join("index.html"),
        b"<html><head></head><body>SECRET-JUNCTION</body></html>",
    )
    .unwrap();
    // 뿌리 안 `밖` 폴더를 뿌리 밖 폴더에 정션으로 건다. 그 안 index.html 은 뿌리 밖 파일이다.
    let link = f.dir.join("밖");
    if !make_junction(&link, &outside_dir) {
        let _ = fs::remove_dir_all(&outside_dir);
        eprintln!("정션 생성 권한이 없어 시험을 건너뜁니다");
        return;
    }
    for p in ["/%EB%B0%96/", "/%EB%B0%96/index.html"] {
        let (h, b) = get(f.port, p, "");
        let body = String::from_utf8_lossy(&b);
        assert!(
            !body.contains("SECRET-JUNCTION"),
            "정션으로 뿌리 밖 index.html 이 새면 안 된다: {p}: {h}"
        );
        assert!(
            h.starts_with("HTTP/1.1 403") || h.starts_with("HTTP/1.1 404"),
            "{p}: {h}"
        );
    }
    // 뒷정리(정션을 먼저 지워야 안쪽이 지워진다).
    let _ = fs::remove_dir(&link);
    let _ = fs::remove_dir_all(&outside_dir);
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
fn identity_verify_and_main_gallery_html_marker_work() {
    let f = start("p1_06");
    fs::write(
        f.dir.join("00_모아보기.html"),
        b"<!doctype html><html><head><meta charset=\"utf-8\"></head><body>gallery</body></html>",
    )
    .unwrap();

    // P1-06: /__refclip/identity answers 200 with X-RefClip-Server header.
    let (hi, bi) = get(f.port, "/__refclip/identity", "");
    assert!(hi.starts_with("HTTP/1.1 200"), "{hi}");
    assert!(has(&hi, "X-RefClip-Server: refclip-gallery"), "{hi}");
    assert!(String::from_utf8_lossy(&bi).contains("\"ok\":true"));

    // P1-06: direct /00_모아보기.html receives marker + page_token + actual port + anti-framing headers.
    let (hg, bg) = get(f.port, "/00_%EB%AA%A8%EC%95%84%EB%B3%B4%EA%B8%B0.html", "");
    assert!(hg.starts_with("HTTP/1.1 200"), "{hg}");
    assert!(has(&hg, "X-Frame-Options: DENY"), "{hg}");
    assert!(
        has(&hg, "Content-Security-Policy: frame-ancestors 'none'"),
        "{hg}"
    );
    let body = String::from_utf8(bg).unwrap();
    assert!(
        body.contains("name=\"refclip-gallery\" content=\"refclip-gallery\""),
        "{body}"
    );
    assert!(
        body.contains(&format!("name=\"refclip-port\" content=\"{}\"", f.port)),
        "{body}"
    );
    let tok_key = "name=\"refclip-session\" content=\"";
    let start_pos = body.find(tok_key).expect("session token meta") + tok_key.len();
    let end_pos = body[start_pos..].find('"').unwrap() + start_pos;
    let tok = &body[start_pos..end_pos];
    assert_eq!(tok.len(), 32);

    // P2-04: /__refclip/verify validates live page_token (200) and rejects bogus token (403).
    let (hv_ok, _) = get(f.port, &format!("/__refclip/verify?token={tok}"), "");
    assert!(hv_ok.starts_with("HTTP/1.1 200"), "{hv_ok}");
    let (hv_bad, _) = get(
        f.port,
        "/__refclip/verify?token=00000000000000000000000000000000",
        "",
    );
    assert!(hv_bad.starts_with("HTTP/1.1 403"), "{hv_bad}");

    // P1-R2-04: 디스크 세션 파일은 identity_secret 과 page_token 을 분리해 저장하고,
    // /__refclip/identity?nonce=... 는 오직 identity_secret 으로만 증명을 계산한다(page_token 으로 위조 불가).
    let session_json = fs::read_to_string(f.dir.join(".refclip_serve_session.json")).unwrap();
    let extract_field = |key: &str| -> String {
        let pat = format!("\"{key}\":\"");
        let s = session_json.find(&pat).expect(key) + pat.len();
        let e = session_json[s..].find('"').unwrap() + s;
        session_json[s..e].to_string()
    };
    let identity_secret = extract_field("identity_secret");
    let page_token = extract_field("page_token");
    assert_eq!(tok, page_token);
    assert_ne!(identity_secret, page_token);
    let (hv_sec, _) = get(
        f.port,
        &format!("/__refclip/verify?token={identity_secret}"),
        "",
    );
    assert!(
        hv_sec.starts_with("HTTP/1.1 403"),
        "identity_secret must not pass /__refclip/verify: {hv_sec}"
    );
    let (hp, bp) = get(f.port, "/__refclip/identity?nonce=nonce_check_1", "");
    assert!(hp.starts_with("HTTP/1.1 200"), "{hp}");
    let expected_proof =
        refgallery::serve::compute_identity_proof(&identity_secret, "nonce_check_1");
    let unexpected_page_proof = refgallery::serve::compute_identity_proof(tok, "nonce_check_1");
    let bp_str = String::from_utf8_lossy(&bp);
    assert!(bp_str.contains(&expected_proof), "{bp_str}");
    assert!(!bp_str.contains(&unexpected_page_proof), "{bp_str}");
    let (hs_dot, _) = get(f.port, "/.refclip_serve_session.json", "");
    assert!(hs_dot.starts_with("HTTP/1.1 403"), "{hs_dot}");
    fs::create_dir_all(f.dir.join(".hidden")).unwrap();
    fs::write(f.dir.join(".hidden").join("leak.txt"), b"nope").unwrap();
    let (hs_hdir, _) = get(f.port, "/.hidden/leak.txt", "");
    assert!(hs_hdir.starts_with("HTTP/1.1 403"), "{hs_hdir}");
    let (hl_root, bl_root) = get(f.port, "/%ED%95%98%EC%9C%84%20%ED%8F%B4%EB%8D%94/", "");
    assert!(hl_root.starts_with("HTTP/1.1 200"), "{hl_root}");
    assert!(
        !String::from_utf8_lossy(&bl_root).contains(".refclip_serve_session"),
        "dotfiles must stay hidden"
    );

    // P1-R2-04: 하위 디렉터리의 index.html·svg·js 등 능동 문서는 sandbox CSP(opaque origin)로 격리하고 세션 토큰을 주입하지 않는다.
    fs::write(
        f.dir.join("하위 폴더").join("index.html"),
        b"<html><head></head><body>sub</body></html>",
    )
    .unwrap();
    fs::write(
        f.dir.join("하위 폴더").join("vector.svg"),
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>",
    )
    .unwrap();
    fs::write(f.dir.join("하위 폴더").join("app.js"), b"console.log(1);").unwrap();
    let (hsub, bsub) = get(f.port, "/%ED%95%98%EC%9C%84%20%ED%8F%B4%EB%8D%94/", "");
    assert!(hsub.starts_with("HTTP/1.1 200"), "{hsub}");
    assert!(has(&hsub, "Content-Security-Policy: sandbox"), "{hsub}");
    assert!(has(&hsub, "X-Frame-Options: DENY"), "{hsub}");
    assert!(
        has(&hsub, "Cross-Origin-Resource-Policy: same-origin"),
        "{hsub}"
    );
    let sub_body = String::from_utf8(bsub).unwrap();
    assert!(
        !sub_body.contains("refclip-session"),
        "subdirectory index.html must never receive session token: {sub_body}"
    );
    let (hsvg, _) = get(
        f.port,
        "/%ED%95%98%EC%9C%84%20%ED%8F%B4%EB%8D%94/vector.svg",
        "",
    );
    assert!(hsvg.starts_with("HTTP/1.1 200"), "{hsvg}");
    assert!(has(&hsvg, "Content-Security-Policy: sandbox"), "{hsvg}");
    let (hjs, _) = get(
        f.port,
        "/%ED%95%98%EC%9C%84%20%ED%8F%B4%EB%8D%94/app.js",
        "",
    );
    assert!(hjs.starts_with("HTTP/1.1 200"), "{hjs}");
    assert!(has(&hjs, "Content-Security-Policy: sandbox"), "{hjs}");

    #[cfg(windows)]
    {
        let root_idx = f.dir.join("index.html");
        let root_kr = f.dir.join("00_모아보기.html");
        let _ = fs::remove_file(&root_idx);
        let _ = fs::remove_file(&root_kr);
        let sub_idx = f.dir.join("하위 폴더").join("index.html");
        // P1-R2-04: 권한 제한 없는 디렉터리 정션(`mklink /J`) 경로에서도 하위 HTML은 sandbox + 토큰 미주입 유지.
        let junc_dir = f.dir.join("sub_junc");
        let mkj = std::process::Command::new("cmd.exe")
            .args([
                "/c",
                "mklink",
                "/J",
                &junc_dir.to_string_lossy(),
                &f.dir.join("하위 폴더").to_string_lossy(),
            ])
            .output()
            .unwrap();
        assert!(mkj.status.success(), "mklink /J failed: {:?}", mkj);
        let (hj, bj) = get(f.port, "/sub_junc/index.html", "");
        assert!(hj.starts_with("HTTP/1.1 200"), "{hj}");
        assert!(
            has(&hj, "Content-Security-Policy: sandbox"),
            "junction html must stay sandboxed: {hj}"
        );
        let j_body = String::from_utf8(bj).unwrap();
        assert!(
            !j_body.contains("refclip-session"),
            "junction html must never receive session token"
        );
        if std::os::windows::fs::symlink_file(&sub_idx, &root_idx).is_ok() {
            let (hsym, bsym) = get(f.port, "/", "");
            assert!(hsym.starts_with("HTTP/1.1 200"), "{hsym}");
            assert!(
                has(&hsym, "Content-Security-Policy: sandbox"),
                "symlinked root index must stay sandboxed: {hsym}"
            );
            let sym_body = String::from_utf8(bsym).unwrap();
            assert!(
                !sym_body.contains("refclip-session"),
                "symlinked root index must never receive session token"
            );
        }
    }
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
