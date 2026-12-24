//! `refapply` 통합 시험 — 진짜 폴더·진짜 실행 파일, 한글·공백 경로.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_root(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let p = std::env::temp_dir().join(format!("refapply 시험 {tag} {nanos}"));
    fs::create_dir_all(&p).expect("임시 폴더");
    p
}

fn run_bin(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_refapply"))
        .args(args)
        .output()
        .expect("실행 파일이 돌아야 한다");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn setup(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let judge = root.join("판정");
    let src = root.join("원본 폴더");
    let dest = root.join("래퍼런스 모음");
    fs::create_dir_all(&judge).expect("폴더");
    fs::create_dir_all(&src).expect("폴더");
    fs::write(src.join("a.jpg"), b"AAA").expect("원본");
    fs::write(src.join("b.webp"), b"BBB").expect("원본");
    fs::write(src.join("c.jpg"), b"CCC").expect("원본");
    let map = root.join("원본목록.tsv");
    fs::write(
        &map,
        format!(
            "a\t{}\t05_아카이브\nb\t{}\t06_웹\nc\t{}\t05_아카이브\n",
            src.join("a.jpg").display(),
            src.join("b.webp").display(),
            src.join("c.jpg").display()
        ),
    )
    .expect("원본목록");
    (judge, map, dest)
}

#[test]
fn 고른_것만_한글_영어_이름으로_복사된다() {
    let root = temp_root("기본");
    let (judge, map, dest) = setup(&root);
    fs::write(
        judge.join("판정_arg_01.tsv"),
        "키\t한글이름\t영어원문\t한줄이유\n\
         a\t보잉_은빛비행기_1945\tBoeing 1945\t구성이 강함\n\
         b\t웹_건축사무소_흑백그리드\tdriessenarchitectuur.nl\t절제됨\n\
         # 처리: arg_01.tsv, 입력 3줄, 유지 2줄\n",
    )
    .expect("판정");

    let (ok, stdout, stderr) = run_bin(&[
        "--judge-dir",
        &judge.display().to_string(),
        "--source-map",
        &map.display().to_string(),
        "--dest",
        &dest.display().to_string(),
    ]);
    assert!(ok, "성공해야 한다: {stderr}");
    assert!(stdout.contains("복사함: 2건"), "{stdout}");

    let kept = dest
        .join("05_아카이브")
        .join("보잉_은빛비행기_1945-Boeing 1945.jpg");
    assert!(kept.exists(), "고른 것이 있어야 한다");
    assert_eq!(fs::read(&kept).expect("읽기"), b"AAA");
    assert!(dest
        .join("06_웹")
        .join("웹_건축사무소_흑백그리드-driessenarchitectuur.nl.webp")
        .exists());
    assert!(
        !dest.join("05_아카이브").join("c.jpg").exists(),
        "안 고른 것은 안 와야 한다"
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn 같은_이름이_둘이면_번호가_붙는다() {
    let root = temp_root("겹침");
    let (judge, map, dest) = setup(&root);
    fs::write(
        judge.join("판정_x.tsv"),
        "a\t같은이름\tSame\t\nc\t같은이름\tSame\t\n",
    )
    .expect("판정");
    let (ok, _, stderr) = run_bin(&[
        "--judge-dir",
        &judge.display().to_string(),
        "--source-map",
        &map.display().to_string(),
        "--dest",
        &dest.display().to_string(),
    ]);
    assert!(ok, "{stderr}");
    let d = dest.join("05_아카이브");
    assert!(d.join("같은이름-Same.jpg").exists());
    assert!(d.join("같은이름-Same_2.jpg").exists());
    fs::remove_dir_all(&root).ok();
}

#[test]
fn 원본에_없는_키는_보고하고_나머지는_옮긴다() {
    let root = temp_root("없는키");
    let (judge, map, dest) = setup(&root);
    fs::write(judge.join("판정_x.tsv"), "a\t가\tA\t\n없는키123\t나\tB\t\n").expect("판정");
    let (ok, stdout, stderr) = run_bin(&[
        "--judge-dir",
        &judge.display().to_string(),
        "--source-map",
        &map.display().to_string(),
        "--dest",
        &dest.display().to_string(),
    ]);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("없는키123"), "{stdout}");
    assert!(stdout.contains("복사함: 1건"), "{stdout}");
    fs::remove_dir_all(&root).ok();
}

#[test]
fn dry_run은_아무것도_쓰지_않는다() {
    let root = temp_root("연습");
    let (judge, map, dest) = setup(&root);
    fs::write(judge.join("판정_x.tsv"), "a\t가\tA\t\n").expect("판정");
    let (ok, stdout, stderr) = run_bin(&[
        "--judge-dir",
        &judge.display().to_string(),
        "--source-map",
        &map.display().to_string(),
        "--dest",
        &dest.display().to_string(),
        "--dry-run",
    ]);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("복사하지 않았습니다"));
    assert!(!dest.exists(), "대상 폴더가 생기면 안 된다");
    fs::remove_dir_all(&root).ok();
}

#[test]
fn 두번_돌려도_덮어쓰지_않는다() {
    let root = temp_root("두번");
    let (judge, map, dest) = setup(&root);
    fs::write(judge.join("판정_x.tsv"), "a\t가\tA\t\n").expect("판정");
    let argv = [
        "--judge-dir",
        &judge.display().to_string(),
        "--source-map",
        &map.display().to_string(),
        "--dest",
        &dest.display().to_string(),
    ]
    .map(String::from);
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let (ok1, _, e1) = run_bin(&argv);
    assert!(ok1, "{e1}");
    let (ok2, stdout2, e2) = run_bin(&argv);
    assert!(ok2, "{e2}");
    assert!(stdout2.contains("건너뜀: 1건"), "{stdout2}");
    fs::remove_dir_all(&root).ok();
}

#[test]
fn 대상_폴더를_벗어나는_원본목록은_오류다() {
    let root = temp_root("탈출");
    let (judge, _map, dest) = setup(&root);
    let src_file = root.join("원본 폴더").join("a.jpg");
    // 하위 폴더 칸에 `..` 를 넣어 대상 뿌리 밖으로 밀어내려는 시도.
    let evil_map = root.join("evil.tsv");
    fs::write(&evil_map, format!("a\t{}\t../../밖\n", src_file.display())).expect("원본목록");
    fs::write(judge.join("판정_x.tsv"), "a\t가\tA\t\n").expect("판정");
    let (ok, _stdout, stderr) = run_bin(&[
        "--judge-dir",
        &judge.display().to_string(),
        "--source-map",
        &evil_map.display().to_string(),
        "--dest",
        &dest.display().to_string(),
    ]);
    assert!(!ok, "대상 밖 경로는 거부해야 한다: {stderr}");
    assert!(stderr.contains("안전하지 않은 대상 하위 폴더"), "{stderr}");
    assert!(!root.join("밖").exists(), "뿌리 밖에 파일이 생기면 안 된다");
    fs::remove_dir_all(&root).ok();
}

#[test]
fn 이미_있는_대상_파일은_덮어쓰지_않는다() {
    let root = temp_root("덮어쓰기");
    let (judge, map, dest) = setup(&root);
    fs::write(judge.join("판정_x.tsv"), "a\t가\tA\t\n").expect("판정");
    let existing = dest.join("05_아카이브").join("가-A.jpg");
    fs::create_dir_all(existing.parent().unwrap()).expect("폴더");
    fs::write(&existing, b"OLD-CONTENT").expect("기존 파일");
    let (ok, stdout, stderr) = run_bin(&[
        "--judge-dir",
        &judge.display().to_string(),
        "--source-map",
        &map.display().to_string(),
        "--dest",
        &dest.display().to_string(),
    ]);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("건너뜀: 1건"), "{stdout}");
    assert_eq!(
        fs::read(&existing).expect("읽기"),
        b"OLD-CONTENT",
        "create_new 는 기존 파일을 절대 덮어쓰지 않는다"
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn 판정이_비면_오류로_끝난다() {
    let root = temp_root("빈판정");
    let (judge, map, dest) = setup(&root);
    let (ok, _, stderr) = run_bin(&[
        "--judge-dir",
        &judge.display().to_string(),
        "--source-map",
        &map.display().to_string(),
        "--dest",
        &dest.display().to_string(),
    ]);
    assert!(!ok);
    assert!(stderr.contains("판정 줄이 하나도 없습니다"), "{stderr}");
    fs::remove_dir_all(&root).ok();
}

#[test]
fn 원본목록_하위폴더_끝공백은_트림으로_숨기지_않고_거부한다() {
    let root = temp_root("끝공백");
    let (judge, _map, dest) = setup(&root);
    let src_file = root.join("원본 폴더").join("a.jpg");
    let bad_map = root.join("trailing_space.tsv");
    fs::write(&bad_map, format!("a\t{}\tbad \n", src_file.display())).expect("원본목록");
    fs::write(judge.join("판정_x.tsv"), "a\t가\tA\t\n").expect("판정");
    let (ok, _stdout, stderr) = run_bin(&[
        "--judge-dir",
        &judge.display().to_string(),
        "--source-map",
        &bad_map.display().to_string(),
        "--dest",
        &dest.display().to_string(),
    ]);
    assert!(
        !ok,
        "trailing space subdir must fail instead of being trimmed: {stderr}"
    );
    assert!(stderr.contains("안전하지 않은 대상 하위 폴더"), "{stderr}");
    assert!(!dest.exists());

    // P2-R2-03: 공백만 있는 하위 폴더·앞 공백 하위 폴더도 거부한다.
    for bad in ["   ", " leading"] {
        let bad_ws = root.join(format!("ws_{}.tsv", bad.len()));
        fs::write(&bad_ws, format!("a\t{}\t{bad}\n", src_file.display())).expect("원본목록");
        let (ok_ws, _, err_ws) = run_bin(&[
            "--judge-dir",
            &judge.display().to_string(),
            "--source-map",
            &bad_ws.display().to_string(),
            "--dest",
            &dest.display().to_string(),
        ]);
        assert!(!ok_ws, "{bad:?} subdir must be rejected: {err_ws}");
        assert!(!dest.exists());
    }

    fs::remove_dir_all(&root).ok();
}

#[cfg(windows)]
#[test]
fn 정션_탈출_하위폴더는_파일을_쓰지_않고_차단한다() {
    let root = temp_root("정션탈출");
    let (judge, _map, dest) = setup(&root);
    let outside = root.join("외부 폴더");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(&dest).unwrap();
    let junc = dest.join("05_아카이브");
    let mk = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &junc.display().to_string(),
            &outside.display().to_string(),
        ])
        .output()
        .expect("mklink 실행");
    assert!(
        mk.status.success(),
        "Windows NTFS 정션(mklink /J) 생성 실패: {}",
        String::from_utf8_lossy(&mk.stderr)
    );
    let src_file = root.join("원본 폴더").join("a.jpg");
    let map_j = root.join("junc_map.tsv");
    fs::write(&map_j, format!("a\t{}\t05_아카이브\n", src_file.display())).unwrap();
    fs::write(judge.join("판정_x.tsv"), "a\t가\tA\t\n").unwrap();

    let (ok, _stdout, stderr) = run_bin(&[
        "--judge-dir",
        &judge.display().to_string(),
        "--source-map",
        &map_j.display().to_string(),
        "--dest",
        &dest.display().to_string(),
    ]);
    assert!(!ok, "정션 탈출은 실패해야 한다: {stderr}");
    assert!(
        !outside.join("가-A.jpg").exists(),
        "정션 너머 외부 폴더에 파일을 쓰면 안 된다"
    );
    let _ = fs::remove_dir(&junc);
    fs::remove_dir_all(&root).ok();
}
