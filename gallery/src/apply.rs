//! 판정 결과(`판정_*.tsv`)를 읽어 고른 파일만 `한글-영어원문` 이름으로 옮긴다.
//!
//! 판단(줄 읽기·이름 다듬기·겹침 피하기)은 순수 함수이고, 파일 복사는 바깥에서 한다.

use std::collections::BTreeMap;
use std::fmt;

/// 판정 한 줄.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub key: String,
    pub korean: String,
    pub english: String,
    pub reason: String,
}

/// 원본 한 건.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub key: String,
    pub path: String,
    pub subdir: String,
}

/// 옮길 일 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    pub from: String,
    /// 대상 뿌리 기준 상대 경로.
    pub to_rel: String,
}

/// 적용하다 생긴 오류.
#[derive(Debug, PartialEq, Eq)]
pub enum ApplyError {
    /// 칸 수가 모자란 줄.
    BadLine { file: String, line: usize },
    /// 판정에 있는데 원본 목록에 없는 키.
    UnknownKey(String),
    /// 대상 하위 폴더가 안전하지 않다(절대경로·`..`·예약 이름 등).
    UnsafeSubdir(String),
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApplyError::BadLine { file, line } => {
                write!(f, "{file} {line}번째 줄이 칸이 모자랍니다")
            }
            ApplyError::UnknownKey(k) => write!(f, "원본 목록에 없는 키입니다: {k}"),
            ApplyError::UnsafeSubdir(s) => {
                write!(f, "안전하지 않은 대상 하위 폴더입니다: {s}")
            }
        }
    }
}

/// 윈도에서 못 쓰는 장치 이름(확장자 유무와 상관없이 예약).
const RESERVED_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

fn is_reserved_segment(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg);
    RESERVED_NAMES.iter().any(|r| stem.eq_ignore_ascii_case(r))
}

/// 대상 뿌리 기준 상대 폴더(`05_아카이브/비행기`)가 안전한지 검사한다.
///
/// `..`·드라이브 문자·앞/뒤 구분자·NUL·제어문자·윈도 예약 이름·끝 점/공백을 모두
/// 거부한다. 빈 문자열(대상 뿌리 바로 아래)은 허용한다.
pub fn validate_subdir(subdir: &str) -> Result<(), ApplyError> {
    // 원문 그대로 검사한다(공백만 있는 값·앞/뒤 공백·끝 점 모두 거부; 빈 문자열만 뿌리 허용).
    let raw = subdir;
    if raw.is_empty() {
        return Ok(());
    }
    if raw.contains('\0') || raw.chars().any(|c| (c as u32) < 0x20) {
        return Err(ApplyError::UnsafeSubdir(subdir.to_string()));
    }
    if raw.starts_with(['/', '\\']) || raw.ends_with(['/', '\\']) {
        return Err(ApplyError::UnsafeSubdir(subdir.to_string()));
    }
    if raw.contains([':', '\\']) {
        return Err(ApplyError::UnsafeSubdir(subdir.to_string()));
    }
    for seg in raw.split('/') {
        if seg.trim().is_empty() || seg == "." || seg == ".." {
            return Err(ApplyError::UnsafeSubdir(subdir.to_string()));
        }
        if seg.starts_with(' ') || seg.ends_with('.') || seg.ends_with(' ') {
            return Err(ApplyError::UnsafeSubdir(subdir.to_string()));
        }
        if is_reserved_segment(seg) {
            return Err(ApplyError::UnsafeSubdir(subdir.to_string()));
        }
    }
    Ok(())
}

impl std::error::Error for ApplyError {}

/// 윈도 파일 이름에 못 쓰는 글자를 바꾸고 길이를 자른다.
///
/// 끝의 점·공백도 떼어 낸다(윈도가 싫어한다). 빈 문자열이 되면 `무제`를 쓴다.
pub fn sanitize(part: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(part.len());
    for c in part.chars() {
        match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => out.push('_'),
            c if (c as u32) < 0x20 => out.push('_'),
            c => out.push(c),
        }
    }
    let trimmed: String = out.chars().take(max_chars).collect();
    let trimmed = trimmed.trim().trim_end_matches('.').trim().to_string();
    if trimmed.is_empty() {
        "무제".to_string()
    } else {
        trimmed
    }
}

/// 경로에서 확장자를 뽑는다(점 포함, 소문자). 없으면 `.jpg`.
pub fn extension_of(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => name[i..].to_ascii_lowercase(),
        _ => ".jpg".to_string(),
    }
}

/// `한글-영어원문.확장자` 이름을 만든다.
pub fn target_name(korean: &str, english: &str, ext: &str) -> String {
    let ko = sanitize(korean, 40);
    let en = sanitize(english, 70);
    if en.is_empty() || en == "무제" {
        format!("{ko}{ext}")
    } else {
        format!("{ko}-{en}{ext}")
    }
}

/// 같은 이름이 이미 쓰였으면 `_2`, `_3`을 붙인다.
pub fn dedupe(used: &mut BTreeMap<String, usize>, name: &str) -> String {
    let lower = name.to_lowercase();
    let n = used.entry(lower.clone()).or_insert(0);
    *n += 1;
    if *n == 1 {
        name.to_string()
    } else {
        match name.rfind('.') {
            Some(i) if i > 0 => format!("{}_{}{}", &name[..i], n, &name[i..]),
            _ => format!("{name}_{n}"),
        }
    }
}

/// 판정 파일 한 장의 본문을 읽는다. `#`으로 시작하거나 빈 줄, 머리글은 건너뛴다.
pub fn parse_verdicts(file: &str, text: &str) -> Result<Vec<Verdict>, ApplyError> {
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols[0].trim() == "키" {
            continue;
        }
        if cols.len() < 3 {
            return Err(ApplyError::BadLine {
                file: file.to_string(),
                line: i + 1,
            });
        }
        out.push(Verdict {
            key: cols[0].trim().to_string(),
            korean: cols[1].trim().to_string(),
            english: cols[2].trim().to_string(),
            reason: cols
                .get(3)
                .map(|s| s.trim().to_string())
                .unwrap_or_default(),
        });
    }
    Ok(out)
}

/// 원본 목록을 읽는다. 칸: `키 <탭> 원본경로 <탭> 대상하위폴더`.
pub fn parse_sources(file: &str, text: &str) -> Result<Vec<Source>, ApplyError> {
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 3 {
            return Err(ApplyError::BadLine {
                file: file.to_string(),
                line: i + 1,
            });
        }
        let subdir = cols[2].to_string();
        validate_subdir(&subdir)?;
        out.push(Source {
            key: cols[0].trim().to_string(),
            path: cols[1].trim().to_string(),
            subdir,
        });
    }
    Ok(out)
}

/// 판정과 원본을 맞춰 옮길 일 목록을 만든다.
///
/// 원본 목록에 없는 키는 [`ApplyError::UnknownKey`]로 돌려주지 않고 `missing`에 모아 준다.
/// 한 키가 판정에 두 번 나오면 처음 것만 쓴다.
pub fn plan(verdicts: &[Verdict], sources: &[Source]) -> (Vec<Move>, Vec<String>) {
    // 안전하지 않은 하위 폴더는 옮길 일에서 뺀다(경로 탈출 방지). 조용히 버리지 않도록
    // 진짜 실행기(`refapply`)는 [`plan_validated`]로 먼저 오류를 낸다.
    plan_validated(verdicts, sources).unwrap_or_default()
}

/// [`plan`]과 같지만 안전하지 않은 `subdir`가 있으면 오류로 멈춘다.
pub fn plan_validated(
    verdicts: &[Verdict],
    sources: &[Source],
) -> Result<(Vec<Move>, Vec<String>), ApplyError> {
    let by_key: BTreeMap<&str, &Source> = sources.iter().map(|s| (s.key.as_str(), s)).collect();
    let mut used: BTreeMap<String, usize> = BTreeMap::new();
    let mut seen: BTreeMap<&str, ()> = BTreeMap::new();
    let mut moves = Vec::new();
    let mut missing = Vec::new();
    for v in verdicts {
        if seen.insert(v.key.as_str(), ()).is_some() {
            continue;
        }
        let Some(src) = by_key.get(v.key.as_str()) else {
            missing.push(v.key.clone());
            continue;
        };
        validate_subdir(&src.subdir)?;
        let name = target_name(&v.korean, &v.english, &extension_of(&src.path));
        let name = dedupe(&mut used, &name);
        let to_rel = if src.subdir.is_empty() {
            name
        } else {
            format!("{}/{}", src.subdir.trim_matches('/'), name)
        };
        moves.push(Move {
            from: src.path.clone(),
            to_rel,
        });
    }
    Ok((moves, missing))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 금지_글자를_밑줄로_바꾼다() {
        assert_eq!(sanitize("가/나:다?", 40), "가_나_다_");
        assert_eq!(sanitize("  ", 40), "무제");
        assert_eq!(sanitize("끝에점...", 40), "끝에점");
    }

    #[test]
    fn 긴_이름은_자른다() {
        let long = "가".repeat(60);
        assert_eq!(sanitize(&long, 40).chars().count(), 40);
    }

    #[test]
    fn 확장자를_뽑는다() {
        assert_eq!(extension_of("C:/a/b.JPG"), ".jpg");
        assert_eq!(extension_of("C:/a/b.webp"), ".webp");
        assert_eq!(extension_of("C:/a/noext"), ".jpg");
        assert_eq!(extension_of("C:/a/.hidden"), ".jpg");
    }

    #[test]
    fn 이름은_한글_하이픈_영어_꼴이다() {
        assert_eq!(
            target_name("보잉_은빛비행기_1945", "Boeing 1945", ".jpg"),
            "보잉_은빛비행기_1945-Boeing 1945.jpg"
        );
    }

    #[test]
    fn 영어쪽이_비면_한글만_쓴다() {
        assert_eq!(target_name("가나", "", ".png"), "가나.png");
    }

    #[test]
    fn 겹치는_이름에_번호를_붙인다() {
        let mut used = BTreeMap::new();
        assert_eq!(dedupe(&mut used, "가-A.jpg"), "가-A.jpg");
        assert_eq!(dedupe(&mut used, "가-A.jpg"), "가-A_2.jpg");
        assert_eq!(dedupe(&mut used, "가-A.JPG"), "가-A_3.JPG");
    }

    #[test]
    fn 판정_줄을_읽는다() {
        let t = "키\t한글이름\t영어원문\t한줄이유\nk1\t가_나\tA B\t좋음\n# 처리: x, 입력 2줄, 유지 1줄\n";
        let v = parse_verdicts("f", t).expect("읽혀야 한다");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].key, "k1");
        assert_eq!(v[0].korean, "가_나");
        assert_eq!(v[0].reason, "좋음");
    }

    #[test]
    fn 이유칸이_없어도_읽는다() {
        let v = parse_verdicts("f", "k1\t가\tA\n").expect("읽혀야 한다");
        assert_eq!(v[0].reason, "");
    }

    #[test]
    fn 칸이_모자라면_오류다() {
        let err = parse_verdicts("f", "k1\t가\n").expect_err("실패해야 한다");
        assert_eq!(
            err,
            ApplyError::BadLine {
                file: "f".into(),
                line: 1
            }
        );
    }

    #[test]
    fn 원본에_없는_키는_빠지고_보고된다() {
        let v = vec![
            Verdict {
                key: "a".into(),
                korean: "가".into(),
                english: "A".into(),
                reason: String::new(),
            },
            Verdict {
                key: "없음".into(),
                korean: "나".into(),
                english: "B".into(),
                reason: String::new(),
            },
        ];
        let s = vec![Source {
            key: "a".into(),
            path: "C:/x/a.jpg".into(),
            subdir: "05_아카이브".into(),
        }];
        let (moves, missing) = plan(&v, &s);
        assert_eq!(moves.len(), 1);
        assert_eq!(moves[0].to_rel, "05_아카이브/가-A.jpg");
        assert_eq!(missing, vec!["없음".to_string()]);
    }

    #[test]
    fn 같은_키가_두번_나오면_처음것만_쓴다() {
        let v = vec![
            Verdict {
                key: "a".into(),
                korean: "첫".into(),
                english: "A".into(),
                reason: String::new(),
            },
            Verdict {
                key: "a".into(),
                korean: "둘".into(),
                english: "A".into(),
                reason: String::new(),
            },
        ];
        let s = vec![Source {
            key: "a".into(),
            path: "C:/x/a.jpg".into(),
            subdir: String::new(),
        }];
        let (moves, _) = plan(&v, &s);
        assert_eq!(moves.len(), 1);
        assert_eq!(moves[0].to_rel, "첫-A.jpg");
    }

    #[test]
    fn 원본목록_칸이_모자라면_오류다() {
        assert!(parse_sources("s", "a\tC:/x.jpg\n").is_err());
    }

    #[test]
    fn 안전한_하위폴더만_받는다() {
        for ok in ["", "05_아카이브", "05_아카이브/비행기", "a-b_c 1"] {
            assert!(validate_subdir(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn 위험한_하위폴더는_거부한다() {
        for bad in [
            "..",
            "../x",
            "a/../../b",
            "a/./b",
            "/abs",
            "\\abs",
            "a\\b",
            "C:/x",
            "c:",
            "a\0b",
            "a.",
            "a ",
            "con",
            "NUL.txt",
            "aux/data",
            "COM1",
            "a//b",
            "a/",
        ] {
            assert_eq!(
                validate_subdir(bad),
                Err(ApplyError::UnsafeSubdir(bad.to_string())),
                "{bad}"
            );
        }
    }

    #[test]
    fn 원본목록_읽을_때_위험한_폴더는_오류다() {
        assert!(parse_sources("s", "a\tC:/x.jpg\t../밖\n").is_err());
        assert!(parse_sources("s", "a\tC:/x.jpg\t05_아카이브\n").is_ok());
    }

    #[test]
    fn plan_validated는_위험한_폴더에서_멈춘다() {
        let v = vec![Verdict {
            key: "a".into(),
            korean: "가".into(),
            english: "A".into(),
            reason: String::new(),
        }];
        let s = vec![Source {
            key: "a".into(),
            path: "C:/x/a.jpg".into(),
            subdir: "../../밖".into(),
        }];
        assert_eq!(
            plan_validated(&v, &s),
            Err(ApplyError::UnsafeSubdir("../../밖".into()))
        );
    }
}
