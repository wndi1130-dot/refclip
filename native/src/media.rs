//! 미디어 형식(매직바이트) 검증, URL 원본 업그레이드, ffmpeg HLS remux 및 포스터 추출.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::net::{
    fetch_with_retry, url_allowed, BudgetedWriter, FetchKind, HttpFetcher, TransferBudget,
    MEDIA_MAX_BYTES,
};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileFormat {
    Jpg,
    Png,
    Webp,
    Gif,
    Avif,
    Mp4,
    Webm,
}

impl FileFormat {
    pub fn ext(self) -> &'static str {
        match self {
            FileFormat::Jpg => "jpg",
            FileFormat::Png => "png",
            FileFormat::Webp => "webp",
            FileFormat::Gif => "gif",
            FileFormat::Avif => "avif",
            FileFormat::Mp4 => "mp4",
            FileFormat::Webm => "webm",
        }
    }

    pub fn is_video(self) -> bool {
        matches!(self, FileFormat::Mp4 | FileFormat::Webm)
    }

    pub fn is_image(self) -> bool {
        !self.is_video()
    }
}

/// 앞 16바이트 매직 헤더로 실제 파일 형식을 판별한다(확장자 거짓말 방지).
pub fn sniff_format(head: &[u8]) -> Option<FileFormat> {
    if head.len() >= 3 && head[0] == 0xFF && head[1] == 0xD8 && head[2] == 0xFF {
        return Some(FileFormat::Jpg);
    }
    if head.len() >= 8 && &head[0..8] == b"\x89PNG\r\n\x1a\n" {
        return Some(FileFormat::Png);
    }
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        return Some(FileFormat::Webp);
    }
    if head.len() >= 6 && (&head[0..6] == b"GIF87a" || &head[0..6] == b"GIF89a") {
        return Some(FileFormat::Gif);
    }
    if head.len() >= 4 && head[0..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        return Some(FileFormat::Webm);
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        let brand = &head[8..12];
        if brand == b"avif" || brand == b"avis" || brand == b"mif1" {
            return Some(FileFormat::Avif);
        }
        return Some(FileFormat::Mp4);
    }
    None
}

pub fn sniff_file(path: &Path) -> Result<FileFormat, String> {
    let meta = fs::metadata(path).map_err(|e| format!("파일 확인 실패: {e}"))?;
    if meta.len() == 0 {
        return Err("빈 파일(0바이트)".into());
    }
    let mut f = File::open(path).map_err(|e| format!("파일 열기 실패: {e}"))?;
    let mut head = [0u8; 16];
    let mut n = 0;
    while n < head.len() {
        let k = f
            .read(&mut head[n..])
            .map_err(|e| format!("파일 읽기 실패: {e}"))?;
        if k == 0 {
            break;
        }
        n += k;
    }
    sniff_format(&head[..n]).ok_or_else(|| "지원하는 이미지·영상 헤더가 아님".into())
}

/// MP4 파일의 최상위 박스(`ftyp`/`moov`/`mdat`)와 `moov -> mvhd / trak -> tkhd / mdia(mdhd,hdlr,minf/stbl)`
/// 계층 경계까지 구조 검증해 헤더만 있거나 내부 트랙 박스가 잘린 불완전 출력을 거부한다 (`P1-R2-03`).
fn read_bmff_box_header(
    f: &mut File,
    offset: u64,
    limit: u64,
) -> Result<([u8; 4], u64, u64), String> {
    use std::io::Seek;
    if offset >= limit || limit - offset < 8 {
        return Err("MP4 박스 헤더가 부모 범위 끝에서 잘렸습니다".into());
    }
    f.seek(std::io::SeekFrom::Start(offset))
        .map_err(|e| format!("MP4 탐색 실패: {e}"))?;
    let mut hdr = [0u8; 8];
    f.read_exact(&mut hdr)
        .map_err(|e| format!("MP4 헤더 읽기 실패: {e}"))?;
    let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let kind = [hdr[4], hdr[5], hdr[6], hdr[7]];
    let (hdr_len, box_size) = if size32 == 1 {
        if limit - offset < 16 {
            return Err("MP4 64비트 박스 헤더가 절단되었습니다".into());
        }
        let mut ext = [0u8; 8];
        f.read_exact(&mut ext)
            .map_err(|e| format!("MP4 확장 크기 읽기 실패: {e}"))?;
        let sz = u64::from_be_bytes(ext);
        if sz < 16 {
            return Err("잘못된 MP4 64비트 박스 크기".into());
        }
        (16u64, sz)
    } else {
        if size32 < 8 {
            return Err("잘못된/미완성 MP4 박스 크기".into());
        }
        (8u64, size32 as u64)
    };
    let Some(end) = offset.checked_add(box_size) else {
        return Err("MP4 박스 크기 오버플로".into());
    };
    if end > limit {
        return Err("MP4 박스가 경계를 넘어 절단되었습니다".into());
    }
    Ok((kind, offset + hdr_len, end))
}

fn validate_container_children<F>(
    f: &mut File,
    start: u64,
    limit: u64,
    mut on_child: F,
) -> Result<(), String>
where
    F: FnMut(&mut File, [u8; 4], u64, u64) -> Result<(), String>,
{
    let mut pos = start;
    let mut count = 0usize;
    while pos < limit {
        if count >= 4096 {
            return Err("MP4 중첩 박스 수가 상한을 넘었습니다".into());
        }
        let (kind, payload_start, box_end) = read_bmff_box_header(f, pos, limit)?;
        on_child(f, kind, payload_start, box_end)?;
        pos = box_end;
        count += 1;
    }
    if pos != limit {
        return Err("MP4 중첩 박스 합이 부모 크기에 맞지 않습니다".into());
    }
    Ok(())
}

fn validate_fullbox_version_len(
    f: &mut File,
    ps: u64,
    pe: u64,
    name: &str,
    v0_len: u64,
    v1_len: u64,
) -> Result<(), String> {
    use std::io::{Read, Seek};
    if pe.saturating_sub(ps) < 4 {
        return Err(format!("MP4 {name} FullBox 헤더가 너무 짧습니다"));
    }
    f.seek(std::io::SeekFrom::Start(ps))
        .map_err(|e| format!("MP4 {name} 탐색 실패: {e}"))?;
    let mut ver = [0u8; 1];
    f.read_exact(&mut ver)
        .map_err(|e| format!("MP4 {name} 버전 읽기 실패: {e}"))?;
    let want = match ver[0] {
        0 => v0_len,
        1 => v1_len,
        v => return Err(format!("지원하지 않는 MP4 {name} 버전: {v}")),
    };
    let len = pe - ps;
    if len < want {
        return Err(format!(
            "MP4 {name} v{} 박스가 너무 짧습니다 ({len} < {want})",
            ver[0]
        ));
    }
    Ok(())
}

fn validate_mdia_children(f: &mut File, start: u64, limit: u64) -> Result<(), String> {
    let mut seen_mdhd = false;
    let mut seen_hdlr = false;
    let mut seen_stbl = false;
    validate_container_children(f, start, limit, |f, kind, ps, pe| {
        match &kind {
            b"mdhd" => {
                validate_fullbox_version_len(f, ps, pe, "mdhd", 24, 36)?;
                seen_mdhd = true;
            }
            b"hdlr" => {
                if pe - ps < 24 {
                    return Err("MP4 hdlr 박스가 너무 짧습니다".into());
                }
                seen_hdlr = true;
            }
            b"minf" => {
                validate_container_children(f, ps, pe, |f2, k2, ps2, pe2| {
                    if &k2 == b"stbl" {
                        if pe2 <= ps2 {
                            return Err("MP4 stbl 박스가 비어 있습니다".into());
                        }
                        validate_container_children(f2, ps2, pe2, |_, _, _, _| Ok(()))?;
                        seen_stbl = true;
                    }
                    Ok(())
                })?;
            }
            _ => {}
        }
        Ok(())
    })?;
    if !seen_mdhd || !seen_hdlr || !seen_stbl {
        return Err("MP4 mdia 트랙 구조(mdhd/hdlr/stbl)가 불완전합니다".into());
    }
    Ok(())
}

fn validate_moov_children(f: &mut File, start: u64, limit: u64) -> Result<(), String> {
    if limit <= start {
        return Err("MP4 moov 본문이 비어 있습니다".into());
    }
    let mut seen_mvhd = false;
    let mut seen_valid_trak = false;
    validate_container_children(f, start, limit, |f, kind, ps, pe| {
        match &kind {
            b"mvhd" => {
                validate_fullbox_version_len(f, ps, pe, "mvhd", 100, 112)?;
                seen_mvhd = true;
            }
            b"trak" => {
                let mut seen_tkhd = false;
                let mut seen_mdia = false;
                validate_container_children(f, ps, pe, |f2, k2, ps2, pe2| {
                    match &k2 {
                        b"tkhd" => {
                            validate_fullbox_version_len(f2, ps2, pe2, "tkhd", 84, 96)?;
                            seen_tkhd = true;
                        }
                        b"mdia" => {
                            validate_mdia_children(f2, ps2, pe2)?;
                            seen_mdia = true;
                        }
                        _ => {}
                    }
                    Ok(())
                })?;
                if !seen_tkhd || !seen_mdia {
                    return Err("MP4 trak 내부 박스(tkhd/mdia)가 불완전합니다".into());
                }
                seen_valid_trak = true;
            }
            _ => {}
        }
        Ok(())
    })?;
    if !seen_mvhd || !seen_valid_trak {
        return Err("MP4 moov에 유효한 mvhd/trak가 없습니다".into());
    }
    Ok(())
}

pub fn validate_mp4_container(path: &Path) -> Result<(), String> {
    let file_len = fs::metadata(path)
        .map_err(|e| format!("MP4 크기 확인 실패: {e}"))?
        .len();
    if file_len < 32 {
        return Err("MP4 컨테이너가 너무 짧습니다(절단 의심)".into());
    }
    let mut f = File::open(path).map_err(|e| format!("MP4 열기 실패: {e}"))?;
    let mut offset = 0u64;
    let mut seen_ftyp = false;
    let mut seen_moov = false;
    let mut seen_mdat_payload = false;
    let mut box_idx = 0usize;
    while offset < file_len {
        if box_idx >= 4096 {
            return Err("MP4 최상위 박스 수가 상한을 넘었습니다".into());
        }
        let (kind, payload_start, end) = read_bmff_box_header(&mut f, offset, file_len)?;
        let payload_len = end - payload_start;
        if box_idx == 0 && &kind != b"ftyp" {
            return Err("MP4 첫 박스가 ftyp가 아닙니다".into());
        }
        match &kind {
            b"ftyp" => {
                if payload_len < 8 || !(payload_len - 8).is_multiple_of(4) {
                    return Err("MP4 ftyp 박스 본문이 불완전합니다".into());
                }
                seen_ftyp = true;
            }
            b"moov" => {
                validate_moov_children(&mut f, payload_start, end)?;
                seen_moov = true;
            }
            b"mdat" if payload_len > 0 => {
                seen_mdat_payload = true;
            }
            _ => {}
        }
        offset = end;
        box_idx += 1;
    }
    if !seen_ftyp || !seen_moov || !seen_mdat_payload {
        return Err("MP4 필수 박스(ftyp/moov/비어있지 않은 mdat)가 누락되었습니다".into());
    }
    Ok(())
}

/// X 이미지 주소를 항상 최고 해상도(`name=orig`)로 정규화한다.
pub fn upgrade_x_image_url(url: &str) -> String {
    if !url.contains("pbs.twimg.com/") {
        return url.to_string();
    }
    let (base, query) = match url.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (url, None),
    };
    let Some(q) = query else {
        return format!("{base}?name=orig");
    };
    let mut params: Vec<String> = Vec::new();
    let mut saw_name = false;
    for part in q.split('&') {
        if part.is_empty() {
            continue;
        }
        if let Some((k, _)) = part.split_once('=') {
            if k == "name" {
                if !saw_name {
                    params.push("name=orig".to_string());
                    saw_name = true;
                }
                continue;
            }
        }
        params.push(part.to_string());
    }
    if !saw_name {
        params.push("name=orig".to_string());
    }
    format!("{base}?{}", params.join("&"))
}

/// 핀터레스트 `i.pinimg.com` 썸네일 주소를 원본 후보 순서대로 생성한다.
/// 예: `/736x/aa/bb/cc/hash.jpg` -> `[originals/...jpg, originals/...png, originals/...webp, 1200x/...jpg, 원주소]`
pub fn pinterest_image_candidates(url: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let clean = url.split('#').next().unwrap_or(url);

    if let Some(idx) = clean.find("i.pinimg.com/") {
        let prefix = &clean[..idx + "i.pinimg.com/".len()];
        let rest = &clean[idx + "i.pinimg.com/".len()..];
        if let Some((size_seg, tail)) = rest.split_once('/') {
            let is_sized =
                size_seg == "originals" || size_seg.ends_with('x') || size_seg.contains('x');
            if is_sized && !tail.is_empty() {
                let tail_no_q = tail.split('?').next().unwrap_or(tail);
                if size_seg == "originals" {
                    push_unique(&mut out, format!("{prefix}originals/{tail_no_q}"));
                } else {
                    push_unique(&mut out, format!("{prefix}originals/{tail_no_q}"));
                    if let Some((stem, ext)) = tail_no_q.rsplit_once('.') {
                        if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
                            push_unique(&mut out, format!("{prefix}originals/{stem}.png"));
                            push_unique(&mut out, format!("{prefix}originals/{stem}.webp"));
                        } else if ext.eq_ignore_ascii_case("webp") {
                            push_unique(&mut out, format!("{prefix}originals/{stem}.jpg"));
                            push_unique(&mut out, format!("{prefix}originals/{stem}.png"));
                        }
                    }
                    push_unique(&mut out, format!("{prefix}1200x/{tail_no_q}"));
                    push_unique(&mut out, format!("{prefix}736x/{tail_no_q}"));
                }
            }
        }
    }
    push_unique(&mut out, clean.to_string());
    out
}

fn push_unique(vec: &mut Vec<String>, item: String) {
    if !item.is_empty() && !vec.contains(&item) {
        vec.push(item);
    }
}

/// URL 에서 확장자 힌트 추출 (경로 확장자 또는 `?format=png` 쿼리).
pub fn url_ext_hint(url: &str) -> Option<String> {
    if let Some((_, q)) = url.split_once('?') {
        for part in q.split('&') {
            if let Some((k, v)) = part.split_once('=') {
                if k == "format" && !v.is_empty() && v.len() <= 5 {
                    return Some(v.to_ascii_lowercase());
                }
            }
        }
    }
    let path = url.split(['?', '#']).next()?;
    let last = path.rsplit('/').next()?;
    let (_, ext) = last.rsplit_once('.')?;
    if !ext.is_empty() && ext.len() <= 5 && ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Some(ext.to_ascii_lowercase())
    } else {
        None
    }
}

/// `ffmpeg` 가 실행 가능한지 확인.
pub fn ffmpeg_available(ffmpeg_bin: &Path) -> bool {
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

/// HLS 재생 목록(플레이리스트) 하나의 크기 상한.
pub const HLS_PLAYLIST_MAX_BYTES: u64 = 1024 * 1024;
/// HLS 재생 목록 최대 깊이(마스터 -> 변형 -> 미디어).
pub const HLS_MAX_DEPTH: usize = 4;
/// HLS 세그먼트 최대 개수(악성 대량 목록 방지).
pub const HLS_MAX_SEGMENTS: usize = 20_000;
/// HLS 로 내려받은 세그먼트 누적 상한 (출력 512MiB 상한과 함께).
pub const HLS_MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
/// ffmpeg 실행 최대 시간.
pub const FFMPEG_TIMEOUT: Duration = Duration::from_secs(600);
/// ffmpeg 출력 파일 최대 크기.
pub const FFMPEG_MAX_OUTPUT_BYTES: u64 = 512 * 1024 * 1024;

fn is_hls_ref(segment: &str) -> bool {
    segment.starts_with('#')
        || segment.is_empty()
        || segment
            .get(..7)
            .map(|p| {
                p.eq_ignore_ascii_case("file://")
                    || p.eq_ignore_ascii_case("http://")
                    || p.eq_ignore_ascii_case("https:")
            })
            .unwrap_or(false)
}

/// `#` 태그 줄에서 속성 문법을 엄격히 검사하고 모든 `URI="..."` 속성을 추출한다 (`P1-R2-01`).
/// 닫히지 않은 따옴표, unquoted 값 중간의 stray `"`, 잘못된 `URI=` 공백/무따옴표 구문을 모두 거부(fail-closed)한다.
fn extract_tag_uris(line: &str) -> Result<Vec<(usize, usize, String)>, String> {
    let bytes = line.as_bytes();
    if bytes.iter().any(|&b| b < 0x20 || b == 0x7f) {
        return Err(format!("HLS 태그에 제어문자가 포함됨: {line}"));
    }
    let Some(colon_rel) = line.find(':') else {
        if bytes.contains(&b'"') {
            return Err("HLS 태그에 잘못된 따옴표가 있습니다".into());
        }
        return Ok(Vec::new());
    };
    let rest_after_colon = colon_rel + 1;
    let upper_tag = line[..colon_rel].to_ascii_uppercase();
    let is_attr_list_tag = matches!(
        upper_tag.as_str(),
        "#EXT-X-KEY"
            | "#EXT-X-SESSION-KEY"
            | "#EXT-X-MAP"
            | "#EXT-X-MEDIA"
            | "#EXT-X-STREAM-INF"
            | "#EXT-X-I-FRAME-STREAM-INF"
            | "#EXT-X-PART"
            | "#EXT-X-PRELOAD-HINT"
            | "#EXT-X-RENDITION-REPORT"
            | "#EXT-X-DEFINE"
            | "#EXT-X-DATERANGE"
            | "#EXT-X-START"
            | "#EXT-X-SERVER-CONTROL"
            | "#EXT-X-PART-INF"
            | "#EXT-X-SKIP"
            | "#EXT-X-CONTENT-STEERING"
            | "#EXT-X-SESSION-DATA"
    );

    if is_attr_list_tag {
        if rest_after_colon >= bytes.len() {
            return Err(format!("빈 HLS 속성 목록 태그: {line}"));
        }
        let mut out = Vec::new();
        let mut seen_keys = std::collections::HashSet::new();
        let mut pos = rest_after_colon;
        while pos < bytes.len() {
            if bytes[pos].is_ascii_whitespace() {
                return Err(format!("HLS 속성 목록에 허용되지 않은 공백: {line}"));
            }
            let key_start = pos;
            while pos < bytes.len() && bytes[pos] != b'=' {
                let b = bytes[pos];
                if !(b.is_ascii_alphanumeric() || b == b'-') {
                    return Err(format!("잘못된 HLS 속성 이름 구문: {line}"));
                }
                pos += 1;
            }
            if pos == key_start || pos >= bytes.len() {
                return Err(format!("잘못된 HLS KEY=VALUE 속성 구문: {line}"));
            }
            let key = &line[key_start..pos];
            if !seen_keys.insert(key.to_ascii_uppercase()) {
                return Err(format!("중복 HLS 속성 키({key}): {line}"));
            }
            pos += 1; // '=' 다음
            if pos >= bytes.len() {
                return Err(format!("HLS 속성 값이 비어 있습니다: {line}"));
            }
            if bytes[pos] == b'"' {
                let val_start = pos + 1;
                let Some(rel_end) = line[val_start..].find('"') else {
                    return Err("재생 목록 URI/속성 따옴표가 닫히지 않음".into());
                };
                let val_end = val_start + rel_end;
                let val = &line[val_start..val_end];
                if key.eq_ignore_ascii_case("URI") {
                    if val.is_empty() {
                        return Err("빈 HLS URI 속성".into());
                    }
                    out.push((val_start, val_end, val.to_string()));
                }
                pos = val_end + 1;
                if pos < bytes.len() {
                    if bytes[pos] != b',' {
                        return Err(format!("HLS 따옴표 속성 뒤 구분자 오류: {line}"));
                    }
                    pos += 1;
                    if pos >= bytes.len() {
                        return Err(format!("HLS 속성 목록 끝에 불완전한 쉼표: {line}"));
                    }
                }
            } else {
                if key.eq_ignore_ascii_case("URI") {
                    return Err("따옴표로 감싸지 않은 HLS URI 속성".into());
                }
                let val_start = pos;
                while pos < bytes.len() && bytes[pos] != b',' {
                    if bytes[pos] == b'"' || bytes[pos].is_ascii_whitespace() || bytes[pos] == b'='
                    {
                        return Err(format!("비정상 HLS 속성 값 따옴표/공백/등호: {line}"));
                    }
                    pos += 1;
                }
                if pos == val_start {
                    return Err(format!("비어 있는 비인용 HLS 속성 값({key}): {line}"));
                }
                if pos < bytes.len() {
                    pos += 1;
                    if pos >= bytes.len() {
                        return Err(format!("HLS 속성 목록 끝에 불완전한 쉼표: {line}"));
                    }
                }
            }
        }
        return Ok(out);
    }

    // 비-속성목록 태그(#EXTINF, #EXT-X-VERSION 등)에서도 임의 따옴표·URI= 흔적을 차단한다.
    let mut in_quotes = false;
    let mut i = rest_after_colon;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            in_quotes = !in_quotes;
        }
        i += 1;
    }
    if in_quotes {
        return Err("HLS 태그에 닫히지 않은 따옴표가 있습니다".into());
    }
    if bytes[rest_after_colon..].contains(&b'"') {
        return Err(format!(
            "비속성 HLS 태그에 예상치 못한 따옴표가 있습니다: {line}"
        ));
    }
    let tail_upper = line[rest_after_colon..].to_ascii_uppercase();
    if tail_upper.contains("URI=") || tail_upper.contains("URI ") || tail_upper.contains("URI\t") {
        return Err(format!("지원하지 않는 HLS URI 표현: {line}"));
    }
    Ok(Vec::new())
}

fn is_safe_local_ref(reference: &str) -> bool {
    reference.starts_with("seg_")
        && !reference.is_empty()
        && !reference.contains(['/', '\\', ':', '\0'])
        && !reference.contains("..")
}

/// 재생 목록 본문을 파싱해 참조 URL(키·세그먼트·변형)을 모두 뽑는다.
/// 마스터/미디어 분기 전에 지원 URI 태그(`EXT-X-KEY:`/`EXT-X-MAP:`)와 단일 `URI="..."` 속성만 허용한다 (`P1-01`/`P1-R2-01`).
fn hls_references(text: &str) -> Result<Vec<String>, String> {
    let mut refs = Vec::new();
    for raw in text.lines() {
        if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(format!("HLS 재생 목록 줄에 제어문자가 포함됨: {raw}"));
        }
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('#') {
            let tag_uris = extract_tag_uris(line)?;
            if !tag_uris.is_empty() {
                let upper = rest.to_ascii_uppercase();
                if !(upper.starts_with("EXT-X-KEY:") || upper.starts_with("EXT-X-MAP:")) {
                    return Err(format!("지원하지 않는 HLS URI 태그: {line}"));
                }
                if tag_uris.len() != 1 {
                    return Err(format!("복수 URI 속성은 지원하지 않습니다: {line}"));
                }
                refs.push(tag_uris.into_iter().next().unwrap().2);
            }
            continue;
        }
        refs.push(line.to_string());
    }
    let _ = is_hls_ref;
    Ok(refs)
}

fn resolve_hls_url(base: &str, reference: &str) -> Result<String, String> {
    let base = url::Url::parse(base).map_err(|e| format!("HLS 기준 URL 오류: {e}"))?;
    let joined = base
        .join(reference)
        .map_err(|e| format!("HLS 상대 경로 해석 실패({reference}): {e}"))?;
    Ok(joined.to_string())
}

struct HlsDownload<'a> {
    client: &'a dyn HttpFetcher,
    allow_loopback: bool,
    dir: &'a Path,
    seq: usize,
    hls_budget: Arc<TransferBudget>,
}

impl HlsDownload<'_> {
    fn budgets(&self) -> Vec<(Arc<TransferBudget>, &'static str)> {
        vec![(
            Arc::clone(&self.hls_budget),
            "HLS 전체 용량이 상한을 넘었습니다",
        )]
    }

    fn fetch_text(&mut self, url: &str) -> Result<String, String> {
        if !url_allowed(url, self.allow_loopback) {
            return Err(format!("허용되지 않은 HLS 주소: {url}"));
        }
        let budgets = self.budgets();
        let (status, writer) = fetch_with_retry(self.client, url, FetchKind::Json, &mut || {
            Ok(BudgetedWriter::new(
                Vec::new(),
                HLS_PLAYLIST_MAX_BYTES,
                "HLS 재생 목록이 너무 큽니다",
                budgets.clone(),
            ))
        })?;
        let bytes = writer.into_inner();
        if status != 200 {
            return Err(format!("HLS 재생 목록 HTTP {status}: {url}"));
        }
        if bytes.len() as u64 > HLS_PLAYLIST_MAX_BYTES {
            return Err("HLS 재생 목록이 너무 큽니다".into());
        }
        String::from_utf8(bytes).map_err(|_| "HLS 재생 목록이 UTF-8 이 아님".into())
    }

    fn download_media(&mut self, url: &str, ext: &str) -> Result<PathBuf, String> {
        if !url_allowed(url, self.allow_loopback) {
            return Err(format!("허용되지 않은 HLS 세그먼트: {url}"));
        }
        if self.seq >= HLS_MAX_SEGMENTS {
            return Err("HLS 참조 개수가 너무 많습니다".into());
        }
        self.seq += 1;
        let path = self.dir.join(format!("seg_{:05}.{ext}", self.seq));
        let path_clone = path.clone();
        let budgets = self.budgets();
        let res = fetch_with_retry(self.client, url, FetchKind::Media, &mut || {
            let file =
                File::create(&path_clone).map_err(|e| format!("HLS 세그먼트 생성 실패: {e}"))?;
            Ok(BudgetedWriter::new(
                file,
                MEDIA_MAX_BYTES,
                "HLS 세그먼트가 항목 상한을 넘었습니다",
                budgets.clone(),
            ))
        });
        let (status, writer) = match res {
            Ok(v) => v,
            Err(e) => {
                let _ = fs::remove_file(&path);
                return Err(e);
            }
        };
        drop(writer);
        if status != 200 {
            let _ = fs::remove_file(&path);
            return Err(format!("HLS 세그먼트 HTTP {status}: {url}"));
        }
        Ok(path)
    }
}

/// 검증된 HLS 주소를 `net.rs` 정책으로 직접 내려받아 **로컬 파일만** 참조하는
/// 재생 목록(`index.m3u8`)과 세그먼트를 만든다. ffmpeg 는 원격에 절대 접근하지 않는다.
fn build_local_playlist(
    dl: &mut HlsDownload,
    dst_root: &Path,
    url: &str,
    text: &str,
    depth: usize,
) -> Result<(), String> {
    if depth > HLS_MAX_DEPTH {
        return Err("HLS 재생 목록 중첩이 너무 깊습니다".into());
    }
    let refs = hls_references(text)?;
    if refs.len() > HLS_MAX_SEGMENTS {
        return Err("HLS 참조 개수가 너무 많습니다".into());
    }

    // 마스터 플레이리스트인지 판단: EXT-X-STREAM-INF 존재 여부.
    let is_master = text.lines().any(|l| {
        l.trim_start()
            .to_ascii_uppercase()
            .starts_with("#EXT-X-STREAM-INF")
    });

    if is_master {
        for raw in text.lines() {
            let l = raw.trim();
            if l.starts_with('#') && !extract_tag_uris(l)?.is_empty() {
                return Err(format!(
                    "HLS 마스터 재생 목록에 허용되지 않은 URI 태그: {l}"
                ));
            }
        }
        // 첫 번째로 검증 통과한 변형만 따라간다(용량·시간 폭주 방지).
        for reference in refs {
            let child_url = resolve_hls_url(url, &reference)?;
            if !url_allowed(&child_url, dl.allow_loopback) {
                continue;
            }
            let child_text = dl.fetch_text(&child_url)?;
            let body = rewrite_media_playlist(dl, dst_root, &child_url, &child_text, depth + 1)?;
            write_playlist(&dst_root.join("variant.m3u8"), &body)?;
            // 상위 마스터에는 이 변형만 남긴다(ffmpeg 는 변형을 하나만 읽는다).
            let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000000\nvariant.m3u8\n";
            let master_refs = hls_references(master)?;
            if master_refs.is_empty()
                || !master_refs.iter().all(|r| {
                    r == "variant.m3u8" && !r.contains(['/', '\\', ':', '\0']) && !r.contains("..")
                })
            {
                return Err("HLS 마스터 재작성 결과에 비정상 참조가 남았습니다".into());
            }
            return write_playlist(&dst_root.join("index.m3u8"), master);
        }
        return Err("HLS 마스터 재생 목록에 허용된 변형이 없습니다".into());
    }

    let rewritten = rewrite_media_playlist(dl, dst_root, url, text, depth)?;
    write_playlist(&dst_root.join("index.m3u8"), &rewritten)
}

/// 미디어 재생 목록의 세그먼트/키/초기화 조각을 로컬로 내려받고 로컬 파일 이름만 남긴다.
fn rewrite_media_playlist(
    dl: &mut HlsDownload,
    dst_root: &Path,
    url: &str,
    text: &str,
    depth: usize,
) -> Result<String, String> {
    if depth > HLS_MAX_DEPTH {
        return Err("HLS 재생 목록 중첩이 너무 깊습니다".into());
    }
    let refs = hls_references(text)?;
    if refs.len() > HLS_MAX_SEGMENTS {
        return Err("HLS 참조 개수가 너무 많습니다".into());
    }
    let mut out = String::with_capacity(text.len() + 256);
    for raw in text.lines() {
        if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(format!("HLS 재생 목록 줄에 제어문자가 포함됨: {raw}"));
        }
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('#') {
            let tag_uris = extract_tag_uris(line)?;
            if !tag_uris.is_empty() {
                // P1-01/P1-R2-01: 지원하는 키/초기화 태그 외의 URI 태그와 복수 URI 속성은 모두 거부한다.
                let upper = rest.to_ascii_uppercase();
                if !(upper.starts_with("EXT-X-KEY:") || upper.starts_with("EXT-X-MAP:")) {
                    return Err(format!("지원하지 않는 HLS URI 태그: {line}"));
                }
                if tag_uris.len() != 1 {
                    return Err(format!("복수 URI 속성은 지원하지 않습니다: {line}"));
                }
                let (val_start, val_end, uri) = &tag_uris[0];
                let abs = resolve_hls_url(url, uri)?;
                let ext = if upper.starts_with("EXT-X-KEY:") {
                    "key"
                } else {
                    "init"
                };
                let local = dl.download_media(&abs, ext)?;
                let rel = local_basename(&local, dst_root);
                out.push_str(&line[..*val_start]);
                out.push_str(&rel);
                out.push_str(&line[*val_end..]);
                out.push('\n');
            } else {
                out.push_str(line);
                out.push('\n');
            }
            continue;
        }
        // 일반 줄 = 세그먼트/변형 주소
        let abs = resolve_hls_url(url, line)?;
        let local = dl.download_media(&abs, "ts")?;
        out.push_str(&local_basename(&local, dst_root));
        out.push('\n');
    }
    // 재작성 완료 후 줄 단위 직접 검사 + 참조 검사로 파서 우회·원격 스킴·비정상 로컬 경로를 모두 차단한다 (`P1-R2-01`).
    for raw in out.lines() {
        let l = raw.trim();
        if l.is_empty() {
            continue;
        }
        if l.to_ascii_lowercase().contains("://") {
            return Err("HLS 재작성 결과에 원격 스킴이 남아 있습니다".into());
        }
        if let Some(rest) = l.strip_prefix('#') {
            let tag_uris = extract_tag_uris(l)?;
            if !tag_uris.is_empty() {
                let upper = rest.to_ascii_uppercase();
                if !(upper.starts_with("EXT-X-KEY:") || upper.starts_with("EXT-X-MAP:"))
                    || tag_uris.len() != 1
                    || !is_safe_local_ref(&tag_uris[0].2)
                {
                    return Err("HLS 재작성 결과의 태그 URI가 안전 기준에 맞지 않습니다".into());
                }
            }
        } else if !is_safe_local_ref(l) {
            return Err("HLS 재작성 결과에 비정상 로컬 세그먼트 경로가 있습니다".into());
        }
    }
    let out_refs = hls_references(&out)?;
    if !out_refs.iter().all(|r| is_safe_local_ref(r)) {
        return Err("HLS 재작성 결과에 비정상 로컬 참조가 포함되었습니다".into());
    }
    Ok(out)
}

fn local_basename(local: &Path, dst_root: &Path) -> String {
    local
        .strip_prefix(dst_root)
        .ok()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| {
            local
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
}

fn write_playlist(path: &Path, body: &str) -> Result<(), String> {
    let mut f = File::create(path).map_err(|e| format!("HLS 재생 목록 쓰기 실패: {e}"))?;
    f.write_all(body.as_bytes())
        .map_err(|e| format!("HLS 재생 목록 쓰기 실패: {e}"))?;
    f.sync_all()
        .map_err(|e| format!("HLS 재생 목록 동기화 실패: {e}"))
}

/// HLS 주소를 로컬로 검증·다운로드한 뒤 ffmpeg 로 안전하게 remux 한다 (`P1-08`/`P1-R2-02`).
///
/// - 초기 URL 및 모든 재생 목록/키/세그먼트 URL 을 `net.rs` 정책으로 먼저 검증한다.
/// - 요청 전체 전송 예산은 호출자가 감싼 `BudgetedHttpFetcher`가 단일 SSOT로 차감하고,
///   여기서는 HLS 자체 누적 상한(`HLS_MAX_TOTAL_BYTES`)만 추가 부과한다.
/// - 원격은 절대 ffmpeg 에 넘기지 않고 로컬 재생 목록만 넘긴다(`-protocol_whitelist file,crypto,data`).
/// - ffmpeg 프로세스는 제한시간(`FFMPEG_TIMEOUT`)과 출력 크기(`FFMPEG_MAX_OUTPUT_BYTES`)로 제한된다.
pub fn remux_hls_to_mp4_safe(
    client: &dyn HttpFetcher,
    ffmpeg_bin: &Path,
    m3u8_url: &str,
    allow_loopback: bool,
    work_dir: &Path,
    out_mp4: &Path,
) -> Result<(), String> {
    if !url_allowed(m3u8_url, allow_loopback) {
        return Err(format!("허용되지 않은 HLS 호스트: {m3u8_url}"));
    }
    let hls_dir = work_dir.join(".hls_src");
    if hls_dir.exists() {
        let _ = fs::remove_dir_all(&hls_dir);
    }
    fs::create_dir_all(&hls_dir).map_err(|e| format!("HLS 임시 폴더 생성 실패: {e}"))?;
    let guard = RemoveDirGuard(hls_dir.clone());

    let mut dl = HlsDownload {
        client,
        allow_loopback,
        dir: &hls_dir,
        seq: 0,
        hls_budget: Arc::new(TransferBudget::new(HLS_MAX_TOTAL_BYTES)),
    };
    let text = dl.fetch_text(m3u8_url)?;
    build_local_playlist(&mut dl, &hls_dir, m3u8_url, &text, 0)?;
    let local_playlist = hls_dir.join("index.m3u8");
    if !local_playlist.is_file() {
        return Err("HLS 로컬 재생 목록 생성 실패".into());
    }
    let result = run_ffmpeg_hls(ffmpeg_bin, &local_playlist, out_mp4);
    drop(guard);
    result
}

struct RemoveDirGuard(PathBuf);

impl Drop for RemoveDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// ffmpeg 에 넘길 HLS 입력 인자. **원격 프로토콜을 절대 허용하지 않는다**
/// (`http`, `https`, `tcp`, `udp`, `rtmp` 등 화이트리스트 제외 → 로컬 파일만 읽는다).
pub(crate) const HLS_FFMPEG_PROTOCOL_WHITELIST: &str = "file,crypto,data";

fn run_ffmpeg_hls(ffmpeg_bin: &Path, local_playlist: &Path, out_mp4: &Path) -> Result<(), String> {
    for with_bsf in [true, false] {
        let mut cmd = Command::new(ffmpeg_bin);
        cmd.args([
            "-nostdin",
            "-y",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            HLS_FFMPEG_PROTOCOL_WHITELIST,
            "-i",
        ])
        .arg(local_playlist)
        .args(["-c", "copy"]);
        if with_bsf {
            cmd.args(["-bsf:a", "aac_adtstoasc"]);
        }
        cmd.args(["-movflags", "+faststart", "-fs"])
            .arg(FFMPEG_MAX_OUTPUT_BYTES.to_string())
            .arg(out_mp4);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        match run_with_timeout(
            cmd,
            FFMPEG_TIMEOUT,
            Some((out_mp4, FFMPEG_MAX_OUTPUT_BYTES)),
        ) {
            Ok(Some(status)) if status.success() => {}
            Ok(Some(_)) => continue,
            Ok(None) => {
                let _ = fs::remove_file(out_mp4);
                return Err("HLS remux 시간이 초과되었습니다".into());
            }
            Err(e) => {
                let _ = fs::remove_file(out_mp4);
                return Err(format!("ffmpeg 실행 실패 ({local_playlist:?}): {e}"));
            }
        }
        if let Ok(meta) = fs::metadata(out_mp4) {
            if meta.len() > FFMPEG_MAX_OUTPUT_BYTES {
                let _ = fs::remove_file(out_mp4);
                return Err("HLS 출력 파일이 크기 상한을 넘었습니다".into());
            }
        }
        return match sniff_file(out_mp4) {
            Ok(FileFormat::Mp4) => match validate_mp4_container(out_mp4) {
                Ok(()) => Ok(()),
                Err(e) => {
                    let _ = fs::remove_file(out_mp4);
                    Err(format!("HLS 출력 MP4 구조 검증 실패: {e}"))
                }
            },
            Ok(other) => {
                let _ = fs::remove_file(out_mp4);
                Err(format!("HLS 출력이 MP4가 아님: {}", other.ext()))
            }
            Err(e) => {
                let _ = fs::remove_file(out_mp4);
                Err(format!("HLS 출력 검증 실패: {e}"))
            }
        };
    }
    let _ = fs::remove_file(out_mp4);
    Err("HLS remux 실패".into())
}

fn kill_and_reap_bounded(child: &mut Child, wait_limit: Duration) {
    let _ = child.kill();
    let start = Instant::now();
    while start.elapsed() < wait_limit {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// 자식 프로세스를 실행하되 제한시간 초과 또는 출력 파일 크기 초과 시 즉시 강제 종료한다 (`P1-08`).
/// 정상 종료면 `Ok(Some(status))`, 시간 초과면 `Ok(None)`.
fn run_with_timeout(
    mut cmd: Command,
    limit: Duration,
    output_cap: Option<(&Path, u64)>,
) -> Result<Option<std::process::ExitStatus>, String> {
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("프로세스 시작 실패: {e}"))?;
    let start = Instant::now();
    loop {
        if let Some((out_path, max_bytes)) = output_cap {
            if let Ok(meta) = fs::metadata(out_path) {
                if meta.len() > max_bytes {
                    kill_and_reap_bounded(&mut child, Duration::from_secs(2));
                    let _ = fs::remove_file(out_path);
                    return Err("FFmpeg 출력 파일이 크기 상한을 넘었습니다".into());
                }
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                // 프로세스 종료 직후 최종 출력 파일 존재 및 크기 상한을 반드시 재검증한다 (`P1-R2-03`).
                if let Some((out_path, max_bytes)) = output_cap {
                    match fs::metadata(out_path) {
                        Ok(meta) => {
                            if meta.len() > max_bytes {
                                let _ = fs::remove_file(out_path);
                                return Err("FFmpeg 출력 파일이 크기 상한을 넘었습니다".into());
                            }
                        }
                        Err(e) if status.success() => {
                            return Err(format!("FFmpeg 출력 파일 확인 실패: {e}"));
                        }
                        Err(_) => {}
                    }
                }
                return Ok(Some(status));
            }
            Ok(None) => {
                if start.elapsed() > limit {
                    kill_and_reap_bounded(&mut child, Duration::from_secs(2));
                    return Ok(None);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                kill_and_reap_bounded(&mut child, Duration::from_secs(2));
                return Err(format!("프로세스 대기 실패: {e}"));
            }
        }
    }
}

/// 포스터 추출 FFmpeg 제한 시간 (`P1-08`).
pub const POSTER_FFMPEG_TIMEOUT: Duration = Duration::from_secs(30);
/// 포스터 JPEG 최대 허용 크기 (32 MiB).
pub const POSTER_MAX_BYTES: u64 = 32 * 1024 * 1024;
/// 포스터 추출 입력은 로컬 파일(`file`)만 허용한다 (`P1-R2-03`).
pub(crate) const POSTER_FFMPEG_PROTOCOL_WHITELIST: &str = "file";

fn build_poster_ffmpeg_cmd(
    ffmpeg_bin: &Path,
    seek: &str,
    mp4_path: &Path,
    out_jpg: &Path,
) -> Command {
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args([
        "-nostdin",
        "-y",
        "-loglevel",
        "error",
        "-protocol_whitelist",
        POSTER_FFMPEG_PROTOCOL_WHITELIST,
        "-ss",
        seek,
        "-i",
    ])
    .arg(mp4_path)
    .args(["-frames:v", "1", "-q:v", "2", "-fs"])
    .arg(POSTER_MAX_BYTES.to_string())
    .arg(out_jpg)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// MP4 영상에서 첫 화면 포스터 JPEG 을 추출한다(0.5초 -> 실패 시 0초 폴백).
pub fn extract_video_poster(
    ffmpeg_bin: &Path,
    mp4_path: &Path,
    out_jpg: &Path,
) -> Result<(), String> {
    for seek in ["0.5", "0"] {
        let cmd = build_poster_ffmpeg_cmd(ffmpeg_bin, seek, mp4_path, out_jpg);
        if let Ok(Some(status)) = run_with_timeout(
            cmd,
            POSTER_FFMPEG_TIMEOUT,
            Some((out_jpg, POSTER_MAX_BYTES)),
        ) {
            if status.success() && matches!(sniff_file(out_jpg), Ok(FileFormat::Jpg)) {
                return Ok(());
            }
        }
        let _ = fs::remove_file(out_jpg);
    }
    let _ = fs::remove_file(out_jpg);
    Err("영상에서 포스터 이미지를 추출하지 못했습니다".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniff_all_formats_and_distinguish_avif_from_mp4() {
        assert_eq!(
            sniff_format(&[0xFF, 0xD8, 0xFF, 0xE0]),
            Some(FileFormat::Jpg)
        );
        assert_eq!(
            sniff_format(b"\x89PNG\r\n\x1a\nxxxx"),
            Some(FileFormat::Png)
        );
        assert_eq!(
            sniff_format(b"RIFF\x00\x00\x00\x00WEBP"),
            Some(FileFormat::Webp)
        );
        assert_eq!(sniff_format(b"GIF89a......"), Some(FileFormat::Gif));
        assert_eq!(
            sniff_format(b"\x00\x00\x00\x18ftypisom"),
            Some(FileFormat::Mp4)
        );
        assert_eq!(
            sniff_format(b"\x00\x00\x00\x18ftypavif"),
            Some(FileFormat::Avif)
        );
        assert_eq!(
            sniff_format(&[0x1A, 0x45, 0xDF, 0xA3, 0x01]),
            Some(FileFormat::Webm)
        );
        assert_eq!(sniff_format(b"<html>not media</html>"), None);
    }

    #[test]
    fn upgrades_x_image_url_cleanly() {
        assert_eq!(
            upgrade_x_image_url("https://pbs.twimg.com/media/ABC?format=png&name=small"),
            "https://pbs.twimg.com/media/ABC?format=png&name=orig"
        );
        assert_eq!(
            upgrade_x_image_url("https://pbs.twimg.com/media/ABC.jpg"),
            "https://pbs.twimg.com/media/ABC.jpg?name=orig"
        );
        assert_eq!(
            upgrade_x_image_url("https://pbs.twimg.com/media/ABC.jpg?name=large"),
            "https://pbs.twimg.com/media/ABC.jpg?name=orig"
        );
    }

    #[test]
    fn expands_pinterest_originals_candidates() {
        let c = pinterest_image_candidates("https://i.pinimg.com/736x/ab/cd/ef/abcdef1234.jpg");
        assert_eq!(
            c[0],
            "https://i.pinimg.com/originals/ab/cd/ef/abcdef1234.jpg"
        );
        assert_eq!(
            c[1],
            "https://i.pinimg.com/originals/ab/cd/ef/abcdef1234.png"
        );
        assert_eq!(
            c[2],
            "https://i.pinimg.com/originals/ab/cd/ef/abcdef1234.webp"
        );
        assert!(c.contains(&"https://i.pinimg.com/736x/ab/cd/ef/abcdef1234.jpg".to_string()));
    }

    #[test]
    fn hls_ffmpeg_whitelist_never_allows_remote_protocols() {
        let wl = HLS_FFMPEG_PROTOCOL_WHITELIST;
        assert!(wl.split(',').any(|p| p == "file"));
        for banned in [
            "http", "https", "tcp", "udp", "rtmp", "rtmps", "ftp", "concat", "subfile",
        ] {
            assert!(
                !wl.split(',').any(|p| p == banned),
                "{banned} must never be in the ffmpeg protocol whitelist"
            );
        }
        assert!(!crate::net::url_allowed(
            "https://evil.example.com/a.m3u8",
            false
        ));
        assert!(crate::net::url_allowed(
            "https://v1.pinimg.com/videos/iht/hls/aa/bb/x.m3u8",
            false
        ));
    }

    #[test]
    fn hls_references_rejects_unterminated_uri_and_collects_all_uris() {
        assert!(
            hls_references("#EXT-X-KEY:METHOD=AES-128,URI=\"https://i.pinimg.com/k\n").is_err()
        );

        let text = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"https://i.pinimg.com/key\"\n#EXT-X-MAP:URI=\"https://i.pinimg.com/init.mp4\"\nseg1.ts\nhttps://i.pinimg.com/seg2.ts\n#EXT-X-ENDLIST\n";
        let refs = hls_references(text).unwrap();
        assert!(refs.contains(&"https://i.pinimg.com/key".to_string()));
        assert!(refs.contains(&"https://i.pinimg.com/init.mp4".to_string()));
        assert!(refs.contains(&"seg1.ts".to_string()));
        assert!(refs.contains(&"https://i.pinimg.com/seg2.ts".to_string()));
        assert_eq!(refs.len(), 4);
    }

    #[test]
    fn hls_private_and_loopback_refs_are_rejected_without_test_mode() {
        // 사설/루프백/링크로컬 세그먼트·재생 목록은 url_allowed 가 거부해야 한다.
        for bad in [
            "http://127.0.0.1:8080/seg.ts",
            "http://192.168.0.10/seg.ts",
            "http://169.254.169.254/latest/meta-data",
            "file:///C:/Windows/win.ini",
            "https://evil.example.com/seg.ts",
        ] {
            assert!(
                !crate::net::url_allowed(bad, false),
                "{bad} must be rejected"
            );
        }
        // 테스트 모드에서도 루프백 + 유효 포트만 허용한다.
        assert!(crate::net::url_allowed(
            "http://127.0.0.1:8080/seg.ts",
            true
        ));
        assert!(!crate::net::url_allowed("http://127.0.0.1:0/seg.ts", true));
        assert!(!crate::net::url_allowed(
            "http://10.0.0.5:8080/seg.ts",
            true
        ));
    }

    #[test]
    fn hls_bounds_are_conservative() {
        const { assert!(HLS_PLAYLIST_MAX_BYTES <= 4 * 1024 * 1024) };
        const { assert!(HLS_MAX_DEPTH <= 8) };
        const { assert!(HLS_MAX_SEGMENTS <= 50_000) };
        const { assert!(HLS_MAX_TOTAL_BYTES <= 1024 * 1024 * 1024) };
        const { assert!(FFMPEG_MAX_OUTPUT_BYTES <= 1024 * 1024 * 1024) };
        assert!(FFMPEG_TIMEOUT <= Duration::from_secs(1200));
        assert!(POSTER_FFMPEG_TIMEOUT <= Duration::from_secs(60));
    }

    #[test]
    fn child_playlist_caps_unsupported_uri_tags_and_streaming_budget_are_enforced() {
        use std::sync::Mutex;

        struct MapClient(Mutex<Vec<(String, Vec<u8>)>>);
        impl HttpFetcher for MapClient {
            fn get(
                &self,
                url: &str,
                _kind: FetchKind,
                sink: &mut dyn Write,
            ) -> Result<u16, crate::net::NetError> {
                let guard = self.0.lock().unwrap();
                if let Some((_, body)) = guard.iter().find(|(u, _)| u == url) {
                    sink.write_all(body)
                        .map_err(|e| crate::net::NetError::Sink(e.to_string()))?;
                    return Ok(200);
                }
                Ok(404)
            }
        }

        let tmp = std::env::temp_dir().join(format!("refclip_hls_p1_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        // P1-01: EXT-X-PART 등 지원되지 않는 URI 태그가 포함된 하위 플레이리스트 거부.
        let master =
            b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100\nhttps://v1.pinimg.com/videos/var.m3u8\n";
        let bad_child =
            b"#EXTM3U\n#EXT-X-PART:DURATION=1,URI=\"https://evil.example.com/p.ts\"\nseg1.ts\n";
        let client = MapClient(Mutex::new(vec![
            (
                "https://v1.pinimg.com/videos/master.m3u8".into(),
                master.to_vec(),
            ),
            (
                "https://v1.pinimg.com/videos/var.m3u8".into(),
                bad_child.to_vec(),
            ),
        ]));
        let mut dl = HlsDownload {
            client: &client,
            allow_loopback: false,
            dir: &tmp,
            seq: 0,
            hls_budget: Arc::new(TransferBudget::new(HLS_MAX_TOTAL_BYTES)),
        };
        let err = build_local_playlist(
            &mut dl,
            &tmp,
            "https://v1.pinimg.com/videos/master.m3u8",
            std::str::from_utf8(master).unwrap(),
            0,
        )
        .unwrap_err();
        assert!(err.contains("지원하지 않는 HLS URI 태그"), "{err}");

        // P1-R2-01: 허용되지 않은 태그와 복수 URI 속성은 마스터/미디어 분기 전에 hls_references 단계에서 fail-closed 거부한다.
        let bad_media_tag =
            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,URI=\"https://v1.pinimg.com/a.aac\"\nseg1.ts\n";
        assert!(hls_references(bad_media_tag).is_err());
        let bad_master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100,URI=\"https://v1.pinimg.com/a.m3u8\"\nhttps://v1.pinimg.com/b.m3u8\n";
        assert!(hls_references(bad_master).is_err());
        assert!(build_local_playlist(
            &mut dl,
            &tmp,
            "https://v1.pinimg.com/videos/master.m3u8",
            bad_master,
            0
        )
        .is_err());
        let master_with_key = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100\n#EXT-X-KEY:URI=\"https://v1.pinimg.com/k.key\"\n";
        assert!(build_local_playlist(
            &mut dl,
            &tmp,
            "https://v1.pinimg.com/videos/master.m3u8",
            master_with_key,
            0
        )
        .is_err());
        let ok_master =
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100\nhttps://v1.pinimg.com/videos/ok_var.m3u8\n";
        let master_var_client = MapClient(Mutex::new(vec![
            (
                "https://v1.pinimg.com/videos/ok_var.m3u8".into(),
                b"#EXTM3U\nseg1.ts\n".to_vec(),
            ),
            (
                "https://v1.pinimg.com/videos/seg1.ts".into(),
                b"VARSEG".to_vec(),
            ),
        ]));
        let mut dl_master = HlsDownload {
            client: &master_var_client,
            allow_loopback: false,
            dir: &tmp,
            seq: 0,
            hls_budget: Arc::new(TransferBudget::new(HLS_MAX_TOTAL_BYTES)),
        };
        build_local_playlist(
            &mut dl_master,
            &tmp,
            "https://v1.pinimg.com/videos/master.m3u8",
            ok_master,
            0,
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(tmp.join("index.m3u8")).unwrap(),
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000000\nvariant.m3u8\n"
        );
        assert!(is_safe_local_ref("seg_00001.ts"));
        assert!(!is_safe_local_ref("evil.ts"));
        assert!(!is_safe_local_ref("seg_../evil.ts"));

        // P1-08: tiny HLS budget stops download mid-stream.
        let tiny_budget = Arc::new(TransferBudget::new(5));
        let mut dl_small = HlsDownload {
            client: &MapClient(Mutex::new(vec![(
                "https://v1.pinimg.com/videos/seg1.ts".into(),
                b"0123456789".to_vec(),
            )])),
            allow_loopback: false,
            dir: &tmp,
            seq: 0,
            hls_budget: tiny_budget,
        };
        assert!(dl_small
            .download_media("https://v1.pinimg.com/videos/seg1.ts", "ts")
            .is_err());

        // P1-R2-01 (R6/R7): 빈 속성, 빈 비인용 값(METHOD=), 중복 속성, 속성 간 공백, 제어문자,
        //   LL-HLS 빈 속성 목록 태그, 쉼표 누락(= in unquoted value), 앞뒤 탭(\t) 모두 거부한다.
        for bad_attr in [
            "#EXTM3U\n#EXT-X-KEY:\nseg1.ts\n",
            "#EXTM3U\n#EXT-X-KEY:METHOD=,URI=\"https://v1.pinimg.com/k.key\"\nseg1.ts\n",
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,METHOD=NONE,URI=\"https://v1.pinimg.com/k.key\"\nseg1.ts\n",
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128 , URI=\"https://v1.pinimg.com/k.key\"\nseg1.ts\n",
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"https://v1.pinimg.com/k\0.key\"\nseg1.ts\n",
            "#EXTM3U\n#EXT-X-SERVER-CONTROL:\nseg1.ts\n",
            "#EXTM3U\n#EXT-X-PART-INF:\nseg1.ts\n",
            "#EXTM3U\n#EXT-X-KEY:METHOD=NONEIV=0x1\nseg1.ts\n",
            "#EXTM3U\n#EXT-X-KEY:METHOD=NONE\t\nseg1.ts\n",
            "#EXTM3U\n\t#EXT-X-KEY:METHOD=NONE\nseg1.ts\n",
        ] {
            assert!(hls_references(bad_attr).is_err(), "must reject malformed attr: {bad_attr}");
        }
        assert!(extract_tag_uris("#EXT-X-SERVER-CONTROL:").is_err());
        assert!(extract_tag_uris("#EXT-X-PART-INF:").is_err());
        assert!(extract_tag_uris("#EXT-X-KEY:METHOD=NONEIV=0x1").is_err());
        assert!(extract_tag_uris("#EXT-X-KEY:METHOD=NONE\t").is_err());
        assert!(extract_tag_uris("\t#EXT-X-KEY:METHOD=NONE").is_err());

        // P1-R2-01: 정상 KEY/MAP 재작성 문자열 정확 일치 검증(이중 URI=" 접두사 회귀 방지).
        let ok_child = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXT-X-KEY:METHOD=AES-128,URI=\"https://v1.pinimg.com/k.key\"\nseg1.ts\n";
        let ok_client = MapClient(Mutex::new(vec![
            (
                "https://v1.pinimg.com/videos/init.mp4".into(),
                b"INIT".to_vec(),
            ),
            ("https://v1.pinimg.com/k.key".into(), b"KEY!".to_vec()),
            (
                "https://v1.pinimg.com/videos/seg1.ts".into(),
                b"SEG1".to_vec(),
            ),
        ]));
        let mut dl_ok = HlsDownload {
            client: &ok_client,
            allow_loopback: false,
            dir: &tmp,
            seq: 0,
            hls_budget: Arc::new(TransferBudget::new(HLS_MAX_TOTAL_BYTES)),
        };
        build_local_playlist(
            &mut dl_ok,
            &tmp,
            "https://v1.pinimg.com/videos/var.m3u8",
            ok_child,
            0,
        )
        .unwrap();
        let rewritten = fs::read_to_string(tmp.join("index.m3u8")).unwrap();
        assert_eq!(
            rewritten,
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-MAP:URI=\"seg_00001.init\"\n#EXT-X-KEY:METHOD=AES-128,URI=\"seg_00002.key\"\nseg_00003.ts\n"
        );
        assert!(!rewritten.contains("URI=\"URI=\""));

        // P1-R2-01: 한 줄에 복수 URI 속성 포함 시 hls_references 단계에서 즉시 거부.
        let multi = "#EXTM3U\n#EXT-X-KEY:URI=\"https://v1.pinimg.com/a.key\",URI=\"http://127.0.0.1/evil\"\n";
        assert!(hls_references(multi).is_err());
        assert!(build_local_playlist(
            &mut dl_ok,
            &tmp,
            "https://v1.pinimg.com/videos/var.m3u8",
            multi,
            0
        )
        .is_err());
        // P1-R2-01: unquoted stray quotes (BOGUS=x",URI="...) must be rejected fail-closed.
        let bogus_quotes =
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,BOGUS=x\",URI=\"https://evil.example.com/outside.key\"\n";
        assert!(hls_references(bogus_quotes).is_err());
        assert!(build_local_playlist(
            &mut dl_ok,
            &tmp,
            "https://v1.pinimg.com/videos/var.m3u8",
            bogus_quotes,
            0
        )
        .is_err());

        // P1-R2-03: 포스터 FFmpeg 명령은 file 프로토콜 화이트리스트와 출력 크기(-fs) 상한을 강제한다.
        let cmd = build_poster_ffmpeg_cmd(
            Path::new("ffmpeg"),
            "0.5",
            &tmp.join("in.mp4"),
            &tmp.join("out.jpg"),
        );
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let wl_pos = args
            .iter()
            .position(|a| a == "-protocol_whitelist")
            .expect("whitelist arg");
        assert_eq!(args.get(wl_pos + 1).map(String::as_str), Some("file"));
        assert!(args.contains(&"-fs".to_string()));

        // P1-R2-03: status.success() 인데 출력 파일이 없거나 크기 상한을 넘기면 fail-closed 거부 및 정리.
        let ok_exit_cmd = || {
            #[cfg(windows)]
            {
                let mut c = Command::new("cmd");
                c.args(["/C", "exit", "0"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW);
                c
            }
            #[cfg(not(windows))]
            {
                let mut c = Command::new("true");
                c.stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                c
            }
        };
        let missing_out = tmp.join("missing_out.mp4");
        let missing_err = run_with_timeout(
            ok_exit_cmd(),
            Duration::from_secs(2),
            Some((&missing_out, 1024)),
        )
        .unwrap_err();
        assert!(missing_err.contains("확인 실패"), "{missing_err}");

        let big_out = tmp.join("big_out.mp4");
        fs::write(&big_out, vec![b'X'; 64]).unwrap();
        let big_err = run_with_timeout(ok_exit_cmd(), Duration::from_secs(2), Some((&big_out, 32)))
            .unwrap_err();
        assert!(big_err.contains("크기 상한"), "{big_err}");
        assert!(!big_out.exists(), "oversized output must be removed");

        #[cfg(windows)]
        {
            let fake_ffmpeg = tmp.join("fake_ffmpeg.cmd");
            fs::write(&fake_ffmpeg, "@echo off\r\nexit /b 0\r\n").unwrap();
            let hls_idx = tmp.join("index.m3u8");
            for (name, bytes) in [
                ("trunc_raw.mp4", b"NOT_VALID_MP4".as_slice()),
                // P1-R2-03: ftyp 매직 헤더(12B)는 맞지만 declared box(24B)가 절단된 경우 거부해야 한다.
                ("trunc_ftyp.mp4", b"\x00\x00\x00\x18ftypisom".as_slice()),
                // P1-R2-03: ftyp 박스(24B)는 완전하지만 후속 moov 박스가 절단된 경우 거부해야 한다.
                (
                    "trunc_moov.mp4",
                    b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isommp41\x00\x00\x00\x40moov\x00\x00\x00\x00"
                        .as_slice(),
                ),
                // P1-R2-03 (R6): 헤더만 있는 24B MP4 및 잘린 내부 trak 박스가 든 48B MP4도 거부해야 한다.
                (
                    "empty_24b_shells.mp4",
                    b"\x00\x00\x00\x08ftyp\x00\x00\x00\x08moov\x00\x00\x00\x08mdat".as_slice(),
                ),
                (
                    "trunc_inner_trak.mp4",
                    b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isommp41\x00\x00\x00\x18moov\x00\x00\x00\x20trak\x00\x00\x00\x00\x00\x00\x00\x00"
                        .as_slice(),
                ),
            ] {
                let p = tmp.join(name);
                fs::write(&p, bytes).unwrap();
                let err = run_ffmpeg_hls(&fake_ffmpeg, &hls_idx, &p).unwrap_err();
                assert!(err.contains("HLS 출력"), "{name}: {err}");
                assert!(!p.exists(), "{name} truncated MP4 must be removed");
            }
            // 완전한 최소 ISO BMFF MP4(ftyp + moov[mvhd + trak[tkhd + mdia[mdhd+hdlr+minf[stbl]]]] + mdat)는 통과해야 한다.
            fn make_bmff_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
                let mut v = ((payload.len() as u32) + 8).to_be_bytes().to_vec();
                v.extend_from_slice(kind);
                v.extend_from_slice(payload);
                v
            }
            let make_min_mp4 =
                |mvhd_len: usize, tkhd_len: usize, mdhd_len: usize, mdhd_ver: u8| -> Vec<u8> {
                    let stbl = make_bmff_box(b"stbl", &make_bmff_box(b"stts", &[0u8; 8]));
                    let minf = make_bmff_box(b"minf", &stbl);
                    let mut mdhd_payload = vec![0u8; mdhd_len];
                    if !mdhd_payload.is_empty() {
                        mdhd_payload[0] = mdhd_ver;
                    }
                    let mut mdia_body = Vec::new();
                    mdia_body.extend_from_slice(&make_bmff_box(b"mdhd", &mdhd_payload));
                    mdia_body.extend_from_slice(&make_bmff_box(b"hdlr", &[0u8; 24]));
                    mdia_body.extend_from_slice(&minf);
                    let mdia = make_bmff_box(b"mdia", &mdia_body);
                    let mut trak_body = Vec::new();
                    trak_body.extend_from_slice(&make_bmff_box(b"tkhd", &vec![0u8; tkhd_len]));
                    trak_body.extend_from_slice(&mdia);
                    let trak = make_bmff_box(b"trak", &trak_body);
                    let mut moov_body = Vec::new();
                    moov_body.extend_from_slice(&make_bmff_box(b"mvhd", &vec![0u8; mvhd_len]));
                    moov_body.extend_from_slice(&trak);
                    let moov = make_bmff_box(b"moov", &moov_body);
                    let mut valid = Vec::new();
                    valid.extend_from_slice(b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isommp41");
                    valid.extend_from_slice(&moov);
                    valid.extend_from_slice(&make_bmff_box(b"mdat", b"FRAME"));
                    valid
                };

            let ok_mp4 = tmp.join("valid_min.mp4");
            fs::write(&ok_mp4, make_min_mp4(100, 84, 24, 0)).unwrap();
            validate_mp4_container(&ok_mp4).unwrap();

            // P1-R2-03 (R7): Version 0 FullBox 각각 4B 부족(mvhd 96, tkhd 80, mdhd 20), 복합 부족,
            //   미지원 FullBox 버전(v=2) 모두 거부되어야 한다.
            for (fname, data) in [
                ("trunc_mvhd_96.mp4", make_min_mp4(96, 84, 24, 0)),
                ("trunc_tkhd_80.mp4", make_min_mp4(100, 80, 24, 0)),
                ("trunc_mdhd_20.mp4", make_min_mp4(100, 84, 20, 0)),
                ("trunc_all_three.mp4", make_min_mp4(96, 80, 20, 0)),
                ("bad_mdhd_v2.mp4", make_min_mp4(100, 84, 36, 2)),
            ] {
                let p = tmp.join(fname);
                fs::write(&p, &data).unwrap();
                assert!(
                    validate_mp4_container(&p).is_err(),
                    "{fname} must fail FullBox size/version check"
                );
            }
        }

        let _ = fs::remove_dir_all(&tmp);
    }
}
