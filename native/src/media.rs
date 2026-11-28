//! 미디어 형식(매직바이트) 검증, URL 원본 업그레이드, ffmpeg HLS remux 및 포스터 추출.

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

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

/// HLS `.m3u8` 스트림을 재인코딩 없이 MP4 로 remux 한다(`-c copy -movflags +faststart`).
pub fn remux_hls_to_mp4(ffmpeg_bin: &Path, m3u8_url: &str, out_mp4: &Path) -> Result<(), String> {
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args([
        "-nostdin",
        "-y",
        "-loglevel",
        "error",
        "-user_agent",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/131.0.0.0",
        "-i",
        m3u8_url,
        "-c",
        "copy",
        "-bsf:a",
        "aac_adtstoasc",
        "-movflags",
        "+faststart",
    ])
    .arg(out_mp4)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let output = cmd
        .output()
        .map_err(|e| format!("ffmpeg 실행 실패 ({}): {e}", ffmpeg_bin.display()))?;
    if !output.status.success() {
        // 일부 무음 HLS 스트림은 `-bsf:a aac_adtstoasc` 없이 재시도
        let mut retry = Command::new(ffmpeg_bin);
        retry
            .args([
                "-nostdin",
                "-y",
                "-loglevel",
                "error",
                "-user_agent",
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/131.0.0.0",
                "-i",
                m3u8_url,
                "-c",
                "copy",
                "-movflags",
                "+faststart",
            ])
            .arg(out_mp4)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        retry.creation_flags(CREATE_NO_WINDOW);
        let retry_out = retry
            .output()
            .map_err(|e| format!("ffmpeg 재시도 실패: {e}"))?;
        if !retry_out.status.success() {
            let err = String::from_utf8_lossy(&retry_out.stderr);
            let _ = fs::remove_file(out_mp4);
            return Err(format!("HLS remux 실패: {}", err.trim()));
        }
    }
    match sniff_file(out_mp4) {
        Ok(FileFormat::Mp4) => Ok(()),
        Ok(other) => {
            let _ = fs::remove_file(out_mp4);
            Err(format!("HLS 출력이 MP4가 아님: {}", other.ext()))
        }
        Err(e) => {
            let _ = fs::remove_file(out_mp4);
            Err(format!("HLS 출력 검증 실패: {e}"))
        }
    }
}

/// MP4 영상에서 첫 화면 포스터 JPEG 을 추출한다(0.5초 -> 실패 시 0초 폴백).
pub fn extract_video_poster(
    ffmpeg_bin: &Path,
    mp4_path: &Path,
    out_jpg: &Path,
) -> Result<(), String> {
    for seek in ["0.5", "0"] {
        let mut cmd = Command::new(ffmpeg_bin);
        cmd.args(["-nostdin", "-y", "-loglevel", "error", "-ss", seek, "-i"])
            .arg(mp4_path)
            .args(["-frames:v", "1", "-q:v", "2"])
            .arg(out_jpg)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        if let Ok(out) = cmd.output() {
            if out.status.success() && matches!(sniff_file(out_jpg), Ok(FileFormat::Jpg)) {
                return Ok(());
            }
        }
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
}
