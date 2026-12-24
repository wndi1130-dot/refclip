//! `한글이름-영어원문` 파일명 규칙 생성 및 안전성 검증 (`refgallery` 100% 호환).

use std::path::{Path, PathBuf};

pub const MAX_FULL_PATH_CHARS: usize = 235;
const FORBIDDEN: [char; 9] = ['\\', '/', ':', '*', '?', '"', '<', '>', '|'];

const RESERVED_DEVICE_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Windows 예약 장치 이름(`CON`, `PRN`, `AUX`, `NUL`, `COM1..9`, `LPT1..9`)인가?
/// Windows 는 `CON.txt` 처럼 확장자가 붙어도 예약 이름으로 취급하므로 첫 점 앞부분으로 판정한다.
pub fn is_reserved_windows_name(segment: &str) -> bool {
    let base = segment.split('.').next().unwrap_or(segment);
    let upper = base.trim_end_matches([' ', '.']).to_ascii_uppercase();
    RESERVED_DEVICE_NAMES.iter().any(|n| *n == upper)
}

/// 경로 한 칸(구역명·파일명)으로 안전하게 쓸 수 있는가?
/// 빈 칸, `.`/`..`, 구분자·드라이브 문자·NUL, 앞의 `.`/`_`, 끝의 점·공백,
/// Windows 예약 장치 이름을 모두 거부한다.
pub fn is_safe_path_segment(segment: &str) -> bool {
    if segment.is_empty() || segment == "." || segment == ".." {
        return false;
    }
    if segment.starts_with('.') || segment.starts_with('_') {
        return false;
    }
    if segment.contains(['/', '\\', ':', '\0']) {
        return false;
    }
    if segment.ends_with('.') || segment.ends_with(' ') {
        return false;
    }
    if segment.chars().any(|c| c.is_control()) {
        return false;
    }
    !is_reserved_windows_name(segment)
}

/// Windows 금지 문자와 제어 문자를 제거하고 공백을 정리한다.
pub fn clean_segment(raw: &str, replace_hyphen: bool, space_to_underscore: bool) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_sep = true;
    for ch in raw.chars() {
        if ch.is_control() || FORBIDDEN.contains(&ch) || ch == '\u{FEFF}' {
            if !prev_sep {
                out.push(if space_to_underscore { '_' } else { ' ' });
                prev_sep = true;
            }
            continue;
        }
        if replace_hyphen && ch == '-' {
            if !prev_sep {
                out.push('_');
                prev_sep = true;
            }
            continue;
        }
        if ch.is_whitespace() || (space_to_underscore && ch == '_') {
            if !prev_sep {
                out.push(if space_to_underscore { '_' } else { ' ' });
                prev_sep = true;
            }
            continue;
        }
        out.push(ch);
        prev_sep = false;
    }
    out.trim_matches([' ', '_', '.', '-']).to_string()
}

/// 문자 수 기준으로 안전하게 자른다(UTF-8 경계 보존, 끝 공백·점 제거).
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    let truncated: String = s.chars().take(max_chars).collect();
    truncated.trim_end_matches([' ', '_', '.', '-']).to_string()
}

/// 핀터레스트·X 의 의미 없는 접근성 alt 상투어를 걸러낸다.
fn is_boilerplate_title(s: &str) -> bool {
    let t = s.trim().trim_end_matches([':', '·', '.', ' ']);
    if t.is_empty() {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    matches!(
        t,
        "포함된 이미지"
            | "이 이미지에 포함될 수 있는 내용"
            | "이미지"
            | "사진"
            | "동영상"
            | "영상"
            | "내 프로필"
            | "프로필"
            | "프로필 사진"
    ) || t.starts_with("포함된 이미지:")
        || t.starts_with("이 이미지에 포함될 수 있는 내용:")
        || lower == "image"
        || lower == "photo"
        || lower == "video"
        || lower == "profile"
        || lower == "my profile"
        || lower.starts_with("may be an image of")
        || lower.starts_with("image may contain")
}

/// 텍스트에서 한글(또는 대표 제목) 조각이 있으면 뽑는다.
fn extract_korean_hint(text: &str) -> Option<String> {
    if is_boilerplate_title(text) {
        return None;
    }
    // URL 제거
    let cleaned: String = text
        .split_whitespace()
        .filter(|w| !w.starts_with("http://") && !w.starts_with("https://") && !w.starts_with('#'))
        .collect::<Vec<_>>()
        .join(" ");
    if is_boilerplate_title(&cleaned) {
        return None;
    }
    let has_hangul = cleaned
        .chars()
        .any(|c| ('\u{AC00}'..='\u{D7A3}').contains(&c));
    if !has_hangul {
        return None;
    }
    let seg = clean_segment(&cleaned, true, true);
    let trimmed = truncate_chars(&seg, 28);
    if trimmed.is_empty() || is_boilerplate_title(&trimmed.replace('_', " ")) {
        None
    } else {
        Some(trimmed)
    }
}

/// 텍스트에서 영어/ASCII 요약 조각을 뽑는다.
fn extract_ascii_hint(text: &str) -> String {
    let filtered: String = text
        .split_whitespace()
        .filter(|w| !w.starts_with("http://") && !w.starts_with("https://"))
        .collect::<Vec<_>>()
        .join(" ");
    let ascii_only: String = filtered
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_') {
                c
            } else {
                ' '
            }
        })
        .collect();
    let seg = clean_segment(&ascii_only, false, false);
    truncate_chars(&seg, 56)
}

/// `refgallery` 가 `split_name` 으로 예쁘게 쪼갤 수 있는 `(ko, en)` 쌍을 만든다.
/// - `ko` 에는 `-` 가 절대 들어가지 않으며 `_` 는 모아보기 화면에서 공백으로 보인다.
/// - `en` 에는 플랫폼·ID·영어 요약이 들어간다.
pub fn build_ko_en(
    platform: &str,
    source_id: &str,
    author: &str,
    title: &str,
    date_ymd: &str,
    ko_override: Option<&str>,
    en_override: Option<&str>,
) -> (String, String) {
    let ko = ko_override
        .map(|s| truncate_chars(&clean_segment(s, true, true), 44))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if let Some(kh) = extract_korean_hint(title) {
                match platform {
                    "pinterest" => format!("핀터_{kh}"),
                    _ => format!("X_{kh}"),
                }
            } else {
                match platform {
                    "pinterest" => {
                        let tail = source_id
                            .chars()
                            .rev()
                            .take(6)
                            .collect::<String>()
                            .chars()
                            .rev()
                            .collect::<String>();
                        if tail.is_empty() {
                            format!("핀터_{date_ymd}")
                        } else {
                            format!("핀터_{date_ymd}_{tail}")
                        }
                    }
                    _ => {
                        let clean_author = truncate_chars(&clean_segment(author, true, true), 20);
                        if clean_author.is_empty() {
                            format!("X_{date_ymd}")
                        } else {
                            format!("X_{clean_author}_{date_ymd}")
                        }
                    }
                }
            }
        });

    let en = en_override
        .map(|s| truncate_chars(&clean_segment(s, false, false), 72))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let hint = extract_ascii_hint(title);
            let clean_author = truncate_chars(&clean_segment(author, false, false), 24);
            let raw_en = match platform {
                "pinterest" => {
                    if hint.is_empty() {
                        format!("pinterest {source_id}")
                    } else {
                        format!("pinterest {source_id} {hint}")
                    }
                }
                _ => {
                    let mut parts = vec!["x".to_string()];
                    if !clean_author.is_empty() {
                        parts.push(clean_author);
                    }
                    if !source_id.is_empty() {
                        parts.push(source_id.to_string());
                    }
                    if !hint.is_empty() {
                        parts.push(hint);
                    }
                    parts.join(" ")
                }
            };
            truncate_chars(&clean_segment(&raw_en, false, false), 72)
        });

    let safe_ko = if ko.is_empty() {
        format!("래퍼런스_{date_ymd}")
    } else {
        ko
    };
    let safe_en = if en.is_empty() {
        format!("{platform} {source_id}")
    } else {
        en
    };
    (safe_ko, safe_en)
}

/// 대상 디렉터리 경로 길이를 고려하여 Windows 260자 한계 이하의 안전한 stem 을 만든다.
pub fn fit_stem_for_dir(dest_dir: &Path, ko: &str, en: &str, suffix: &str, ext: &str) -> String {
    let dir_chars = dest_dir.to_string_lossy().chars().count() + 1; // + '\'
    let overhead = suffix.chars().count() + 1 + ext.chars().count() + 1; // + '.' + '-'
    let budget = MAX_FULL_PATH_CHARS.saturating_sub(dir_chars + overhead);
    let ko_budget = budget.clamp(8, 48);
    let ko_fit = truncate_chars(ko, ko_budget);
    let en_budget = budget.saturating_sub(ko_fit.chars().count()).max(8);
    let en_fit = truncate_chars(en, en_budget);
    format!("{ko_fit}-{en_fit}{suffix}")
}

/// 대상 폴더에 충돌이 없는 최종 stem 을 찾는다(같은 이름 있으면 `_2`, `_3`…).
///
/// 100개 후보가 모두 충돌하면 덮어쓰지 않고 [`StemExhausted`] 오류를 돌려준다.
/// (호출측은 이 오류를 그대로 사용자 오류로 노출해야 한다.)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StemExhausted {
    pub candidate: String,
}

impl std::fmt::Display for StemExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "같은 이름의 파일이 너무 많아 안전한 새 이름을 만들지 못했습니다: {}",
            self.candidate
        )
    }
}

impl std::error::Error for StemExhausted {}

pub fn choose_unique_stem(
    dest_dir: &Path,
    ko: &str,
    en: &str,
    index_suffix: &str,
    exts_to_reserve: &[&str],
) -> Result<(String, Vec<PathBuf>), StemExhausted> {
    let max_ext = exts_to_reserve
        .iter()
        .copied()
        .max_by_key(|e| e.len())
        .unwrap_or("mp4");
    let mut last_stem = String::new();
    for rev in 0usize..100 {
        let suffix = if rev == 0 {
            index_suffix.to_string()
        } else {
            format!("{index_suffix}_r{rev}")
        };
        let stem = fit_stem_for_dir(dest_dir, ko, en, &suffix, max_ext);
        last_stem = stem.clone();
        let paths: Vec<PathBuf> = exts_to_reserve
            .iter()
            .map(|e| dest_dir.join(format!("{stem}.{e}")))
            .collect();
        if paths.iter().all(|p| !p.exists()) {
            return Ok((stem, paths));
        }
    }
    Err(StemExhausted {
        candidate: dest_dir.join(last_stem).to_string_lossy().into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ko_never_contains_hyphen_and_matches_refgallery_split() {
        let (ko, en) = build_ko_en(
            "x",
            "2121444034418024496",
            "user-name",
            "SF 함선-UI 디자인 https://t.co/abc",
            "20261129",
            None,
            None,
        );
        assert!(!ko.contains('-'), "ko must not have hyphen: {ko}");
        assert!(ko.starts_with("X_SF_함선_UI"));
        assert!(en.contains("2121444034418024496"));
    }

    #[test]
    fn pinterest_default_matches_existing_section_convention() {
        let (ko, en) = build_ko_en(
            "pinterest",
            "517562182171820862",
            "studio",
            "Blue Spaceship Blueprint: Concept!",
            "20261129",
            None,
            None,
        );
        assert!(!ko.contains('-'));
        assert!(en.starts_with("pinterest 517562182171820862 Blue Spaceship Blueprint"));
    }

    #[test]
    fn boilerplate_alt_text_falls_back_to_clean_dated_pin_name() {
        let (ko, en) = build_ko_en(
            "pinterest",
            "440508407324108729",
            "NicoTarps",
            "포함된 이미지:",
            "20261129",
            None,
            None,
        );
        assert_eq!(ko, "핀터_20261129_108729");
        assert_eq!(en, "pinterest 440508407324108729");

        let (ko2, _) = build_ko_en(
            "pinterest",
            "462604192996650997",
            "",
            "내 프로필",
            "20261129",
            None,
            None,
        );
        assert_eq!(ko2, "핀터_20261129_650997");
    }

    #[test]
    fn rejects_reserved_device_names_and_bad_segments() {
        for s in [
            "CON", "con", "CON.txt", "PRN", "AUX", "NUL", "COM1", "com9.log", "LPT1", "LPT9.tar",
        ] {
            assert!(is_reserved_windows_name(s), "{s}");
            assert!(!is_safe_path_segment(s), "{s}");
        }
        for s in [
            "..", ".", "", "_hidden", ".hidden", "a/b", "a\\b", "C:", "a\0b", "a.", "a ",
        ] {
            assert!(!is_safe_path_segment(s), "{s:?}");
        }
        for s in ["22_X(미분류)", "04_X_글_대표이미지", "가-A.jpg", "a b"] {
            assert!(is_safe_path_segment(s), "{s}");
        }
    }

    #[test]
    fn choose_unique_stem_errors_when_all_candidates_collide() {
        let dir =
            std::env::temp_dir().join(format!("refclip_naming_exhaust_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (stem, paths) = choose_unique_stem(&dir, "가", "A", "", &["jpg"]).unwrap();
        assert_eq!(paths.len(), 1);
        std::fs::write(&paths[0], b"x").unwrap();
        // 첫 후보는 충돌하지만 `_r1` 후보가 남아 있다.
        let (stem2, _) = choose_unique_stem(&dir, "가", "A", "", &["jpg"]).unwrap();
        assert_ne!(stem, stem2);

        // 후보 100개를 모두 점유하면 오류(덮어쓰기 금지).
        let stem0 = fit_stem_for_dir(&dir, "나", "B", "", "jpg");
        std::fs::write(dir.join(format!("{stem0}.jpg")), b"x").unwrap();
        for rev in 1usize..100 {
            let stem = fit_stem_for_dir(&dir, "나", "B", &format!("_r{rev}"), "jpg");
            std::fs::write(dir.join(format!("{stem}.jpg")), b"x").unwrap();
        }
        let err = choose_unique_stem(&dir, "나", "B", "", &["jpg"]).expect_err("고갈 오류");
        assert!(err.to_string().contains("새 이름"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_length_capped_below_windows_limit() {
        let long_dir = PathBuf::from(r"D:\래퍼런스 모음\04_X_글_대표이미지");
        let ko = "아주긴한글이름".repeat(20);
        let en = "very long english title ".repeat(20);
        let stem = fit_stem_for_dir(&long_dir, &ko, &en, "_01", "mp4");
        let full = long_dir.join(format!("{stem}.mp4"));
        assert!(full.to_string_lossy().chars().count() <= MAX_FULL_PATH_CHARS);
    }
}
