//! `refapply` — 판정 결과대로 고른 파일만 `한글-영어원문` 이름으로 대상 폴더에 넣는다.
//!
//! 쓰는 법:
//!   refapply --judge-dir <판정폴더> --source-map <원본목록.tsv> --dest <대상폴더> [--dry-run]
//!
//! 원본은 복사만 하고 지우지 않는다. 버릴 것 처리는 이 도구가 하지 않는다.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use refgallery::apply::{parse_sources, parse_verdicts, plan, Source, Verdict};

struct Args {
    judge_dir: PathBuf,
    source_map: PathBuf,
    dest: PathBuf,
    dry_run: bool,
}

const HELP: &str = "쓰는 법: refapply --judge-dir <판정폴더> --source-map <원본목록.tsv> --dest <대상폴더> [--dry-run]";

fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut judge_dir = None;
    let mut source_map = None;
    let mut dest = None;
    let mut dry_run = false;
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--judge-dir" => {
                i += 1;
                judge_dir = Some(PathBuf::from(
                    argv.get(i).ok_or("--judge-dir 뒤에 폴더가 없습니다")?,
                ));
            }
            "--source-map" => {
                i += 1;
                source_map = Some(PathBuf::from(
                    argv.get(i).ok_or("--source-map 뒤에 파일이 없습니다")?,
                ));
            }
            "--dest" => {
                i += 1;
                dest = Some(PathBuf::from(
                    argv.get(i).ok_or("--dest 뒤에 폴더가 없습니다")?,
                ));
            }
            "--dry-run" => dry_run = true,
            "-h" | "--help" => return Err("도움말".to_string()),
            other => return Err(format!("모르는 인자입니다: {other}")),
        }
        i += 1;
    }
    Ok(Args {
        judge_dir: judge_dir.ok_or("--judge-dir 가 필요합니다")?,
        source_map: source_map.ok_or("--source-map 이 필요합니다")?,
        dest: dest.ok_or("--dest 가 필요합니다")?,
        dry_run,
    })
}

/// 판정 폴더에서 `판정_`으로 시작하는 tsv를 모두 읽는다.
fn read_all_verdicts(dir: &Path) -> Result<(Vec<Verdict>, Vec<String>), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("판정 폴더를 못 읽습니다: {e}"))?;
    let mut files: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("판정 폴더를 못 읽습니다: {e}"))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("판정_") && name.to_ascii_lowercase().ends_with(".tsv") {
            files.push(entry.path());
        }
    }
    files.sort();
    let mut all = Vec::new();
    let mut names = Vec::new();
    for f in &files {
        let text =
            fs::read_to_string(f).map_err(|e| format!("{} 를 못 읽습니다: {e}", f.display()))?;
        let label = f
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let v = parse_verdicts(&label, &text).map_err(|e| e.to_string())?;
        names.push(format!("{label} ({}줄)", v.len()));
        all.extend(v);
    }
    Ok((all, names))
}

fn read_sources(path: &Path) -> Result<Vec<Source>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("원본 목록을 못 읽습니다: {e}"))?;
    let label = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    parse_sources(&label, &text).map_err(|e| e.to_string())
}

fn run(argv: &[String]) -> Result<String, String> {
    let args = match parse_args(argv) {
        Ok(a) => a,
        Err(e) if e == "도움말" => return Ok(HELP.to_string()),
        Err(e) => return Err(format!("{e}\n{HELP}")),
    };
    if !args.judge_dir.is_dir() {
        return Err(format!("폴더가 아닙니다: {}", args.judge_dir.display()));
    }
    let (verdicts, files) = read_all_verdicts(&args.judge_dir)?;
    if verdicts.is_empty() {
        return Err(format!(
            "판정 줄이 하나도 없습니다: {}",
            args.judge_dir.display()
        ));
    }
    let sources = read_sources(&args.source_map)?;
    let (moves, missing) = plan(&verdicts, &sources);

    let mut copied = 0usize;
    let mut skipped_existing = 0usize;
    let mut failed: Vec<String> = Vec::new();
    if !args.dry_run {
        for m in &moves {
            let to = args
                .dest
                .join(m.to_rel.replace('/', std::path::MAIN_SEPARATOR_STR));
            if let Some(parent) = to.parent() {
                if let Err(e) = fs::create_dir_all(parent) {
                    failed.push(format!("{} 폴더를 못 만듭니다: {e}", parent.display()));
                    continue;
                }
            }
            if to.exists() {
                skipped_existing += 1;
                continue;
            }
            match fs::copy(&m.from, &to) {
                Ok(_) => copied += 1,
                Err(e) => failed.push(format!("{} -> {}: {e}", m.from, to.display())),
            }
        }
    }

    let mut out = vec![
        format!("판정 파일: {}", files.join(", ")),
        format!("고른 줄: {}건", verdicts.len()),
        format!("옮길 일: {}건", moves.len()),
    ];
    if args.dry_run {
        out.push("--dry-run 이라 복사하지 않았습니다".to_string());
        for m in moves.iter().take(5) {
            out.push(format!("  보기: {}", m.to_rel));
        }
    } else {
        out.push(format!(
            "복사함: {copied}건, 이미 있어 건너뜀: {skipped_existing}건"
        ));
    }
    if !missing.is_empty() {
        out.push(format!("원본 목록에 없는 키 {}건:", missing.len()));
        for k in missing.iter().take(20) {
            out.push(format!("  {k}"));
        }
        if missing.len() > 20 {
            out.push(format!("  ... 그 밖 {}건", missing.len() - 20));
        }
    }
    if !failed.is_empty() {
        out.push(format!("실패 {}건:", failed.len()));
        for f in failed.iter().take(20) {
            out.push(format!("  {f}"));
        }
        return Err(out.join("\n"));
    }
    Ok(out.join("\n"))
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
    fn 인자를_읽는다() {
        let a = parse_args(&[
            "--judge-dir".into(),
            "C:/가".into(),
            "--source-map".into(),
            "C:/나.tsv".into(),
            "--dest".into(),
            "C:/다 라".into(),
            "--dry-run".into(),
        ])
        .expect("읽혀야 한다");
        assert!(a.dry_run);
        assert_eq!(a.dest, PathBuf::from("C:/다 라"));
    }

    #[test]
    fn 빠진_인자는_오류다() {
        assert!(parse_args(&["--judge-dir".into(), "C:/가".into()]).is_err());
    }

    #[test]
    fn 없는_판정폴더는_오류다() {
        let e = run(&[
            "--judge-dir".into(),
            "C:/없는폴더_8877".into(),
            "--source-map".into(),
            "C:/x.tsv".into(),
            "--dest".into(),
            "C:/y".into(),
        ])
        .expect_err("실패해야 한다");
        assert!(e.contains("폴더가 아닙니다"));
    }
}
