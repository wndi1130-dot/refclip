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
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApplyError::BadLine { file, line } => {
                write!(f, "{file} {line}번째 줄이 칸이 모자랍니다")
            }
            ApplyError::UnknownKey(k) => write!(f, "원본 목록에 없는 키입니다: {k}"),
        }
    }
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
        out.push(Source {
            key: cols[0].trim().to_string(),
            path: cols[1].trim().to_string(),
            subdir: cols[2].trim().to_string(),
        });
    }
    Ok(out)
}

/// 판정과 원본을 맞춰 옮길 일 목록을 만든다.
///
/// 원본 목록에 없는 키는 [`ApplyError::UnknownKey`]로 돌려주지 않고 `missing`에 모아 준다.
/// 한 키가 판정에 두 번 나오면 처음 것만 쓴다.
pub fn plan(verdicts: &[Verdict], sources: &[Source]) -> (Vec<Move>, Vec<String>) {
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
    (moves, missing)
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
}
