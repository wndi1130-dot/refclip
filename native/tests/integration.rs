//! End-to-end 통합 테스트:
//! - 로컬 HTTP 서버(이미지, 확장자 위장 PNG, MP4, 실제 ffmpeg 생성 HLS .m3u8)
//! - 3중 중복 검사 (기존 ids.tsv, 21 폴더 핀ID, SHA-256, force)
//! - 실제 refgallery.exe 로 00_모아보기.html 생성 검증
//! - 실제 컴파일된 refclip-host.exe 바이너리와의 4-byte LE Native Messaging 프로토콜 왕복 검증

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use refclip_host::config::{detect_ffmpeg, Config};
use refclip_host::media::ffmpeg_available;
use refclip_host::net::UreqClient;
use refclip_host::protocol::{read_frame, write_frame, IncomingMedia, MediaKind};
use refclip_host::store::{save_item, SaveRequest};

struct TempWorkspace {
    root: PathBuf,
    collection: PathBuf,
    originals: PathBuf,
}

impl TempWorkspace {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("refclip_test_{tag}_{}_{nanos}", std::process::id()));
        let collection = root.join("래퍼런스 모음");
        let originals = root.join("래퍼런스 원본");
        fs::create_dir_all(collection.join("04_X_글_대표이미지")).unwrap();
        fs::create_dir_all(collection.join("21_핀터레스트_발견")).unwrap();
        fs::create_dir_all(collection.join("22_X(미분류)")).unwrap();
        fs::create_dir_all(collection.join("23_핀터레스트(미분류)")).unwrap();
        fs::create_dir_all(&originals).unwrap();
        fs::write(
            collection.join("_모아보기_메모.tsv"),
            "04_X_글_대표이미지\tX 테스트 구역\n21_핀터레스트_발견\t핀터 테스트 구역\n22_X(미분류)\tX 미분류\n23_핀터레스트(미분류)\t핀터레스트 미분류\n",
        )
        .unwrap();
        Self {
            root,
            collection,
            originals,
        }
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// 간단한 로컬 HTTP 파일 서버 (테스트 전용).
fn spawn_mock_http(routes: HashMap<String, (u16, String, Vec<u8>)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let routes = Arc::new(routes);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let routes = Arc::clone(&routes);
            thread::spawn(move || {
                let mut stream = stream;
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf) else { return };
                let req = String::from_utf8_lossy(&buf[..n]);
                let target = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let path = target.split('?').next().unwrap_or(target);
                if let Some((status, ct, body)) = routes.get(path) {
                    let reason = if *status == 200 { "OK" } else { "Not Found" };
                    let hdr = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(body);
                } else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
            });
        }
    });
    format!("http://127.0.0.1:{}", addr.port())
}

/// 최소 유효 1x1 PNG 바이트.
fn sample_png_bytes() -> Vec<u8> {
    vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ]
}

/// 최소 유효 JPEG 바이트.
fn sample_jpg_bytes() -> Vec<u8> {
    vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0xFF, 0xD9,
    ]
}

/// ffmpeg 으로 실제 재생 가능한 1초 MP4 와 HLS(.m3u8 + .ts) 픽스처를 만든다.
fn generate_video_and_hls_fixtures(dir: &Path) -> (Vec<u8>, String, Vec<u8>) {
    let ffmpeg = detect_ffmpeg();
    assert!(
        ffmpeg_available(&ffmpeg),
        "ffmpeg must be available for video tests"
    );
    let mp4_path = dir.join("sample.mp4");
    let st = Command::new(&ffmpeg)
        .args([
            "-nostdin",
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=0xffd45e:s=160x90:d=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
        ])
        .arg(&mp4_path)
        .status()
        .unwrap();
    assert!(st.success(), "ffmpeg sample mp4 failed");
    let mp4_bytes = fs::read(&mp4_path).unwrap();

    let hls_dir = dir.join("hls");
    fs::create_dir_all(&hls_dir).unwrap();
    let m3u8_path = hls_dir.join("index.m3u8");
    let st2 = Command::new(&ffmpeg)
        .args(["-nostdin", "-y", "-loglevel", "error", "-i"])
        .arg(&mp4_path)
        .args([
            "-c",
            "copy",
            "-f",
            "hls",
            "-hls_time",
            "2",
            "-hls_list_size",
            "0",
            "-hls_segment_filename",
        ])
        .arg(hls_dir.join("seg%d.ts"))
        .arg(&m3u8_path)
        .status()
        .unwrap();
    assert!(st2.success(), "ffmpeg hls fixture failed");
    let m3u8_text = fs::read_to_string(&m3u8_path).unwrap();
    let ts_bytes = fs::read(hls_dir.join("seg0.ts")).unwrap();
    (mp4_bytes, m3u8_text, ts_bytes)
}

#[test]
fn saves_x_photo_fixes_disguised_ext_dedups_and_rebuilds_html() {
    let ws = TempWorkspace::new("x_photo");
    let mut routes = HashMap::new();
    // 확장자는 .jpg 인데 실제 내용은 PNG (확장자 거짓말 케이스!)
    routes.insert(
        "/disguised.jpg".to_string(),
        (200, "image/png".to_string(), sample_png_bytes()),
    );
    let base = spawn_mock_http(routes);

    // 기존 legacy ids.tsv 에 이미 저장된 트윗 심어두기
    fs::create_dir_all(ws.originals.join("user_x_20261124")).unwrap();
    fs::write(
        ws.originals.join("user_x_20261124/ids.tsv"),
        "oldauthor\t1111111111111111111\n",
    )
    .unwrap();

    let cfg = Config::for_test(ws.collection.clone(), ws.originals.clone());
    let client = UreqClient::new(true);

    // 1) 과거 ids.tsv 에 있는 글은 즉시 duplicate 차단
    let dup_legacy = save_item(
        &cfg,
        &client,
        SaveRequest {
            platform: "x".into(),
            source_url: "https://x.com/oldauthor/status/1111111111111111111".into(),
            source_id: "1111111111111111111".into(),
            author: "oldauthor".into(),
            title: "already archived".into(),
            ko_name: None,
            en_name: None,
            section: None,
            force: false,
            rebuild_html: true,
            media: vec![IncomingMedia {
                kind: MediaKind::Photo,
                url: format!("{base}/disguised.jpg"),
                ..Default::default()
            }],
        },
    )
    .unwrap();
    assert_eq!(dup_legacy.status, "duplicate");

    // 2) 새 X 트윗 저장 -> 실제 PNG 헤더 감지해 .png 로 저장 + 원본 보관 + 00_모아보기.html 갱신
    let saved = save_item(
        &cfg,
        &client,
        SaveRequest {
            platform: "x".into(),
            source_url: "https://x.com/neonstudio/status/2222222222222222222".into(),
            source_id: "2222222222222222222".into(),
            author: "neonstudio".into(),
            title: "우주선 계기판 UI 디자인 Concept".into(),
            ko_name: None,
            en_name: None,
            section: Some("04_X_글_대표이미지".into()),
            force: false,
            rebuild_html: true,
            media: vec![IncomingMedia {
                kind: MediaKind::Photo,
                url: format!("{base}/disguised.jpg"),
                ..Default::default()
            }],
        },
    )
    .unwrap();

    assert_eq!(saved.status, "saved");
    assert_eq!(saved.image_count, 1);
    assert_eq!(saved.video_count, 0);
    assert!(
        saved.files[0].ends_with(".png"),
        "must fix extension to .png: {}",
        saved.files[0]
    );
    assert!(Path::new(&saved.files[0]).is_file());
    assert!(Path::new(&saved.originals[0]).is_file());
    assert!(saved.gallery_rebuilt, "refgallery must rebuild html");

    let html = fs::read_to_string(ws.collection.join("00_모아보기.html")).unwrap();
    assert!(html.contains("2222222222222222222"));
    assert!(html.contains("모두 1장"));

    // 3) 다른 글 ID 지만 완전히 같은 이미지(SHA-256) -> 해시 중복 차단
    let dup_hash = save_item(
        &cfg,
        &client,
        SaveRequest {
            platform: "x".into(),
            source_url: "https://x.com/reposter/status/3333333333333333333".into(),
            source_id: "3333333333333333333".into(),
            author: "reposter".into(),
            title: "repost".into(),
            ko_name: None,
            en_name: None,
            section: None,
            force: false,
            rebuild_html: true,
            media: vec![IncomingMedia {
                kind: MediaKind::Photo,
                url: format!("{base}/disguised.jpg"),
                ..Default::default()
            }],
        },
    )
    .unwrap();
    assert_eq!(dup_hash.status, "duplicate");
    assert!(dup_hash.duplicate_reason.unwrap().contains("SHA-256"));

    // 4) force=true 는 기존 파일을 덮어쓰지 않고 _r1 접미사로 안전 저장
    let forced = save_item(
        &cfg,
        &client,
        SaveRequest {
            platform: "x".into(),
            source_url: "https://x.com/neonstudio/status/2222222222222222222".into(),
            source_id: "2222222222222222222".into(),
            author: "neonstudio".into(),
            title: "우주선 계기판 UI 디자인 Concept".into(),
            ko_name: None,
            en_name: None,
            section: Some("04_X_글_대표이미지".into()),
            force: true,
            rebuild_html: true,
            media: vec![IncomingMedia {
                kind: MediaKind::Photo,
                url: format!("{base}/disguised.jpg"),
                ..Default::default()
            }],
        },
    )
    .unwrap();
    assert_eq!(forced.status, "saved");
    assert_ne!(forced.files[0], saved.files[0]);
    assert!(Path::new(&saved.files[0]).is_file());
    assert!(Path::new(&forced.files[0]).is_file());
}

#[test]
fn saves_pinterest_hls_video_with_auto_poster_and_x_mp4_video() {
    let ws = TempWorkspace::new("videos");
    let (mp4_bytes, m3u8_text, ts_bytes) = generate_video_and_hls_fixtures(&ws.root);

    let mut routes = HashMap::new();
    routes.insert(
        "/clip.mp4".to_string(),
        (200, "video/mp4".to_string(), mp4_bytes),
    );
    routes.insert(
        "/poster.jpg".to_string(),
        (200, "image/jpeg".to_string(), sample_jpg_bytes()),
    );
    routes.insert(
        "/hls/index.m3u8".to_string(),
        (
            200,
            "application/vnd.apple.mpegurl".to_string(),
            m3u8_text.into_bytes(),
        ),
    );
    routes.insert(
        "/hls/seg0.ts".to_string(),
        (200, "video/mp2t".to_string(), ts_bytes),
    );
    let base = spawn_mock_http(routes);

    let cfg = Config::for_test(ws.collection.clone(), ws.originals.clone());
    let client = UreqClient::new(true);

    // 1) Pinterest HLS (.m3u8) 영상 (포스터 URL 없음 -> ffmpeg 자동 추출!)
    let pin_vid = save_item(
        &cfg,
        &client,
        SaveRequest {
            platform: "pinterest".into(),
            source_url: "https://www.pinterest.com/pin/517562182171820862/".into(),
            source_id: "517562182171820862".into(),
            author: "motionlab".into(),
            title: "Cyberpunk Kinetic Typography Motion".into(),
            ko_name: Some("사이버펑크_키네틱_모션".into()),
            en_name: None,
            section: Some("21_핀터레스트_발견".into()),
            force: false,
            rebuild_html: true,
            media: vec![IncomingMedia {
                kind: MediaKind::Video,
                url: String::new(),
                hls_url: Some(format!("{base}/hls/index.m3u8")),
                poster_url: None,
                ..Default::default()
            }],
        },
    )
    .unwrap();

    assert_eq!(pin_vid.status, "saved");
    assert_eq!(pin_vid.video_count, 1);
    let mp4_dest = PathBuf::from(&pin_vid.files[0]);
    let poster_dest = mp4_dest.with_extension("jpg");
    assert!(mp4_dest.is_file(), "remuxed mp4 must exist");
    assert!(
        poster_dest.is_file(),
        "auto-extracted poster jpg must exist"
    );

    // 2) X 직접 MP4 영상 + 원격 포스터
    let x_vid = save_item(
        &cfg,
        &client,
        SaveRequest {
            platform: "x".into(),
            source_url: "https://x.com/shaderdev/status/9999888877776666555".into(),
            source_id: "9999888877776666555".into(),
            author: "shaderdev".into(),
            title: "ASCII WebGPU Shader Loop".into(),
            ko_name: None,
            en_name: None,
            section: Some("04_X_글_대표이미지".into()),
            force: false,
            rebuild_html: true,
            media: vec![IncomingMedia {
                kind: MediaKind::Video,
                url: format!("{base}/clip.mp4"),
                poster_url: Some(format!("{base}/poster.jpg")),
                ..Default::default()
            }],
        },
    )
    .unwrap();

    assert_eq!(x_vid.status, "saved");
    assert_eq!(x_vid.video_count, 1);
    assert!(x_vid.gallery_rebuilt);

    // 3) 00_모아보기.html 에 영상 2개가 각각 포스터와 짝지어져 2칸으로 묶였는지 확인
    let html = fs::read_to_string(ws.collection.join("00_모아보기.html")).unwrap();
    assert!(
        html.contains("모두 2장 · 영상 2개"),
        "video+poster must pair into 1 cell each"
    );
    assert!(html.contains("<figure class=\"vid\">"));
    assert!(html.contains("poster=\"21_"));
    assert!(html.contains("poster=\"04_"));
}

#[test]
fn blocks_ssrf_and_path_traversal() {
    let ws = TempWorkspace::new("security");
    let mut cfg = Config::for_test(ws.collection.clone(), ws.originals.clone());
    cfg.allow_loopback_http = false;
    let client = UreqClient::new(false);

    // 경로 탈출 구역 차단
    let err_sec = save_item(
        &cfg,
        &client,
        SaveRequest {
            platform: "x".into(),
            source_url: "https://x.com/a/status/1234567890123456".into(),
            source_id: "1234567890123456".into(),
            author: "a".into(),
            title: "t".into(),
            ko_name: None,
            en_name: None,
            section: Some("../escape".into()),
            force: false,
            rebuild_html: false,
            media: vec![IncomingMedia {
                kind: MediaKind::Photo,
                url: "https://pbs.twimg.com/media/A.jpg".into(),
                ..Default::default()
            }],
        },
    )
    .unwrap_err();
    assert!(err_sec.contains("허용되지 않는 구역"));

    // 허용되지 않은 호스트(SSRF) 차단
    let err_ssrf = save_item(
        &cfg,
        &client,
        SaveRequest {
            platform: "pinterest".into(),
            source_url: "https://www.pinterest.com/pin/123456789/".into(),
            source_id: "123456789".into(),
            author: "a".into(),
            title: "t".into(),
            ko_name: None,
            en_name: None,
            section: Some("21_핀터레스트_발견".into()),
            force: false,
            rebuild_html: false,
            media: vec![IncomingMedia {
                kind: MediaKind::Photo,
                url: "https://evil.example.com/secret.jpg".into(),
                ..Default::default()
            }],
        },
    )
    .unwrap_err();
    assert!(err_ssrf.contains("허용되지 않은 호스트"));
}

#[test]
fn native_messaging_binary_stdio_protocol_roundtrip() {
    let ws = TempWorkspace::new("nm_proto");
    // 기존 21 폴더에 핀 ID 하나 미리 심어 check_saved 검증
    fs::write(
        ws.collection
            .join("21_핀터레스트_발견")
            .join("테스트-pinterest 888777666 sample.jpg"),
        sample_jpg_bytes(),
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_refclip-host");
    let mut child = Command::new(bin)
        .env("REFCLIP_COLLECTION_ROOT", &ws.collection)
        .env("REFCLIP_ORIGINALS_ROOT", &ws.originals)
        .env("REFCLIP_ALLOW_LOOPBACK_TEST", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    // 1. ping
    write_frame(&mut stdin, &json!({"req_id": "1", "action": "ping"})).unwrap();
    let r1: Value = serde_json::from_slice(&read_frame(&mut stdout).unwrap().unwrap()).unwrap();
    assert_eq!(r1["ok"], true);
    assert_eq!(r1["req_id"], "1");
    assert_eq!(r1["data"]["saved_pin_count"], 1);

    // 2. list_sections
    write_frame(
        &mut stdin,
        &json!({"req_id": "2", "action": "list_sections"}),
    )
    .unwrap();
    let r2: Value = serde_json::from_slice(&read_frame(&mut stdout).unwrap().unwrap()).unwrap();
    assert_eq!(r2["ok"], true);
    assert_eq!(r2["data"]["sections"].as_array().unwrap().len(), 4);
    assert_eq!(r2["data"]["default_x_section"], "22_X(미분류)");
    assert_eq!(r2["data"]["default_pin_section"], "23_핀터레스트(미분류)");

    // 3. check_saved
    write_frame(
        &mut stdin,
        &json!({
            "req_id": "3",
            "action": "check_saved",
            "platform": "pinterest",
            "ids": ["888777666", "111222333"]
        }),
    )
    .unwrap();
    let r3: Value = serde_json::from_slice(&read_frame(&mut stdout).unwrap().unwrap()).unwrap();
    assert_eq!(r3["ok"], true);
    assert_eq!(r3["data"]["saved_ids"], json!(["888777666"]));

    // 4. rebuild_gallery
    write_frame(
        &mut stdin,
        &json!({"req_id": "4", "action": "rebuild_gallery"}),
    )
    .unwrap();
    let r4: Value = serde_json::from_slice(&read_frame(&mut stdout).unwrap().unwrap()).unwrap();
    assert_eq!(r4["ok"], true);
    assert!(r4["data"]["gallery_summary"]
        .as_str()
        .unwrap()
        .contains("00_모아보기.html"));

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "host must exit 0 cleanly on stdin EOF");
}

#[test]
fn list_unclassified_move_with_poster_deleted_resave_and_concurrent_stdio() {
    use refclip_host::store::{list_unclassified, move_items};

    let ws = TempWorkspace::new("uncl_move");
    let cfg = Config::for_test(ws.collection.clone(), ws.originals.clone());

    // 1. 미분류 폴더에 영상+포스터 1쌍, 사진 1장 배치
    let x_dir = ws.collection.join("22_X(미분류)");
    fs::write(
        x_dir.join("X_demo-x demo 5555555555555555555.mp4"),
        b"dummy mp4",
    )
    .unwrap();
    fs::write(
        x_dir.join("X_demo-x demo 5555555555555555555.jpg"),
        sample_jpg_bytes(),
    )
    .unwrap();
    let pin_dir = ws.collection.join("23_핀터레스트(미분류)");
    fs::write(
        pin_dir.join("핀터_20261129_123456-pinterest 999123456.jpg"),
        sample_jpg_bytes(),
    )
    .unwrap();

    // 2. list_unclassified 가 영상+포스터를 1건으로 묶고 대상 분류 폴더를 반환하는지 검증
    let report = list_unclassified(&cfg).unwrap();
    assert_eq!(report.x_count, 1);
    assert_eq!(report.pin_count, 1);
    assert_eq!(report.total_count, 2);
    assert!(report
        .items
        .iter()
        .any(|i| i.kind == "video" && i.has_poster));
    assert!(report
        .target_sections
        .iter()
        .all(|s| s.dir != "22_X(미분류)" && s.dir != "23_핀터레스트(미분류)"));

    // 3. move_items 로 영상 이동 시 짝 포스터까지 함께 이동 + 경로 탈출 차단
    let mv = move_items(
        &cfg,
        &[
            "22_X(미분류)/X_demo-x demo 5555555555555555555.mp4".to_string(),
            "../escape.jpg".to_string(),
        ],
        "04_X_글_대표이미지",
        false,
    )
    .unwrap();
    assert_eq!(mv.moved.len(), 1);
    assert!(mv.moved[0].moved_poster);
    assert_eq!(mv.errors.len(), 1);
    assert!(!x_dir.join("X_demo-x demo 5555555555555555555.mp4").exists());
    assert!(!x_dir.join("X_demo-x demo 5555555555555555555.jpg").exists());
    assert!(ws
        .collection
        .join("04_X_글_대표이미지")
        .join("X_demo-x demo 5555555555555555555.mp4")
        .is_file());
    assert!(ws
        .collection
        .join("04_X_글_대표이미지")
        .join("X_demo-x demo 5555555555555555555.jpg")
        .is_file());

    // 4. 멀티스레드 동시 요청 4건을 파이프라인 전송 -> 응답 4건 모두 깨지지 않고 회수
    let bin = env!("CARGO_BIN_EXE_refclip-host");
    let mut child = Command::new(bin)
        .env("REFCLIP_COLLECTION_ROOT", &ws.collection)
        .env("REFCLIP_ORIGINALS_ROOT", &ws.originals)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    for (rid, action) in [
        ("c1", "ping"),
        ("c2", "list_unclassified"),
        ("c3", "list_sections"),
        ("c4", "ping"),
    ] {
        write_frame(&mut stdin, &json!({"req_id": rid, "action": action})).unwrap();
    }
    drop(stdin);
    let mut seen = Vec::new();
    while let Some(raw) = read_frame(&mut stdout).unwrap() {
        let v: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(v["ok"], true);
        seen.push(v["req_id"].as_str().unwrap().to_string());
    }
    seen.sort();
    assert_eq!(seen, vec!["c1", "c2", "c3", "c4"]);
    assert!(child.wait().unwrap().success());
}

/// 6스레드 동시 NTFS 스트레스 테스트 + 동시 중복 ID 경합 + 동시 SavedIndex::load + 동시 rebuild_html
/// + 동일 폴더 이동 noop + 크래시 잔여 .staging 자동 정리 검증.
#[test]
fn concurrent_ntfs_stress_duplicate_race_and_stale_staging_cleanup() {
    use refclip_host::gallery::rebuild_html;
    use refclip_host::store::{cleanup_stale_staging_with_age, move_items, SavedIndex};
    use std::sync::Barrier;

    let ws = TempWorkspace::new("ntfs_stress");
    let mut routes = HashMap::new();
    // 8개의 서로 다른 유효 PNG(각각 끝에 주석 바이트를 달리해 SHA-256 유일화)
    let base_png = sample_png_bytes();
    for i in 0..8u8 {
        let mut bytes = base_png.clone();
        bytes.extend_from_slice(&[b'R', b'C', i, i ^ 0x5A]);
        routes.insert(
            format!("/img_{i}.png"),
            (200, "image/png".to_string(), bytes),
        );
    }
    let base = spawn_mock_http(routes);

    let cfg = Arc::new(Config::for_test(
        ws.collection.clone(),
        ws.originals.clone(),
    ));
    // 1. 6개 고유 저장 + 2개 동일 ID 동시 경합 저장 + 2개 동시 SavedIndex 읽기 + 2개 동시 rebuild_html
    let barrier = Arc::new(Barrier::new(10));
    let mut handles = Vec::new();

    for i in 0..6usize {
        let cfg = Arc::clone(&cfg);
        let b = Arc::clone(&barrier);
        let url = format!("{base}/img_{i}.png");
        handles.push(thread::spawn(move || {
            let client = UreqClient::new(true);
            b.wait();
            let is_x = i % 2 == 0;
            let req = SaveRequest {
                platform: if is_x { "x" } else { "pinterest" }.into(),
                source_url: if is_x {
                    format!("https://x.com/user{i}/status/700000000000000000{i}")
                } else {
                    format!("https://www.pinterest.com/pin/88000000000{i}/")
                },
                source_id: if is_x {
                    format!("700000000000000000{i}")
                } else {
                    format!("88000000000{i}")
                },
                author: format!("author{i}"),
                title: format!("stress item {i}"),
                ko_name: None,
                en_name: None,
                section: None,
                force: false,
                rebuild_html: false,
                media: vec![IncomingMedia {
                    kind: MediaKind::Photo,
                    url,
                    ..Default::default()
                }],
            };
            let res = save_item(&cfg, &client, req).expect("unique concurrent save must succeed");
            assert_eq!(res.status, "saved");
            assert!(
                !res.message.contains("수동 갱신"),
                "deferred save must not show misleading manual-refresh message: {}",
                res.message
            );
            res.status
        }));
    }

    // 동일 트윗 ID를 두 스레드가 동시에 저장 경합 -> 정확히 1건 saved, 1건 duplicate 여야 함!
    for r in 0..2usize {
        let cfg = Arc::clone(&cfg);
        let b = Arc::clone(&barrier);
        let url = format!("{base}/img_7.png");
        handles.push(thread::spawn(move || {
            let client = UreqClient::new(true);
            b.wait();
            let req = SaveRequest {
                platform: "x".into(),
                source_url: "https://x.com/racer/status/7999999999999999999".into(),
                source_id: "7999999999999999999".into(),
                author: format!("racer{r}"),
                title: "race target".into(),
                ko_name: None,
                en_name: None,
                section: None,
                force: false,
                rebuild_html: r == 0,
                media: vec![IncomingMedia {
                    kind: MediaKind::Photo,
                    url,
                    ..Default::default()
                }],
            };
            let res = save_item(&cfg, &client, req).expect("racing save must not NTFS-error");
            res.status
        }));
    }

    // 동시 SavedIndex::load 독자 스레드 2개 (ids.tsv/hashes.tsv 교체 중 Windows 공유 위반 0건 증명)
    for _ in 0..2 {
        let cfg = Arc::clone(&cfg);
        let b = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            b.wait();
            for _ in 0..25 {
                let idx = SavedIndex::load(&cfg);
                assert!(idx.total_saved_sources() <= 10);
            }
            "reader_ok".to_string()
        }));
    }

    let mut race_statuses = Vec::new();
    for (idx, h) in handles.into_iter().enumerate() {
        let st = h.join().expect("worker thread must not panic");
        if idx == 6 || idx == 7 {
            race_statuses.push(st);
        }
    }
    race_statuses.sort();
    assert_eq!(
        race_statuses,
        vec!["duplicate".to_string(), "saved".to_string()],
        "exact 1 saved + 1 duplicate under simultaneous ID race"
    );

    // 2. 4스레드 동시 rebuild_html (직렬화 락 + PID 고유 .tmp + rename 재시도)
    let rb_barrier = Arc::new(Barrier::new(4));
    let mut rb_handles = Vec::new();
    for _ in 0..4 {
        let cfg = Arc::clone(&cfg);
        let b = Arc::clone(&rb_barrier);
        rb_handles.push(thread::spawn(move || {
            b.wait();
            rebuild_html(&cfg).expect("concurrent rebuild_html must succeed")
        }));
    }
    for h in rb_handles {
        let sum = h.join().unwrap();
        assert!(sum.contains("00_모아보기.html"));
    }

    // 3. 인덱스 정합성 & 잔여 .tmp / .staging 0건 검증
    let final_idx = SavedIndex::load(&cfg);
    assert_eq!(final_idx.x_ids.len(), 4, "3 unique X + 1 raced X");
    assert_eq!(final_idx.pin_ids.len(), 3, "3 unique Pinterest");
    for entry in fs::read_dir(&cfg.archive_dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(
            !name.ends_with(".tmp"),
            "no leftover tmp file in archive_dir: {name}"
        );
    }
    for entry in fs::read_dir(&ws.collection).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(
            !name.ends_with(".tmp"),
            "no leftover tmp file in collection: {name}"
        );
    }

    // 4. 같은 폴더로 이동 요청 -> 에러가 아닌 skipped=1 (noop)
    let first_x = fs::read_dir(ws.collection.join("22_X(미분류)"))
        .unwrap()
        .flatten()
        .next()
        .unwrap()
        .file_name()
        .to_string_lossy()
        .into_owned();
    let noop = move_items(
        &cfg,
        &[format!("22_X(미분류)/{first_x}")],
        "22_X(미분류)",
        false,
    )
    .unwrap();
    assert!(noop.moved.is_empty());
    assert!(noop.errors.is_empty());
    assert_eq!(noop.skipped, 1);

    // 5. 크래시 잔여 .staging 청소 검증
    let orphan = cfg.archive_dir.join(".staging").join("crashed_orphan_dir");
    fs::create_dir_all(&orphan).unwrap();
    fs::write(orphan.join("partial.part"), b"junk").unwrap();
    let cleaned = cleanup_stale_staging_with_age(&cfg.archive_dir.join(".staging"), 0);
    assert!(cleaned >= 1);
    assert!(!orphan.exists());
}

/// 설정 파일이 깨졌을 때 호스트가 조용히 기본 폴더로 흘러가지 않는지 검증한다.
/// 사용자 실제 홈·수집 폴더를 건드리지 않도록 홈과 수집 폴더를 모두 임시 폴더로 준다.
#[test]
fn broken_config_file_fails_check_and_refuses_save_into_default_folder() {
    let ws = TempWorkspace::new("bad_config");
    let home = ws.root.join("home");
    fs::create_dir_all(&home).unwrap();
    let default_collection = home.join("RefClip").join("collection");
    let bad_cfg = ws.root.join("refclip.config.json");
    fs::write(
        &bad_cfg,
        "{\n  \"collection_root\": \"D:\\\\col\",\n  \"serve_port\": 5191,\n}\n",
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_refclip-host");
    let out = Command::new(bin)
        .arg("--check")
        .env("REFCLIP_CONFIG", &bad_cfg)
        .env("REFCLIP_COLLECTION_ROOT", &ws.collection)
        .env("REFCLIP_ORIGINALS_ROOT", &ws.originals)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(
        out.status.code(),
        Some(1),
        "--check must exit 1 on a broken config file, stdout: {stdout}"
    );
    let v: Value = serde_json::from_str(&stdout).expect("--check must print JSON");
    assert_eq!(v["ok"], false);
    // JSON 문자열은 백슬래시가 이스케이프되므로 파싱한 message 로 경로를 확인한다.
    assert!(
        v["message"]
            .as_str()
            .unwrap_or_default()
            .contains(&bad_cfg.display().to_string()),
        "reason must name the config file: {stdout}"
    );

    // 저장 요청도 같은 이유로 거절되고 기본 폴더가 만들어지지 않아야 한다.
    // 수집 폴더 환경변수를 주지 않아 기본값(임시 홈 아래 RefClip\collection)이 쓰이지 않는지 본다.
    let mut child = Command::new(bin)
        .env("REFCLIP_CONFIG", &bad_cfg)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    write_frame(
        &mut stdin,
        &json!({
            "req_id": "bad-1",
            "action": "save_item",
            "platform": "x",
            "source_url": "https://x.com/bad/status/1234567890123456",
            "source_id": "1234567890123456",
            "title": "must be refused",
            "media": [{ "kind": "photo", "url": "https://evil.example.com/secret.jpg" }]
        }),
    )
    .unwrap();
    let raw = read_frame(&mut stdout).unwrap().expect("save reply frame");
    let r: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(r["ok"], false);
    assert_eq!(r["status"], "error");
    assert!(
        r["message"]
            .as_str()
            .unwrap_or_default()
            .contains(&bad_cfg.display().to_string()),
        "save refusal must name the config file: {r}"
    );
    drop(stdin);
    let _ = child.wait();
    assert!(
        !default_collection.exists(),
        "broken config must not create the default collection folder: {}",
        default_collection.display()
    );
}

#[test]
fn list_sections_cli_exits_nonzero_on_failure() {
    let ws = TempWorkspace::new("sections_fail");
    let home = ws.root.join("home");
    fs::create_dir_all(&home).unwrap();
    let bad_cfg = ws.root.join("refclip.config.json");
    fs::write(&bad_cfg, "{ \"collection_root\": , }\n").unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_refclip-host"))
        .arg("--list-sections")
        .env("REFCLIP_CONFIG", &bad_cfg)
        .env("REFCLIP_COLLECTION_ROOT", &ws.collection)
        .env("REFCLIP_ORIGINALS_ROOT", &ws.originals)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(
        out.status.code(),
        Some(1),
        "--list-sections must exit 1 on failure, stdout: {stdout}"
    );
    let v: Value = serde_json::from_str(&stdout).expect("--list-sections must print JSON");
    assert_eq!(v["ok"], false);
}

#[test]
fn broken_stdout_exits_nonzero_even_while_stdin_stays_open() {
    // P2-R2-01: stdin 파이프를 열어 둔 상태에서 stdout 만 닫히면 호스트가 멈추지 않고 비정상 종료(exit!=0)해야 한다.
    let ws = TempWorkspace::new("broken_stdout");
    let exe = env!("CARGO_BIN_EXE_refclip-host");
    let mut child = Command::new(exe)
        .env("REFCLIP_COLLECTION_ROOT", &ws.collection)
        .env("REFCLIP_ORIGINALS_ROOT", &ws.originals)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn refclip-host");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    // 1. 정상 ping 프레임 1회 왕복 확인.
    write_frame(
        &mut stdin,
        &serde_json::json!({"action": "ping", "req_id": "p1"}),
    )
    .unwrap();
    let first = refclip_host::protocol::read_frame(&mut stdout)
        .unwrap()
        .expect("first ping reply");
    let first_v: Value = serde_json::from_slice(&first).unwrap();
    assert!(first_v["ok"].as_bool().unwrap_or(false));

    // 2. stdin 은 계속 열어 둔 채 stdout 파이프 읽기 끝만 닫고 후속 요청 1건을 보낸다.
    drop(stdout);
    let _ = write_frame(
        &mut stdin,
        &serde_json::json!({"action": "list_sections", "req_id": "p2"}),
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    let mut timed_out = true;
    while std::time::Instant::now() < deadline {
        if child.try_wait().unwrap().is_some() {
            timed_out = false;
            break;
        }
        thread::sleep(std::time::Duration::from_millis(20));
    }
    if timed_out {
        let _ = child.kill();
    }
    let st = child.wait().expect("wait refclip-host");
    assert!(
        !timed_out,
        "stdout closed with stdin open should make refclip-host exit promptly"
    );
    assert!(
        !st.success(),
        "expected non-zero exit after stdout broken pipe, got {st}"
    );
    drop(stdin);

    // Part 2 (P2-R2-01): 워커 슬롯이 stalled 로컬 소켓으로 점유된 상태에서 stdout 이 끊겨도
    // 무한 대기(join hang) 없이 2초 내에 비정상 종료(exit!=0)해야 한다.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind stalled listener");
    let stall_port = listener.local_addr().unwrap().port();
    let stop_accept = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_c = std::sync::Arc::clone(&stop_accept);
    let _ = listener.set_nonblocking(true);
    let stall_thread = thread::spawn(move || {
        let mut conns = Vec::new();
        while !stop_c.load(std::sync::atomic::Ordering::Acquire) {
            match listener.accept() {
                Ok((s, _)) => conns.push(s),
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let mut stalled_child = Command::new(exe)
        .env("REFCLIP_COLLECTION_ROOT", &ws.collection)
        .env("REFCLIP_ORIGINALS_ROOT", &ws.originals)
        .env("REFCLIP_ALLOW_LOOPBACK_HTTP", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn refclip-host for stalled worker test");

    let mut st_in = stalled_child.stdin.take().unwrap();
    let mut st_out = stalled_child.stdout.take().unwrap();
    write_frame(
        &mut st_in,
        &serde_json::json!({"action": "ping", "req_id": "s-ping"}),
    )
    .unwrap();
    let p_reply = refclip_host::protocol::read_frame(&mut st_out)
        .unwrap()
        .expect("ping reply");
    let p_val: Value = serde_json::from_slice(&p_reply).unwrap();
    assert!(p_val["ok"].as_bool().unwrap_or(false));

    // MAX_CONCURRENT_WORKERS(6) 중 5개 슬롯을 응답 없는 소켓으로 점유한 뒤 stdout 을 닫고 빠른 요청을 보낸다.
    for i in 0..5 {
        write_frame(
            &mut st_in,
            &serde_json::json!({
                "action": "save_item",
                "req_id": format!("hang-{i}"),
                "platform": "x",
                "source_url": format!("https://x.com/user/status/999000{i}"),
                "source_id": format!("999000{i}"),
                "title": "stalled worker",
                "media": [{
                    "kind": "image",
                    "url": format!("http://127.0.0.1:{stall_port}/stalled_{i}.jpg")
                }]
            }),
        )
        .unwrap();
    }
    thread::sleep(std::time::Duration::from_millis(120));
    drop(st_out);
    let _ = write_frame(
        &mut st_in,
        &serde_json::json!({"action": "list_sections", "req_id": "s-wake"}),
    );

    let t0 = std::time::Instant::now();
    let stall_deadline = t0 + std::time::Duration::from_secs(2);
    let mut stall_timed_out = true;
    while std::time::Instant::now() < stall_deadline {
        if stalled_child.try_wait().unwrap().is_some() {
            stall_timed_out = false;
            break;
        }
        thread::sleep(std::time::Duration::from_millis(20));
    }
    if stall_timed_out {
        let _ = stalled_child.kill();
    }
    let st2 = stalled_child.wait().expect("wait stalled refclip-host");
    stop_accept.store(true, std::sync::atomic::Ordering::Release);
    let _ = stall_thread.join();
    drop(st_in);
    assert!(
        !stall_timed_out,
        "stalled workers must not hang broken-stdout shutdown >2s (elapsed {:?})",
        t0.elapsed()
    );
    assert!(
        !st2.success(),
        "expected non-zero exit when stdout breaks with stalled workers, got {st2}"
    );
}
