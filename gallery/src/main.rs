//! `refgallery` — 레퍼런스 모음 폴더를 훑어 4x4 모아보기 HTML 한 장을 만든다.
//!
//! 쓰는 법:
//!   refgallery --root "<폴더>" [--out <파일이름>] [--title <제목>]
//!
//! `--root` 바로 아래 폴더를 구역으로 본다. 이미지가 없고 하위 폴더에만
//! 이미지가 있으면 하위 폴더마다 구역을 만든다.
//! 구역 설명은 `--root`의 `_모아보기_메모.tsv`(상대경로<TAB>설명)에서 읽는다.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use refgallery::{build_html_with_root, collect, is_media, FileSource, GalleryError, SectionSpec};

/// 진짜 파일 시스템에서 읽는 통로.
struct RealFs {
    root: PathBuf,
}

impl FileSource for RealFs {
    fn list_media(&self, rel: &str) -> Result<Vec<String>, GalleryError> {
        let dir = self
            .root
            .join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                return Err(GalleryError::Read {
                    path: dir.display().to_string(),
                    reason: e.to_string(),
                })
            }
        };
        let mut out = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(v) => v,
                Err(e) => {
                    return Err(GalleryError::Read {
                        path: dir.display().to_string(),
                        reason: e.to_string(),
                    })
                }
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if !is_media(&name) {
                continue;
            }
            match entry.file_type() {
                Ok(t) if t.is_file() => out.push(name),
                Ok(_) => {}
                Err(e) => {
                    return Err(GalleryError::Read {
                        path: entry.path().display().to_string(),
                        reason: e.to_string(),
                    })
                }
            }
        }
        Ok(out)
    }
}

/// 폴더 바로 아래의 하위 폴더 이름을 이름순으로.
fn subdirs(dir: &Path) -> Result<Vec<String>, GalleryError> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(GalleryError::Read {
                path: dir.display().to_string(),
                reason: e.to_string(),
            })
        }
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(v) => v,
            Err(e) => {
                return Err(GalleryError::Read {
                    path: dir.display().to_string(),
                    reason: e.to_string(),
                })
            }
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('_') || name.starts_with('.') {
            continue;
        }
        if matches!(entry.file_type(), Ok(t) if t.is_dir()) {
            out.push(name);
        }
    }
    out.sort();
    Ok(out)
}

/// 폴더에 이미지·영상이 하나라도 있는지.
fn has_media(fs_src: &RealFs, rel: &str) -> Result<bool, GalleryError> {
    Ok(!fs_src.list_media(rel)?.is_empty())
}

/// 제목으로 쓸 꼴 (앞 번호와 밑줄을 보기 좋게).
fn pretty(name: &str) -> String {
    name.replace('_', " ").trim().to_string()
}

/// `--root` 아래를 훑어 구역 목록을 만든다.
fn discover(
    fs_src: &RealFs,
    notes: &BTreeMap<String, String>,
) -> Result<Vec<SectionSpec>, GalleryError> {
    let mut specs = Vec::new();
    if has_media(fs_src, "")? {
        specs.push(SectionSpec {
            title: "뿌리".to_string(),
            dir: String::new(),
            note: notes.get("").cloned().unwrap_or_default(),
        });
    }
    for top in subdirs(&fs_src.root)? {
        if has_media(fs_src, &top)? {
            specs.push(SectionSpec {
                title: pretty(&top),
                dir: top.clone(),
                note: notes.get(&top).cloned().unwrap_or_default(),
            });
            continue;
        }
        for sub in subdirs(&fs_src.root.join(&top))? {
            let rel = format!("{top}/{sub}");
            if has_media(fs_src, &rel)? {
                specs.push(SectionSpec {
                    title: format!("{} / {}", pretty(&top), pretty(&sub)),
                    dir: rel.clone(),
                    note: notes.get(&rel).cloned().unwrap_or_default(),
                });
            }
        }
    }
    Ok(specs)
}

/// 설명 파일을 읽는다. 없으면 빈 표.
fn read_notes(root: &Path) -> BTreeMap<String, String> {
    let path = root.join("_모아보기_메모.tsv");
    let mut map = BTreeMap::new();
    if let Ok(text) = fs::read_to_string(&path) {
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

/// `--root`를 모델 대화창에 그대로 붙여 넣을 수 있는 디스크 절대 경로 글자로 만든다.
///
/// `canonicalize`는 Windows에서 `\\?\D:\…` 꼴을 돌려줘서 쓰지 않는다.
/// 절대 경로를 못 만들면 오류로 멈춘다 — 상대 경로를 복사해 주면 다른 모델이 파일을 못 찾는다.
fn disk_root(root: &Path) -> Result<String, String> {
    let abs = std::path::absolute(root)
        .map_err(|e| format!("절대 경로를 만들지 못했습니다: {} ({e})", root.display()))?;
    Ok(tidy_root(&abs.to_string_lossy(), std::path::MAIN_SEPARATOR))
}

/// 구분자를 `sep` 하나로 맞추고 끝 구분자를 뗀다.
/// 드라이브 뿌리(`D:\`)와 파일 체계 뿌리(`/`)는 끝 구분자를 남긴다.
fn tidy_root(raw: &str, sep: char) -> String {
    let unified: String = raw
        .chars()
        .map(|c| if c == '/' || c == '\\' { sep } else { c })
        .collect();
    let trimmed = unified.trim_end_matches(sep);
    if trimmed.is_empty() {
        return if unified.is_empty() {
            String::new()
        } else {
            sep.to_string()
        };
    }
    if trimmed.ends_with(':') {
        return format!("{trimmed}{sep}");
    }
    trimmed.to_string()
}

/// 오늘 날짜를 `YYYY-MM-DD`로. 시계를 못 읽으면 빈 문자열.
fn today() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(_) => return String::new(),
    };
    let days = secs / 86_400;
    // 1970-01-01부터의 날수를 그레고리력으로 되돌린다.
    let mut y = 1970i64;
    let mut d = days;
    loop {
        let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
        let len = if leap { 366 } else { 365 };
        if d < len {
            break;
        }
        d -= len;
        y += 1;
    }
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let lens = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let mut m = 0usize;
    while m < 12 && d >= lens[m] {
        d -= lens[m];
        m += 1;
    }
    format!("{y:04}-{:02}-{:02}", m + 1, d + 1)
}

struct Args {
    root: PathBuf,
    out: String,
    title: String,
}

fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut root: Option<PathBuf> = None;
    let mut out = "00_모아보기.html".to_string();
    let mut title = "래퍼런스 모아보기".to_string();
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--root" => {
                i += 1;
                root = Some(PathBuf::from(
                    argv.get(i).ok_or("--root 뒤에 폴더가 없습니다")?,
                ));
            }
            "--out" => {
                i += 1;
                out = argv
                    .get(i)
                    .ok_or("--out 뒤에 파일 이름이 없습니다")?
                    .clone();
            }
            "--title" => {
                i += 1;
                title = argv.get(i).ok_or("--title 뒤에 제목이 없습니다")?.clone();
            }
            "-h" | "--help" => return Err("도움말".to_string()),
            other => return Err(format!("모르는 인자입니다: {other}")),
        }
        i += 1;
    }
    let root = root.ok_or("--root 가 필요합니다")?;
    Ok(Args { root, out, title })
}

const HELP: &str = "쓰는 법: refgallery --root <폴더> [--out 00_모아보기.html] [--title <제목>]";

fn run(argv: &[String]) -> Result<String, String> {
    let args = match parse_args(argv) {
        Ok(a) => a,
        Err(e) if e == "도움말" => return Ok(HELP.to_string()),
        Err(e) => return Err(format!("{e}\n{HELP}")),
    };
    if !args.root.is_dir() {
        return Err(format!("폴더가 아닙니다: {}", args.root.display()));
    }
    let fs_src = RealFs {
        root: args.root.clone(),
    };
    let notes = read_notes(&args.root);
    let specs = discover(&fs_src, &notes).map_err(|e| e.to_string())?;
    if specs.is_empty() {
        return Err(format!(
            "이미지가 있는 폴더를 찾지 못했습니다: {}",
            args.root.display()
        ));
    }
    let gallery = collect(&fs_src, &specs).map_err(|e| e.to_string())?;
    let root_text = disk_root(&args.root)?;
    let html = build_html_with_root(&gallery, &args.title, &today(), &root_text);

    let final_path = args.root.join(&args.out);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = args
        .root
        .join(format!("{}.{}.{}.tmp", args.out, std::process::id(), nanos));
    {
        let mut f = fs::File::create(&tmp_path)
            .map_err(|e| format!("임시 파일을 만들지 못했습니다: {e}"))?;
        f.write_all(html.as_bytes())
            .map_err(|e| format!("쓰지 못했습니다: {e}"))?;
        f.sync_all()
            .map_err(|e| format!("저장하지 못했습니다: {e}"))?;
    }
    let mut rename_err = None;
    for attempt in 0..10 {
        match fs::rename(&tmp_path, &final_path) {
            Ok(()) => {
                rename_err = None;
                break;
            }
            Err(e) => {
                let retryable = matches!(
                    e.kind(),
                    std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock
                ) || matches!(e.raw_os_error(), Some(5 | 32 | 33));
                rename_err = Some(e);
                if !retryable || attempt == 9 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
        }
    }
    if let Some(e) = rename_err {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("이름을 바꾸지 못했습니다: {e}"));
    }

    let mut lines = vec![format!(
        "만들었습니다: {}  (구역 {}개, 모두 {}장, 영상 {}개)",
        final_path.display(),
        gallery.sections.len(),
        gallery.total(),
        gallery.video_count()
    )];
    for s in &gallery.sections {
        let videos = match s.video_count() {
            0 => String::new(),
            v => format!(" · 영상 {v}"),
        };
        lines.push(format!("  {:>5}장{}  {}", s.items.len(), videos, s.title));
    }
    Ok(lines.join("\n"))
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match run(&argv) {
        Ok(msg) => {
            println!("{msg}");
            ExitCode::SUCCESS
        }
        Err(msg) => {
            eprintln!("{msg}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 밑줄은_공백으로_바뀐다() {
        assert_eq!(pretty("04_X_글_대표이미지"), "04 X 글 대표이미지");
    }

    #[test]
    fn 인자를_읽는다() {
        let a = parse_args(&[
            "--root".into(),
            "C:/가 나".into(),
            "--title".into(),
            "제목".into(),
        ])
        .expect("읽혀야 한다");
        assert_eq!(a.root, PathBuf::from("C:/가 나"));
        assert_eq!(a.title, "제목");
        assert_eq!(a.out, "00_모아보기.html");
    }

    #[test]
    fn 뿌리가_없으면_오류다() {
        assert!(parse_args(&["--title".into(), "t".into()]).is_err());
    }

    #[test]
    fn 값이_빠지면_오류다() {
        assert!(parse_args(&["--root".into()]).is_err());
    }

    #[test]
    fn 모르는_인자는_오류다() {
        assert!(parse_args(&["--nope".into()]).is_err());
    }

    #[test]
    fn 없는_폴더는_오류로_끝난다() {
        let err =
            run(&["--root".into(), "C:/없는_폴더_1234567890".into()]).expect_err("실패해야 한다");
        assert!(err.contains("폴더가 아닙니다"));
    }

    #[test]
    fn 뿌리_경로는_구분자를_맞추고_끝을_뗀다() {
        assert_eq!(tidy_root("D:/래퍼런스 모음", '\\'), r"D:\래퍼런스 모음");
        assert_eq!(tidy_root(r"D:\래퍼런스 모음\", '\\'), r"D:\래퍼런스 모음");
        assert_eq!(tidy_root("D:/래퍼런스 모음//", '\\'), r"D:\래퍼런스 모음");
        assert_eq!(tidy_root(r"D:\래퍼런스 모음", '\\'), r"D:\래퍼런스 모음");
        assert_eq!(tidy_root(r"C:\a/b\c", '\\'), r"C:\a\b\c");
    }

    #[test]
    fn 뿌리_경로의_드라이브와_체계_뿌리는_끝_구분자를_남긴다() {
        assert_eq!(tidy_root("D:/", '\\'), r"D:\");
        assert_eq!(tidy_root(r"D:\", '\\'), r"D:\");
        assert_eq!(tidy_root("/", '/'), "/");
        assert_eq!(tidy_root("", '\\'), "");
        assert_eq!(tidy_root("/home/a/", '/'), "/home/a");
    }

    #[test]
    fn 디스크_뿌리는_절대_경로다() {
        let r = disk_root(Path::new("상대 폴더")).expect("절대 경로가 나와야 한다");
        assert!(Path::new(&r).is_absolute(), "{r}");
        assert!(r.ends_with("상대 폴더"), "{r}");
        assert!(!r.starts_with(r"\\?\"), "{r}");
    }

    #[test]
    fn 절대_경로를_못_만들면_오류다() {
        // 빈 경로는 std::path::absolute 가 거절한다. 받은 그대로 쓰지 않고 오류로 올라와야 한다.
        let err = disk_root(Path::new("")).expect_err("실패해야 한다");
        assert!(err.contains("절대 경로를 만들지 못했습니다"), "{err}");
    }

    #[test]
    fn 날짜는_열글자다() {
        let d = today();
        assert_eq!(d.len(), 10, "{d}");
        assert_eq!(d.as_bytes()[4], b'-');
    }
}
