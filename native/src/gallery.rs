//! `D:\래퍼런스 모음` 구역 스캔, `refgallery.exe` 실행, `refserve.exe` 온디맨드 실행.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sha2::{Digest, Sha256};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use crate::config::Config;
use crate::naming::{is_reserved_windows_name, is_safe_path_segment};
use crate::protocol::SectionInfo;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const DETACHED_PROCESS: u32 = 0x0000_0008;

fn is_image_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".jpg", ".jpeg", ".png", ".webp", ".gif", ".avif"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

fn is_video_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".mp4", ".webm", ".m4v"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    }
}

/// `refgallery` 와 동일한 칸 수 계산(영상과 같은 줄기의 포스터 이미지는 1칸으로 묶음).
fn count_gallery_cells(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut videos = HashSet::new();
    let mut images = Vec::new();
    for entry in entries.flatten() {
        if !matches!(entry.file_type(), Ok(t) if t.is_file()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_video_name(&name) {
            videos.insert(split_ext(&name).0.to_string());
        } else if is_image_name(&name) {
            images.push(name);
        }
    }
    let mut used_posters = HashSet::new();
    let mut standalone_images = 0usize;
    for img in &images {
        let stem = split_ext(img).0;
        if videos.contains(stem) && used_posters.insert(stem.to_string()) {
            continue;
        }
        standalone_images += 1;
    }
    videos.len() + standalone_images
}

fn subdirs(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('_') || name.starts_with('.') {
            continue;
        }
        if matches!(entry.file_type(), Ok(t) if t.is_dir()) {
            out.push(name);
        }
    }
    out.sort();
    out
}

fn read_notes(root: &Path) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if let Ok(text) = fs::read_to_string(root.join("_모아보기_메모.tsv")) {
        for line in text.lines() {
            let line = line.trim_end_matches('\r');
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('\t') {
                map.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
    }
    map
}

fn pretty(name: &str) -> String {
    name.replace('_', " ").trim().to_string()
}

/// `refgallery::anchor_id` 와 정확히 동일한 앵커 생성 규칙.
pub fn anchor_id(idx: usize, title: &str) -> String {
    let slug: String = title
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect();
    format!("s{idx}-{}", slug.trim_matches('-'))
}

/// `D:\래퍼런스 모음` 아래의 구역 목록을 `refgallery` 순서 그대로 나열한다.
pub fn list_sections(cfg: &Config) -> Result<Vec<SectionInfo>, String> {
    if !cfg.collection_root.is_dir() {
        return Err(format!(
            "모아보기 폴더가 없습니다: {}",
            cfg.collection_root.display()
        ));
    }
    let notes = read_notes(&cfg.collection_root);
    let mut raw: Vec<(String, String, String, usize)> = Vec::new();

    for top in subdirs(&cfg.collection_root) {
        let top_path = cfg.collection_root.join(&top);
        let top_count = count_gallery_cells(&top_path);
        let children = subdirs(&top_path);
        if top_count > 0 || children.is_empty() {
            raw.push((
                top.clone(),
                pretty(&top),
                notes.get(&top).cloned().unwrap_or_default(),
                top_count,
            ));
            continue;
        }
        let mut added_child = false;
        for sub in children {
            let sub_path = top_path.join(&sub);
            let c = count_gallery_cells(&sub_path);
            if c > 0 {
                let rel = format!("{top}/{sub}");
                raw.push((
                    rel.clone(),
                    format!("{} / {}", pretty(&top), pretty(&sub)),
                    notes.get(&rel).cloned().unwrap_or_default(),
                    c,
                ));
                added_child = true;
            }
        }
        if !added_child {
            raw.push((
                top.clone(),
                pretty(&top),
                notes.get(&top).cloned().unwrap_or_default(),
                0,
            ));
        }
    }

    // 앵커 인덱스는 refgallery 가 실제 미디어가 있는 섹션 기준으로 매기는 인덱스와 맞춘다.
    let mut media_idx = 0usize;
    let mut out = Vec::with_capacity(raw.len());
    for (dir, title, note, item_count) in raw {
        let anchor = if item_count > 0 {
            let a = anchor_id(media_idx, &title);
            media_idx += 1;
            a
        } else {
            String::new()
        };
        out.push(SectionInfo {
            dir,
            title,
            note,
            item_count,
            anchor,
        });
    }
    Ok(out)
}

/// `collection_root` 의 실제(canonical) 경로를 구한다. 뿌리가 없으면 오류.
pub fn canonical_collection_root(cfg: &Config) -> Result<PathBuf, String> {
    fs::canonicalize(&cfg.collection_root).map_err(|e| {
        format!(
            "모음 폴더 실제 경로 확인 실패 {}: {e}",
            cfg.collection_root.display()
        )
    })
}

/// 구역 경로 문자열 자체를 검증한다(파일 시스템 접근 없음).
/// `..`, 드라이브 문자, 앞 슬래시, NUL, Windows 예약 이름, 끝의 점·공백을 모두 거부한다.
pub fn validate_section_name(section: &str) -> Result<String, String> {
    let trimmed = section.trim();
    if trimmed.is_empty() {
        return Err("구역 이름이 비어 있습니다".into());
    }
    // 앞 슬래시(`/abs`)·UNC(`\\server`)·드라이브 문자·NUL 은 절대경로/탈출 시도로 보고 거부한다.
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(format!("허용되지 않는 구역 경로입니다: {section}"));
    }
    if trimmed.contains('\0') || trimmed.contains(':') {
        return Err(format!("허용되지 않는 구역 경로입니다: {section}"));
    }
    // Windows 는 끝 점/공백을 조용히 제거해 다른 이름과 충돌시키므로 원문 기준으로 거부한다.
    if section.ends_with('.') || section.ends_with(' ') {
        return Err(format!("허용되지 않는 구역 경로입니다: {section}"));
    }
    let norm = trimmed.replace('\\', "/");
    let norm = norm.trim_end_matches('/').to_string();
    if norm.is_empty() {
        return Err("구역 이름이 비어 있습니다".into());
    }
    for seg in norm.split('/') {
        if !is_safe_path_segment(seg) {
            return Err(format!("허용되지 않는 구역 경로입니다: {section}"));
        }
        let _ = is_reserved_windows_name(seg);
    }
    Ok(norm)
}

/// 대상 구역 경로가 `collection_root` 내부의 안전한 기존 폴더인지 검증한다.
/// 구간 검증 + `canonicalize` 로 실제 경로가 뿌리 안에 있는지 확인한다(정션·심볼릭 링크 차단).
pub fn resolve_section_dir(
    cfg: &Config,
    section: &str,
) -> Result<(String, std::path::PathBuf), String> {
    let norm = validate_section_name(section)?;
    let can_root = canonical_collection_root(cfg)?;
    let full = cfg
        .collection_root
        .join(norm.replace('/', std::path::MAIN_SEPARATOR_STR));
    if !full.is_dir() {
        return Err(format!("존재하지 않는 구역 폴더입니다: {}", full.display()));
    }
    let real = fs::canonicalize(&full)
        .map_err(|e| format!("구역 폴더 실제 경로 확인 실패 {}: {e}", full.display()))?;
    if !real.starts_with(&can_root) {
        return Err(format!(
            "구역 폴더가 모음 뿌리 밖을 가리킵니다: {}",
            full.display()
        ));
    }
    Ok((norm, real))
}

static REBUILD_MUTEX: OnceLock<Mutex<()>> = OnceLock::new();

/// `refgallery.exe --root <collection_root>` 를 호출하여 `00_모아보기.html` 을 직렬화·원자적으로 갱신한다.
pub fn rebuild_html(cfg: &Config) -> Result<String, String> {
    let _guard = REBUILD_MUTEX
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !cfg.refgallery_bin.is_file() {
        return Err(format!(
            "refgallery 실행 파일이 없습니다: {}",
            cfg.refgallery_bin.display()
        ));
    }
    let mut cmd = Command::new(&cfg.refgallery_bin);
    cmd.arg("--root")
        .arg(&cfg.collection_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let output = cmd
        .output()
        .map_err(|e| format!("refgallery 실행 실패: {e}"))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("refgallery 오류: {}", err.trim()));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let summary = stdout
        .lines()
        .next()
        .unwrap_or("갱신 완료")
        .trim()
        .to_string();
    Ok(summary)
}

/// 로컬 `refserve` 가 RefClip 갤러리 서버임을 확인하는 식별 헤더·디스크 세션 파일.
pub const SERVER_IDENTITY_HEADER: &str = "x-refclip-server";
pub const SERVER_IDENTITY_VALUE: &str = "refclip-gallery";
pub const SERVE_SESSION_FILE: &str = ".refclip_serve_session.json";

static IDENTITY_NONCE_SEQ: AtomicU64 = AtomicU64::new(1);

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

pub fn compute_identity_proof(token: &str, nonce: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("refclip-identity:{token}:{nonce}").as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn fresh_identity_nonce() -> String {
    let seq = IDENTITY_NONCE_SEQ.fetch_add(1, Ordering::Relaxed);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(now);
    h.write_u32(std::process::id());
    h.write_u64(seq);
    format!("{:016x}{:08x}", h.finish(), seq)
}

struct LiveServeSession {
    port: u16,
    identity_secret: String,
    page_token: String,
}

fn valid_hex_secret(val: &Value, key: &str) -> Option<String> {
    let s = val.get(key).and_then(Value::as_str)?.trim().to_string();
    if s.len() < 16 || s.len() > 128 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(s)
}

fn read_live_serve_session(cfg: &Config) -> Option<LiveServeSession> {
    let path = cfg.collection_root.join(SERVE_SESSION_FILE);
    let raw = fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let port = val
        .get("port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())?;
    if port != cfg.serve_port {
        return None;
    }
    let identity_secret = valid_hex_secret(&val, "identity_secret")?;
    let page_token = valid_hex_secret(&val, "page_token")?;
    if constant_time_str_eq(&identity_secret, &page_token) {
        return None;
    }
    Some(LiveServeSession {
        port,
        identity_secret,
        page_token,
    })
}

fn verify_live_serve_http(port: u16, disk_token: &str) -> bool {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(400)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
    let nonce = fresh_identity_nonce();
    let req = format!(
        "GET /__refclip/identity?nonce={nonce} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if buf.len() > 16 * 1024 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return false;
    };
    if !head.starts_with("HTTP/1.") || !head.contains(" 200 ") {
        return false;
    }
    let header_ok = head.lines().any(|l| {
        l.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case(SERVER_IDENTITY_HEADER)
                && v.trim().eq_ignore_ascii_case(SERVER_IDENTITY_VALUE)
        })
    });
    if !header_ok {
        return false;
    }
    let Ok(json_body) = serde_json::from_str::<Value>(body.trim()) else {
        return false;
    };
    if json_body.get("ok").and_then(Value::as_bool) != Some(true)
        || json_body.get("service").and_then(Value::as_str) != Some(SERVER_IDENTITY_VALUE)
    {
        return false;
    }
    let Some(proof) = json_body.get("proof").and_then(Value::as_str) else {
        return false;
    };
    let expected = compute_identity_proof(disk_token, &nonce);
    constant_time_str_eq(proof, &expected)
}

/// 로컬 갤러리 서버가 살아 있는지 디스크 세션 비밀(`.refclip_serve_session.json`)과
/// `/__refclip/identity?nonce=...` SHA-256 챌린지 응수로 독립 검증한다 (`P1-R2-04`).
pub fn is_serve_running(cfg: &Config) -> bool {
    let Some(session) = read_live_serve_session(cfg) else {
        return false;
    };
    verify_live_serve_http(session.port, &session.identity_secret)
}

/// 확장이 보낸 갤러리 세션 토큰·포트가 디스크 `page_token` 및 라이브 서버 `identity_secret` 증명과 모두 일치하는지 확인한다 (`P1-R2-04`).
pub fn verify_gallery_session(
    cfg: &Config,
    supplied_token: &str,
    supplied_port: Option<u16>,
) -> Result<(), String> {
    if supplied_port != Some(cfg.serve_port) {
        return Err("갤러리 서버 포트가 설정과 일치하지 않습니다".into());
    }
    let Some(session) = read_live_serve_session(cfg) else {
        return Err("활성 RefClip 갤러리 세션이 없습니다".into());
    };
    if !constant_time_str_eq(supplied_token.trim(), &session.page_token) {
        return Err("갤러리 세션 토큰이 일치하지 않습니다".into());
    }
    if !verify_live_serve_http(session.port, &session.identity_secret) {
        return Err("로컬 갤러리 서버 신원 증명에 실패했습니다".into());
    }
    Ok(())
}

/// `refserve.exe` 가 아직 떠 있지 않으면 백그라운드로 띄운다.
pub fn ensure_serve_running(cfg: &Config) -> Result<(String, bool), String> {
    let url = format!("http://127.0.0.1:{}/00_모아보기.html", cfg.serve_port);
    if is_serve_running(cfg) {
        return Ok((url, false));
    }
    if !cfg.refserve_bin.is_file() {
        return Err(format!(
            "refserve 실행 파일이 없습니다: {}",
            cfg.refserve_bin.display()
        ));
    }
    let mut cmd = Command::new(&cfg.refserve_bin);
    cmd.arg("--root")
        .arg(&cfg.collection_root)
        .arg("--port")
        .arg(cfg.serve_port.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);

    cmd.spawn()
        .map_err(|e| format!("refserve 시작 실패: {e}"))?;

    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(100));
        if is_serve_running(cfg) {
            return Ok((url, true));
        }
    }
    Err(format!(
        "refserve 가 포트 {} 에서 응답하지 않았습니다",
        cfg.serve_port
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "refclip_gallery_{tag}_{}_{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn validate_section_name_rejects_traversal_reserved_and_trailing_dot() {
        for bad in [
            "../escape",
            "..\\escape",
            "/abs",
            "C:\\Windows",
            "",
            "   ",
            "22_X(미분류)/../04_X",
            "CON",
            "con.txt",
            "LPT9.tar",
            "dir\\CON",
            "name.",
            "name ",
            "_hidden",
            ".hidden",
        ] {
            assert!(
                validate_section_name(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
        for good in [
            "04_X_글_대표이미지",
            "21_핀터레스트_발견",
            "22_X(미분류)",
            "a/b",
        ] {
            assert!(
                validate_section_name(good).is_ok(),
                "{good:?} must be allowed"
            );
        }
    }

    #[test]
    fn anchor_id_matches_refgallery_rule() {
        assert_eq!(anchor_id(0, "X 글 대표이미지"), "s0-X-글-대표이미지");
        assert_eq!(anchor_id(12, "핀터레스트발견"), "s12-핀터레스트발견");
        assert_eq!(anchor_id(3, "---"), "s3-");
    }

    #[test]
    fn count_gallery_cells_merges_video_and_poster() {
        let dir = temp_root("cells");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.mp4"), b"x").unwrap();
        fs::write(dir.join("a.jpg"), b"x").unwrap();
        fs::write(dir.join("b.png"), b"x").unwrap();
        fs::write(dir.join("c.webm"), b"x").unwrap();
        assert_eq!(count_gallery_cells(&dir), 3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_section_dir_rejects_outside_and_nonexistent() {
        let root = temp_root("resolve");
        let collection = root.join("collection");
        fs::create_dir_all(collection.join("04_X_글_대표이미지")).unwrap();
        fs::create_dir_all(root.join("outside")).unwrap();
        let cfg = Config::for_test(collection.clone(), root.join("originals"));

        let (rel, dir) = resolve_section_dir(&cfg, "04_X_글_대표이미지").unwrap();
        assert_eq!(rel, "04_X_글_대표이미지");
        assert!(dir.is_dir());

        assert!(resolve_section_dir(&cfg, "../outside").is_err());
        assert!(resolve_section_dir(&cfg, "없는구역").is_err());
        assert!(resolve_section_dir(&cfg, "CON").is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn list_sections_counts_cells_and_skips_underscore_dirs() {
        let root = temp_root("sections");
        let collection = root.join("collection");
        fs::create_dir_all(collection.join("04_X_글_대표이미지")).unwrap();
        fs::create_dir_all(collection.join("_내부")).unwrap();
        fs::write(collection.join("04_X_글_대표이미지").join("a.jpg"), b"x").unwrap();
        let cfg = Config::for_test(collection.clone(), root.join("originals"));
        let sections = list_sections(&cfg).unwrap();
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].dir, "04_X_글_대표이미지");
        assert_eq!(sections[0].item_count, 1);
        assert!(!sections[0].anchor.is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn serve_identity_rejects_lying_server_and_accepts_disk_secret_challenge() {
        use std::net::TcpListener;
        let root = temp_root("auth_challenge");
        let collection = root.join("collection");
        fs::create_dir_all(&collection).unwrap();
        let identity_secret = "0123456789abcdef0123456789abcdef";
        let page_token = "fedcba9876543210fedcba9876543210";

        // 1. 자기증명(ok:true / 고정 헤더만 반환, 디스크 비밀 없음) 위조 서버는 거부한다.
        let fake_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let fake_port = fake_listener.local_addr().unwrap().port();
        let fake_srv = std::thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut s, _)) = fake_listener.accept() {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf);
                    let resp = "HTTP/1.1 200 OK\r\nX-RefClip-Server: refclip-gallery\r\nContent-Type: application/json\r\nContent-Length: 49\r\nConnection: close\r\n\r\n{\"ok\":true,\"service\":\"refclip-gallery\",\"proof\":\"0\"}";
                    let _ = s.write_all(resp.as_bytes());
                }
            }
        });
        let mut cfg = Config::for_test(collection.clone(), root.join("originals"));
        cfg.serve_port = fake_port;
        fs::write(
            collection.join(SERVE_SESSION_FILE),
            format!("{{\"port\":{fake_port},\"identity_secret\":\"{identity_secret}\",\"page_token\":\"{page_token}\"}}"),
        )
        .unwrap();
        assert!(
            !is_serve_running(&cfg),
            "fake server without real proof must be rejected"
        );
        assert!(verify_gallery_session(&cfg, page_token, Some(fake_port)).is_err());
        let _ = fake_srv.join();

        // 2. 디스크 세션 비밀(identity_secret)을 가진 정상 서버는 page_token 검증도 함께 통과하고,
        // identity_secret 을 page_token 으로 악용하려는 시도는 거부한다 (`P1-R2-04`).
        let real_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let real_port = real_listener.local_addr().unwrap().port();
        let sec_c = identity_secret.to_string();
        let real_srv = std::thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut s, _)) = real_listener.accept() {
                    let mut buf = [0u8; 1024];
                    let n = s.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let line = req.lines().next().unwrap_or("");
                    let target = line.split_whitespace().nth(1).unwrap_or("");
                    let nonce = target.split("nonce=").nth(1).unwrap_or("").trim();
                    let proof = compute_identity_proof(&sec_c, nonce);
                    let body = format!(
                        "{{\"ok\":true,\"service\":\"refclip-gallery\",\"proof\":\"{proof}\"}}"
                    );
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nX-RefClip-Server: refclip-gallery\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes());
                }
            }
        });
        cfg.serve_port = real_port;
        fs::write(
            collection.join(SERVE_SESSION_FILE),
            format!("{{\"port\":{real_port},\"identity_secret\":\"{identity_secret}\",\"page_token\":\"{page_token}\"}}"),
        )
        .unwrap();
        assert!(is_serve_running(&cfg));
        assert!(verify_gallery_session(&cfg, page_token, Some(real_port)).is_ok());
        // identity_secret != page_token 강제: identity_secret 을 페이지 토큰으로 내밀어도 거부.
        assert!(verify_gallery_session(&cfg, identity_secret, Some(real_port)).is_err());
        // 포트 불일치도 거부.
        assert!(verify_gallery_session(&cfg, page_token, Some(real_port + 1)).is_err());
        let _ = real_srv.join();
        let _ = fs::remove_dir_all(&root);
    }
}
