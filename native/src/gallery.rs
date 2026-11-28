//! `D:\래퍼런스 모음` 구역 스캔, `refgallery.exe` 실행, `refserve.exe` 온디맨드 실행.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use crate::config::Config;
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

/// 대상 구역 경로가 `collection_root` 내부의 안전한 기존 폴더인지 검증한다.
pub fn resolve_section_dir(
    cfg: &Config,
    section: &str,
) -> Result<(String, std::path::PathBuf), String> {
    let norm = section.trim().replace('\\', "/");
    let norm = norm.trim_matches('/').to_string();
    if norm.is_empty() {
        return Err("구역 이름이 비어 있습니다".into());
    }
    for seg in norm.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.starts_with('.')
            || seg.starts_with('_')
            || seg.contains([':', '\\', '\0'])
        {
            return Err(format!("허용되지 않는 구역 경로입니다: {section}"));
        }
    }
    let full = cfg
        .collection_root
        .join(norm.replace('/', std::path::MAIN_SEPARATOR_STR));
    if !full.is_dir() {
        return Err(format!("존재하지 않는 구역 폴더입니다: {}", full.display()));
    }
    Ok((norm, full))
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

pub fn is_serve_running(port: u16) -> bool {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok()
}

/// `refserve.exe` 가 아직 떠 있지 않으면 백그라운드로 띄운다.
pub fn ensure_serve_running(cfg: &Config) -> Result<(String, bool), String> {
    let url = format!("http://127.0.0.1:{}/00_모아보기.html", cfg.serve_port);
    if is_serve_running(cfg.serve_port) {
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

    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(100));
        if is_serve_running(cfg.serve_port) {
            return Ok((url, true));
        }
    }
    Err(format!(
        "refserve 가 포트 {} 에서 응답하지 않았습니다",
        cfg.serve_port
    ))
}
