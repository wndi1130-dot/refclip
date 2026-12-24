//! 경로·도구 설정.
//!
//! 우선순위:
//! 1. 환경변수 (`REFCLIP_COLLECTION_ROOT`, `REFCLIP_ORIGINALS_ROOT`, `REFCLIP_REFGALLERY_BIN` 등)
//! 2. 실행 파일 옆 로컬 설정 파일 (`refclip.config.json`, 또는 `REFCLIP_CONFIG` 경로)
//! 3. 이식성 있는 기본값 (`~/RefClip/collection`, `~/RefClip/originals`, 실행 파일 옆 `refgallery`/`refserve`)

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

pub const DEFAULT_X_SECTION: &str = "22_X(미분류)";
pub const DEFAULT_PIN_SECTION: &str = "23_핀터레스트(미분류)";
pub const DEFAULT_SERVE_PORT: u16 = 5191;

#[derive(Debug, Default, Deserialize)]
struct FileConfig {
    collection_root: Option<String>,
    originals_root: Option<String>,
    archive_dir: Option<String>,
    refgallery_bin: Option<String>,
    refserve_bin: Option<String>,
    ffmpeg_bin: Option<String>,
    default_x_section: Option<String>,
    default_pin_section: Option<String>,
    serve_port: Option<u16>,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub collection_root: PathBuf,
    pub originals_root: PathBuf,
    pub archive_dir: PathBuf,
    pub refgallery_bin: PathBuf,
    pub refserve_bin: PathBuf,
    pub ffmpeg_bin: PathBuf,
    pub default_x_section: String,
    pub default_pin_section: String,
    pub serve_port: u16,
    pub allow_loopback_http: bool,
    /// 설정 파일을 읽거나 해석하지 못했을 때의 이유(파일 경로 + 원인).
    /// 값이 있으면 요청 처리를 거절해 엉뚱한 기본 폴더에 쓰지 않는다.
    pub config_error: Option<String>,
}

fn exe_dir() -> Option<PathBuf> {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

fn default_home_base() -> PathBuf {
    if let Some(p) = env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(p).join("RefClip");
    }
    if let Some(p) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(p).join("RefClip");
    }
    PathBuf::from("RefClip")
}

fn config_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(p) = env::var_os("REFCLIP_CONFIG").filter(|v| !v.is_empty()) {
        candidates.push(PathBuf::from(p));
    }
    if let Some(dir) = exe_dir() {
        candidates.push(dir.join("refclip.config.json"));
        if let Some(parent) = dir.parent() {
            candidates.push(parent.join("refclip.config.json"));
            candidates.push(parent.join("bin").join("refclip.config.json"));
        }
    }
    if let Ok(manifest_dir) = env::var("CARGO_MANIFEST_DIR") {
        let p = PathBuf::from(manifest_dir);
        if let Some(repo_root) = p.parent() {
            candidates.push(repo_root.join("bin").join("refclip.config.json"));
            candidates.push(repo_root.join("refclip.config.json"));
        }
    }
    candidates
}

/// 후보를 우선순위대로 훑어 **처음 존재하는** 설정 파일만 읽는다.
/// 그 파일을 읽지 못하거나 JSON 이 틀리면 다른 후보나 기본값으로 넘어가지 않고 오류로 남긴다.
fn load_file_config_from(candidates: &[PathBuf]) -> (FileConfig, Option<String>) {
    for cand in candidates {
        if !cand.is_file() {
            continue;
        }
        let text = match fs::read_to_string(cand) {
            Ok(text) => text,
            Err(e) => {
                let reason = format!("설정 파일을 읽지 못했습니다 {}: {e}", cand.display());
                return (FileConfig::default(), Some(reason));
            }
        };
        // 메모장이 붙이는 UTF-8 BOM 을 JSON 파서가 거부하므로 먼저 떼어 낸다.
        let body = text.strip_prefix('\u{feff}').unwrap_or(text.as_str());
        // 빈 파일은 아직 아무것도 정하지 않은 것이다. 틀린 설정으로 보지 않는다.
        if body.trim().is_empty() {
            continue;
        }
        return match serde_json::from_str::<FileConfig>(body) {
            Ok(parsed) => (parsed, None),
            Err(e) => {
                let reason = format!("설정 파일 JSON 해석 실패 {}: {e}", cand.display());
                (FileConfig::default(), Some(reason))
            }
        };
    }
    (FileConfig::default(), None)
}

fn load_file_config() -> (FileConfig, Option<String>) {
    load_file_config_from(&config_candidates())
}

fn bin_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

fn detect_companion_bin(env_key: &str, cfg_val: Option<&str>, base_name: &str) -> PathBuf {
    if let Some(p) = env::var_os(env_key).filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(p) = cfg_val.filter(|s| !s.trim().is_empty()) {
        let pb = PathBuf::from(p.trim());
        if pb.is_file() {
            return pb;
        }
    }
    let fname = bin_name(base_name);
    let mut probes = Vec::new();
    if let Some(dir) = exe_dir() {
        probes.push(dir.join(&fname));
        if let Some(parent) = dir.parent() {
            probes.push(parent.join("bin").join(&fname));
        }
    }
    if let Ok(manifest_dir) = env::var("CARGO_MANIFEST_DIR") {
        let p = PathBuf::from(manifest_dir);
        if let Some(repo_root) = p.parent() {
            probes.push(repo_root.join("bin").join(&fname));
            probes.push(
                repo_root
                    .join("gallery")
                    .join("target")
                    .join("release")
                    .join(&fname),
            );
            probes.push(
                repo_root
                    .join("gallery")
                    .join("target")
                    .join("debug")
                    .join(&fname),
            );
        }
    }
    for cand in probes {
        if cand.is_file() {
            return cand;
        }
    }
    if let Some(p) = cfg_val.filter(|s| !s.trim().is_empty()) {
        return PathBuf::from(p.trim());
    }
    PathBuf::from(fname)
}

impl Config {
    pub fn from_env() -> Self {
        let (fcfg, config_error) = load_file_config();
        let home_base = default_home_base();
        let collection_root = resolve_path(
            "REFCLIP_COLLECTION_ROOT",
            fcfg.collection_root.as_deref(),
            home_base.join("collection"),
        );
        let originals_root = resolve_path(
            "REFCLIP_ORIGINALS_ROOT",
            fcfg.originals_root.as_deref(),
            home_base.join("originals"),
        );
        let archive_dir = resolve_path(
            "REFCLIP_ARCHIVE_DIR",
            fcfg.archive_dir.as_deref(),
            originals_root.join("refclip"),
        );
        let refgallery_bin = detect_companion_bin(
            "REFCLIP_REFGALLERY_BIN",
            fcfg.refgallery_bin.as_deref(),
            "refgallery",
        );
        let refserve_bin = detect_companion_bin(
            "REFCLIP_REFSERVE_BIN",
            fcfg.refserve_bin.as_deref(),
            "refserve",
        );
        let ffmpeg_bin = detect_ffmpeg_with_fallback(fcfg.ffmpeg_bin.as_deref());
        let serve_port = env::var("REFCLIP_SERVE_PORT")
            .ok()
            .and_then(|s| s.parse().ok())
            .or(fcfg.serve_port)
            .unwrap_or(DEFAULT_SERVE_PORT);
        let allow_loopback_http = env::var("REFCLIP_ALLOW_LOOPBACK_TEST")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

        Self {
            collection_root,
            originals_root,
            archive_dir,
            refgallery_bin,
            refserve_bin,
            ffmpeg_bin,
            default_x_section: env::var("REFCLIP_DEFAULT_X_SECTION")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .or(fcfg.default_x_section)
                .unwrap_or_else(|| DEFAULT_X_SECTION.to_string()),
            default_pin_section: env::var("REFCLIP_DEFAULT_PIN_SECTION")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .or(fcfg.default_pin_section)
                .unwrap_or_else(|| DEFAULT_PIN_SECTION.to_string()),
            serve_port,
            allow_loopback_http,
            config_error,
        }
    }

    pub fn for_test(collection_root: PathBuf, originals_root: PathBuf) -> Self {
        let (fcfg, _) = load_file_config();
        let archive_dir = originals_root.join("refclip");
        Self {
            collection_root,
            originals_root,
            archive_dir,
            refgallery_bin: detect_companion_bin(
                "REFCLIP_REFGALLERY_BIN",
                fcfg.refgallery_bin.as_deref(),
                "refgallery",
            ),
            refserve_bin: detect_companion_bin(
                "REFCLIP_REFSERVE_BIN",
                fcfg.refserve_bin.as_deref(),
                "refserve",
            ),
            ffmpeg_bin: detect_ffmpeg_with_fallback(fcfg.ffmpeg_bin.as_deref()),
            default_x_section: DEFAULT_X_SECTION.to_string(),
            default_pin_section: DEFAULT_PIN_SECTION.to_string(),
            serve_port: DEFAULT_SERVE_PORT,
            allow_loopback_http: true,
            config_error: None,
        }
    }

    pub fn default_section_for(&self, platform: &str) -> &str {
        match platform {
            "pinterest" => &self.default_pin_section,
            _ => &self.default_x_section,
        }
    }

    pub fn html_path(&self) -> PathBuf {
        self.collection_root.join("00_모아보기.html")
    }
}

fn resolve_path(env_key: &str, cfg_val: Option<&str>, fallback: PathBuf) -> PathBuf {
    if let Some(p) = env::var_os(env_key).filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(p) = cfg_val.filter(|s| !s.trim().is_empty()) {
        return PathBuf::from(p.trim());
    }
    fallback
}

pub fn detect_ffmpeg() -> PathBuf {
    detect_ffmpeg_with_fallback(None)
}

fn detect_ffmpeg_with_fallback(cfg_val: Option<&str>) -> PathBuf {
    if let Some(p) = env::var_os("REFCLIP_FFMPEG_BIN").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(p) = cfg_val.filter(|s| !s.trim().is_empty()) {
        return PathBuf::from(p.trim());
    }
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        let winget = Path::new(&local)
            .join("Microsoft")
            .join("WinGet")
            .join("Links")
            .join("ffmpeg.exe");
        if winget.is_file() {
            return winget;
        }
    }
    PathBuf::from("ffmpeg")
}

/// 한국 표준시(KST, UTC+9) 기준 오늘 날짜와 타임스탬프.
pub fn now_kst_date_and_iso() -> (String, String, String) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
        + 9 * 3600;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let (y, m, d) = civil_from_days(days);
    let ymd_compact = format!("{y:04}{m:02}{d:02}");
    let ym = format!("{y:04}-{m:02}");
    let iso = format!("{y:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}+09:00");
    (ymd_compact, ym, iso)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    // Howard Hinnant's civil-from-days algorithm
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_config_dir(tag: &str) -> PathBuf {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!("refclip_cfg_{tag}_{}_{nanos}", std::process::id());
        let dir = env::temp_dir().join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn civil_epoch_and_leap() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19782), (2024, 2, 29));
        assert_eq!(civil_from_days(19783), (2024, 3, 1));
    }

    #[test]
    fn load_file_config_accepts_utf8_bom() {
        let dir = temp_config_dir("bom");
        let path = dir.join("refclip.config.json");
        fs::write(
            &path,
            "\u{feff}{\"collection_root\": \"D:\\\\col\", \"serve_port\": 5300}\n",
        )
        .unwrap();
        let (cfg, err) = load_file_config_from(std::slice::from_ref(&path));
        assert!(
            err.is_none(),
            "BOM must not be reported as an error: {err:?}"
        );
        assert_eq!(cfg.collection_root.as_deref(), Some("D:\\col"));
        assert_eq!(cfg.serve_port, Some(5300));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_file_config_reports_broken_json_with_path_and_position() {
        let dir = temp_config_dir("broken");
        let path = dir.join("refclip.config.json");
        fs::write(
            &path,
            "{\n  \"collection_root\": \"D:\\\\col\",\n  \"serve_port\": 5191,\n}\n",
        )
        .unwrap();
        let (cfg, err) = load_file_config_from(std::slice::from_ref(&path));
        let err = err.expect("trailing comma must be reported, not silently ignored");
        assert!(err.contains(&path.display().to_string()), "reason: {err}");
        assert!(err.contains("line"), "reason must carry a line: {err}");
        assert!(err.contains("column"), "reason must carry a column: {err}");
        assert!(cfg.collection_root.is_none(), "no partial parse is kept");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_file_config_loads_valid_file() {
        let dir = temp_config_dir("valid");
        let path = dir.join("refclip.config.json");
        fs::write(
            &path,
            "{\"collection_root\": \"D:\\\\col\", \"originals_root\": \"D:\\\\orig\"}\n",
        )
        .unwrap();
        let (cfg, err) = load_file_config_from(std::slice::from_ref(&path));
        assert!(err.is_none(), "valid file must not error: {err:?}");
        assert_eq!(cfg.collection_root.as_deref(), Some("D:\\col"));
        assert_eq!(cfg.originals_root.as_deref(), Some("D:\\orig"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_file_config_treats_a_blank_file_as_not_configured() {
        let dir = temp_config_dir("blank");
        let path = dir.join("refclip.config.json");
        for text in ["", "\r\n", "\u{feff}\n"] {
            fs::write(&path, text).unwrap();
            let (cfg, err) = load_file_config_from(std::slice::from_ref(&path));
            assert!(
                err.is_none(),
                "blank file must not block saving: {text:?} {err:?}"
            );
            assert!(cfg.collection_root.is_none());
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_file_config_without_any_file_is_default_and_error_free() {
        let dir = temp_config_dir("missing");
        let missing = dir.join("nope").join("refclip.config.json");
        let (cfg, err) = load_file_config_from(&[missing]);
        assert!(err.is_none(), "absent config file is not an error: {err:?}");
        assert!(cfg.collection_root.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_file_config_does_not_fall_through_past_first_existing_file() {
        let dir = temp_config_dir("first_broken");
        let first = dir.join("refclip.config.json");
        let second = dir.join("fallback.json");
        fs::write(&first, "{ \"collection_root\": , }\n").unwrap();
        fs::write(&second, "{\"collection_root\": \"D:\\\\good\"}\n").unwrap();
        let (cfg, err) = load_file_config_from(&[first.clone(), second]);
        let err = err.expect("broken first candidate must stop the search");
        assert!(err.contains(&first.display().to_string()), "reason: {err}");
        assert!(
            cfg.collection_root.is_none(),
            "must not use the next candidate"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
