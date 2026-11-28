//! 진짜 폴더·진짜 실행 파일로 도는 통합 시험.
//! 한글·공백 경로, 빈 폴더, 없는 폴더, 겹쳐 돌리기(덮어쓰기)까지 본다.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_root(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let p = std::env::temp_dir().join(format!("refgallery 시험 {tag} {nanos}"));
    fs::create_dir_all(&p).expect("임시 폴더를 만들어야 한다");
    p
}

/// 1x1 PNG 한 장을 쓴다.
fn write_png(path: &Path) {
    const PNG: [u8; 67] = [
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    fs::write(path, PNG).expect("이미지를 써야 한다");
}

fn run_bin(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_refgallery"))
        .args(args)
        .output()
        .expect("실행 파일이 돌아야 한다");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn 한글과_공백이_든_폴더에서_모아보기를_만든다() {
    let root = temp_root("기본");
    let a = root.join("04_X_글_대표이미지");
    let b = root.join("03 표지 모음").join("01_첫 묶음");
    fs::create_dir_all(&a).expect("폴더");
    fs::create_dir_all(&b).expect("폴더");
    write_png(&a.join("모토로라_1967-Motorola annual report, 1967.png"));
    write_png(&a.join("보잉_1945-Boeing 1945.png"));
    fs::write(a.join("메모.md"), "이미지가 아님").expect("메모");
    write_png(&b.join("아이비엠_1986-IBM 1986.png"));

    let (ok, stdout, stderr) = run_bin(&["--root", &root.display().to_string()]);
    assert!(ok, "성공해야 한다: {stderr}");
    assert!(stdout.contains("모두 3장"), "{stdout}");

    let html = fs::read_to_string(root.join("00_모아보기.html")).expect("HTML이 있어야 한다");
    assert!(html.contains("grid-template-columns:repeat(5,1fr)"));
    assert!(html.contains("모토로라 1967"));
    assert!(html.contains("Motorola annual report, 1967"));
    assert!(html.contains("모토로라_1967-Motorola annual report, 1967.png"));
    assert!(html.contains("03 표지 모음 / 01 첫 묶음"));
    assert!(
        !html.contains("메모.md"),
        "이미지가 아닌 파일은 빠져야 한다"
    );
    assert!(html.contains("1판"));

    fs::remove_dir_all(&root).ok();
}

#[test]
fn 이미지가_하나도_없으면_오류로_끝난다() {
    let root = temp_root("빈");
    fs::create_dir_all(root.join("빈 폴더")).expect("폴더");
    let (ok, _, stderr) = run_bin(&["--root", &root.display().to_string()]);
    assert!(!ok, "실패해야 한다");
    assert!(stderr.contains("찾지 못했습니다"), "{stderr}");
    assert!(!root.join("00_모아보기.html").exists());
    fs::remove_dir_all(&root).ok();
}

#[test]
fn 없는_폴더를_주면_오류로_끝난다() {
    let (ok, _, stderr) = run_bin(&["--root", "C:/이런_폴더는_없다_9988776655"]);
    assert!(!ok);
    assert!(stderr.contains("폴더가 아닙니다"), "{stderr}");
}

#[test]
fn 두번_돌려도_결과가_같고_임시파일이_남지_않는다() {
    let root = temp_root("두번");
    let a = root.join("01_모음");
    fs::create_dir_all(&a).expect("폴더");
    write_png(&a.join("가-A.png"));

    let (ok1, _, e1) = run_bin(&["--root", &root.display().to_string()]);
    assert!(ok1, "{e1}");
    let first = fs::read_to_string(root.join("00_모아보기.html")).expect("HTML");
    let (ok2, _, e2) = run_bin(&["--root", &root.display().to_string()]);
    assert!(ok2, "{e2}");
    let second = fs::read_to_string(root.join("00_모아보기.html")).expect("HTML");
    assert_eq!(first, second, "같은 입력이면 같은 결과여야 한다");
    assert!(
        !root.join("00_모아보기.html.tmp").exists(),
        "임시 파일이 남으면 안 된다"
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn 메모_파일의_설명이_구역에_붙는다() {
    let root = temp_root("메모");
    let a = root.join("05_아카이브");
    fs::create_dir_all(&a).expect("폴더");
    write_png(&a.join("가-A.png"));
    fs::write(
        root.join("_모아보기_메모.tsv"),
        "# 주석은 건너뜀\n05_아카이브\t연차보고서 표지 아카이브에서 받은 것\n",
    )
    .expect("메모 파일");

    let (ok, _, stderr) = run_bin(&["--root", &root.display().to_string()]);
    assert!(ok, "{stderr}");
    let html = fs::read_to_string(root.join("00_모아보기.html")).expect("HTML");
    assert!(
        html.contains("연차보고서 표지 아카이브에서 받은 것"),
        "{html}"
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn 판은_스물다섯칸마다_나뉜다() {
    let root = temp_root("판");
    let a = root.join("01_많음");
    fs::create_dir_all(&a).expect("폴더");
    for i in 0..26 {
        write_png(&a.join(format!("{i:02}_가-A{i}.png")));
    }
    let (ok, stdout, stderr) = run_bin(&["--root", &root.display().to_string()]);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("모두 26장"), "{stdout}");
    let html = fs::read_to_string(root.join("00_모아보기.html")).expect("HTML");
    assert!(html.contains("1판") && html.contains("2판"));
    assert!(!html.contains("3판"));
    fs::remove_dir_all(&root).ok();
}

#[test]
fn 도움말은_성공으로_끝난다() {
    let (ok, stdout, _) = run_bin(&["--help"]);
    assert!(ok);
    assert!(stdout.contains("쓰는 법"));
}

#[test]
fn 영상과_포스터는_한_칸으로_모인다() {
    let root = temp_root("영상 짝");
    let a = root.join("01_영상 모음");
    fs::create_dir_all(&a).expect("폴더");
    fs::write(a.join("가-A.mp4"), b"not really a video").expect("영상");
    write_png(&a.join("가-A.jpg"));
    write_png(&a.join("나-B.png"));

    let (ok, stdout, stderr) = run_bin(&["--root", &root.display().to_string()]);
    assert!(ok, "성공해야 한다: {stderr}");
    assert!(stdout.contains("모두 2장"), "{stdout}");
    assert!(stdout.contains("영상 1"), "{stdout}");

    let html = fs::read_to_string(root.join("00_모아보기.html")).expect("HTML이 있어야 한다");
    assert_eq!(html.matches("<figure").count(), 2, "칸은 둘이어야 한다");
    assert_eq!(html.matches("<video ").count(), 1);
    assert!(html.contains("poster=\"01_%EC%98%81%EC%83%81%20%EB%AA%A8%EC%9D%8C/"));
    assert!(html.contains("<script"));
    fs::remove_dir_all(&root).ok();
}

#[test]
fn 디스크_뿌리가_body에_한번_들어가고_칸_경로와_이으면_진짜_파일이다() {
    let root = temp_root("뿌리 경로");
    let sub = root.join("03 표지 모음").join("01_첫 묶음");
    fs::create_dir_all(&sub).expect("폴더");
    write_png(&sub.join("아이비엠_1986-IBM 1986 & co.png"));

    // 앞으로 빗금(/)으로 줘도 디스크 경로는 이 체제 구분자로 맞춰져야 한다.
    let given = root.display().to_string().replace('\\', "/");
    let (ok, _, stderr) = run_bin(&["--root", &given]);
    assert!(ok, "{stderr}");
    let html = fs::read_to_string(root.join("00_모아보기.html")).expect("HTML");

    let want_root = root.display().to_string();
    let attr = format!("<body data-root=\"{want_root}\">");
    assert!(html.contains(&attr), "{attr} 가 있어야 한다");
    assert_eq!(html.matches("data-root=").count(), 1);

    // 페이지 스크립트와 같은 규칙(뿌리 + 구분자 + 상대 경로)으로 이은 경로가 실제 파일이어야 한다.
    let rel = "03 표지 모음/01_첫 묶음/아이비엠_1986-IBM 1986 & co.png";
    let sep = std::path::MAIN_SEPARATOR_STR;
    let joined = format!("{want_root}{sep}{}", rel.replace('/', sep));
    assert!(Path::new(&joined).is_file(), "{joined}");
    fs::remove_dir_all(&root).ok();
}

#[test]
fn 영상만_든_폴더도_구역으로_잡힌다() {
    let root = temp_root("영상만");
    let a = root.join("02_영상만");
    fs::create_dir_all(&a).expect("폴더");
    fs::write(a.join("다-C.MP4"), b"fake").expect("영상");

    let (ok, stdout, stderr) = run_bin(&["--root", &root.display().to_string()]);
    assert!(ok, "성공해야 한다: {stderr}");
    assert!(stdout.contains("구역 1개"), "{stdout}");
    assert!(stdout.contains("모두 1장"), "{stdout}");
    assert!(stdout.contains("영상 1"), "{stdout}");
    let html = fs::read_to_string(root.join("00_모아보기.html")).expect("HTML");
    assert!(html.contains("<video ") && html.contains("preload=\"metadata\""));
    fs::remove_dir_all(&root).ok();
}
