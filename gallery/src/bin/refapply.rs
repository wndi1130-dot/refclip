//! `refapply` — 판정 결과대로 고른 파일만 `한글-영어원문` 이름으로 대상 폴더에 넣는다.
//!
//! 쓰는 법:
//!   refapply --judge-dir <판정폴더> --source-map <원본목록.tsv> --dest <대상폴더> [--dry-run]
//!
//! 원본은 복사만 하고 지우지 않는다. 버릴 것 처리는 이 도구가 하지 않는다.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use refgallery::apply::{parse_sources, parse_verdicts, plan_validated, Source, Verdict};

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

/// 대상 뿌리 및 기존 상위 경로가 심볼릭 링크/정션이 아니며 안전한지 확인한다 (`P2-R2-03`).
fn check_dest_root(dest: &Path) -> Result<(), String> {
    let mut probe = Some(dest);
    while let Some(dir) = probe {
        if let Ok(meta) = fs::symlink_metadata(dir) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "대상 경로 또는 상위 경로가 링크입니다(허용하지 않음): {}",
                    dir.display()
                ));
            }
            if dir == dest && !meta.is_dir() {
                return Err(format!("대상이 폴더가 아닙니다: {}", dest.display()));
            }
        }
        probe = dir.parent();
    }
    Ok(())
}

/// 옮길 대상 경로가 대상 뿌리 안에 있는지 (정규화한 뿌리 기준).
fn dest_path_ok(dest_root: &Path, to: &Path) -> bool {
    match (fs::canonicalize(dest_root), fs::canonicalize(to)) {
        (Ok(root), Ok(real)) => real.starts_with(root),
        // 아직 없는 파일: 부모 폴더가 뿌리 안이면 된다.
        (Ok(root), Err(_)) => match to.parent().and_then(|p| fs::canonicalize(p).ok()) {
            Some(parent) => parent.starts_with(root),
            None => false,
        },
        // 대상 뿌리 자체가 없으면 모든 대상이 뿌리 밖이다.
        (Err(_), _) => false,
    }
}

#[cfg(windows)]
fn final_path_from_opened_handle(file: &fs::File) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFinalPathNameByHandleW(
            hFile: *mut std::ffi::c_void,
            lpszFilePath: *mut u16,
            cchFilePath: u32,
            dwFlags: u32,
        ) -> u32;
    }

    let handle = file.as_raw_handle();
    let needed = unsafe { GetFinalPathNameByHandleW(handle, std::ptr::null_mut(), 0, 0) };
    if needed == 0 || needed > 32 * 1024 {
        return None;
    }
    let mut buf = vec![0u16; needed as usize];
    let written = unsafe { GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), needed, 0) };
    if written == 0 || written >= needed {
        return None;
    }
    Some(PathBuf::from(OsString::from_wide(&buf[..written as usize])))
}

fn opened_file_within_root(file: &fs::File, to: &Path, can_dest: &Path) -> Result<bool, PathBuf> {
    #[cfg(windows)]
    {
        if let Some(actual) = final_path_from_opened_handle(file) {
            if actual.starts_with(can_dest)
                && fs::canonicalize(to).is_ok_and(|real_to| real_to == actual)
            {
                return Ok(true);
            }
            return Err(actual);
        }
        Err(to.to_path_buf())
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(hmeta) = file.metadata() else {
            return Err(to.to_path_buf());
        };
        let Ok(real_to) = fs::canonicalize(to) else {
            return Err(to.to_path_buf());
        };
        if !real_to.starts_with(can_dest) {
            return Err(real_to);
        }
        let Ok(pmeta) = fs::symlink_metadata(&real_to) else {
            return Err(real_to);
        };
        if hmeta.dev() == pmeta.dev() && hmeta.ino() == pmeta.ino() {
            Ok(true)
        } else {
            Err(real_to)
        }
    }
}

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

/// 대상 부모 폴더와 그 조상 경로(정규화 전 원본 경로 포함!)에 링크/정션이 없고 `can_dest` 내부임을 확인한 뒤 정규화 경로를 반환한다 (`P2-R2-03`).
fn verify_parent_within_root(parent: &Path, can_dest: &Path) -> Result<PathBuf, String> {
    // A. 정규화(`canonicalize`) 이전에 원본 `parent`의 모든 기존 조상을 검사해 중간 정션(`root/alias/nested`)을 즉시 거부한다.
    let mut orig_cur: Option<&Path> = Some(parent);
    while let Some(dir) = orig_cur {
        if dir.as_os_str().is_empty() {
            break;
        }
        if let Ok(m) = fs::symlink_metadata(dir) {
            if is_reparse_or_symlink(&m) {
                return Err(format!(
                    "대상 상위 경로에 링크/정션이 포함되어 있습니다: {}",
                    dir.display()
                ));
            }
        }
        orig_cur = dir.parent();
    }

    let meta = fs::symlink_metadata(parent)
        .map_err(|e| format!("대상 상위 폴더 확인 실패 {}: {e}", parent.display()))?;
    if !meta.is_dir() || is_reparse_or_symlink(&meta) {
        return Err(format!(
            "대상 상위 경로가 링크이거나 폴더가 아닙니다: {}",
            parent.display()
        ));
    }
    let can_parent = fs::canonicalize(parent)
        .map_err(|e| format!("대상 상위 폴더 정규화 실패 {}: {e}", parent.display()))?;
    if !can_parent.starts_with(can_dest) {
        return Err(format!(
            "대상 뿌리 밖 상위 경로입니다: {}",
            parent.display()
        ));
    }
    // B. 정규화 경로에서도 `can_dest`까지 모든 중간 조상을 재확인한다.
    let mut cur: Option<&Path> = Some(&can_parent);
    while let Some(dir) = cur {
        if let Ok(m) = fs::symlink_metadata(dir) {
            if is_reparse_or_symlink(&m) {
                return Err(format!(
                    "대상 상위 경로에 링크/정션이 포함되어 있습니다: {}",
                    dir.display()
                ));
            }
        }
        if dir == can_dest {
            break;
        }
        cur = dir.parent();
    }
    Ok(can_parent)
}

/// `create_new(true)` + Windows `DELETE` 권한으로 파일을 열어 후속 검증/복사 실패 시 경로 재해석 없이 핸들 자체로 삭제할 수 있게 한다 (`P2-R2-03`).
fn open_create_new_pinned(path: &Path) -> std::io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const DELETE: u32 = 0x0001_0000;
        const FILE_READ_ATTRIBUTES: u32 = 0x0080;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.access_mode(GENERIC_WRITE | DELETE | FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts.open(path)
}

/// 경로를 다시 해석(`remove_file(&path)`)하지 않고 이미 연 커널 파일 핸들 자체에 delete-on-close를 설정한 뒤 닫으며,
/// 실패 시 호출자에게 `Err`를 전파한다 (`P2-R2-03`).
fn delete_opened_handle(file: fs::File) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        #[repr(C)]
        struct FileDispositionInfo {
            delete_file: u8,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn SetFileInformationByHandle(
                hFile: *mut std::ffi::c_void,
                FileInformationClass: u32,
                lpFileInformation: *const std::ffi::c_void,
                dwBufferSize: u32,
            ) -> i32;
        }
        let info = FileDispositionInfo { delete_file: 1 };
        let ok = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                4,
                (&info as *const FileDispositionInfo).cast(),
                std::mem::size_of::<FileDispositionInfo>() as u32,
            )
        };
        let os_err = if ok == 0 {
            Some(std::io::Error::last_os_error())
        } else {
            None
        };
        drop(file);
        if let Some(err) = os_err {
            return Err(format!("열린 파일 핸들 삭제 실패: {err}"));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        drop(file);
        Ok(())
    }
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
    let (moves, missing) = plan_validated(&verdicts, &sources).map_err(|e| e.to_string())?;

    let mut copied = 0usize;
    let mut skipped_existing = 0usize;
    let mut failed: Vec<String> = Vec::new();
    if !args.dry_run && !moves.is_empty() {
        check_dest_root(&args.dest)?;
        if !args.dest.exists() {
            fs::create_dir_all(&args.dest).map_err(|e| {
                format!("대상 폴더를 만들 수 없습니다 {}: {e}", args.dest.display())
            })?;
            check_dest_root(&args.dest)?;
        }
        let can_dest =
            fs::canonicalize(&args.dest).map_err(|e| format!("대상 폴더 확인 실패: {e}"))?;
        for m in &moves {
            let to = args
                .dest
                .join(m.to_rel.replace('/', std::path::MAIN_SEPARATOR_STR));
            if let Some(parent) = to.parent() {
                // P1-07: 폴더를 새로 만들기 전에, 이미 존재하는 가장 깊은 상위 폴더가 링크가 아니며
                // 정규화된 실제 경로도 대상 뿌리 안에 있는지 먼저 확인한다.
                let ancestor_safe = {
                    let mut probe = Some(parent);
                    let mut ok = false;
                    while let Some(dir) = probe {
                        if let Ok(meta) = fs::symlink_metadata(dir) {
                            if meta.file_type().is_symlink() {
                                ok = false;
                            } else if let Ok(real_anc) = fs::canonicalize(dir) {
                                ok = real_anc.starts_with(&can_dest);
                            }
                            break;
                        }
                        probe = dir.parent();
                    }
                    ok
                };
                if !ancestor_safe {
                    failed.push(format!(
                        "대상 뿌리 밖 상위 경로입니다: {}",
                        parent.display()
                    ));
                    continue;
                }
                if let Err(e) = fs::create_dir_all(parent) {
                    failed.push(format!("{} 폴더를 못 만듭니다: {e}", parent.display()));
                    continue;
                }
            }
            // 링크·`..` 로 뿌리 밖을 가리키지 않는지 한 번 더 확인한다.
            if !dest_path_ok(&args.dest, &to) {
                failed.push(format!("대상 뿌리 밖 경로입니다: {}", to.display()));
                continue;
            }
            let Some(file_name) = to.file_name() else {
                failed.push(format!("잘못된 대상 파일 이름: {}", to.display()));
                continue;
            };
            let pinned_parent = match to.parent() {
                Some(p) => match verify_parent_within_root(p, &can_dest) {
                    Ok(cp) => cp,
                    Err(e) => {
                        failed.push(e);
                        continue;
                    }
                },
                None => can_dest.clone(),
            };
            let pinned_to = pinned_parent.join(file_name);
            // 절대 덮어쓰지 않는다: 검증된 정규화 부모 경로 아래에서 `create_new` + `DELETE` 권한으로 연다 (`P2-R2-03`).
            let mut out = match open_create_new_pinned(&pinned_to) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    skipped_existing += 1;
                    continue;
                }
                Err(e) => {
                    failed.push(format!("{} -> {}: {e}", m.from, to.display()));
                    continue;
                }
            };
            // 생성 직후 열린 핸들(`out`) 자체의 커널 최종 경로가 대상 뿌리(`can_dest`) 내부인지 검증하고,
            // 실패 시 핸들을 닫고 경로 재해석(`remove_file(&to)`)으로 다른 파일을 지우는 경쟁 조건 없이 핸들 자체로 즉시 삭제한다 (`P2-R2-03`).
            if opened_file_within_root(&out, &pinned_to, &can_dest).is_err() {
                if let Err(del_err) = delete_opened_handle(out) {
                    failed.push(format!(
                        "대상 뿌리 밖 경로 삭제 실패 {}: {del_err}",
                        to.display()
                    ));
                } else {
                    failed.push(format!("대상 뿌리 밖 경로입니다: {}", to.display()));
                }
                continue;
            }
            match fs::File::open(&m.from).and_then(|mut inp| std::io::copy(&mut inp, &mut out)) {
                Ok(_) => copied += 1,
                Err(e) => {
                    if let Err(del_err) = delete_opened_handle(out) {
                        failed.push(format!("{} -> {}: {e} ({del_err})", m.from, to.display()));
                    } else {
                        failed.push(format!("{} -> {}: {e}", m.from, to.display()));
                    }
                }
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

    #[test]
    fn pinned_handle_delete_unlinks_open_file_and_parent_check_blocks_outside() {
        let base = std::env::temp_dir().join(format!("refapply_p2_{}", std::process::id()));
        let root = base.join("root");
        let outside = base.join("outside");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let can_root = fs::canonicalize(&root).unwrap();
        assert!(super::verify_parent_within_root(&root, &can_root).is_ok());
        assert!(super::verify_parent_within_root(&outside, &can_root).is_err());

        #[cfg(windows)]
        {
            let sym_dir = root.join("sym_out");
            if std::os::windows::fs::symlink_dir(&outside, &sym_dir).is_ok() {
                assert!(super::verify_parent_within_root(&sym_dir, &can_root).is_err());
            }
        }

        let victim = root.join("victim.jpg");
        let file = super::open_create_new_pinned(&victim).unwrap();
        use std::io::Write;
        (&file).write_all(b"temp-data").unwrap();
        super::delete_opened_handle(file).unwrap();
        assert!(
            !victim.exists(),
            "delete_opened_handle must unlink victim via handle"
        );

        #[cfg(windows)]
        {
            // P2-R2-03-A: original-path parent junction (`root/alias/nested` -> `root/real`) must fail.
            let real_dir = root.join("real");
            let real_nested = real_dir.join("nested");
            fs::create_dir_all(&real_nested).unwrap();
            let alias = root.join("alias");
            let mk = std::process::Command::new("cmd.exe")
                .args([
                    "/c",
                    "mklink",
                    "/J",
                    &alias.to_string_lossy(),
                    &real_dir.to_string_lossy(),
                ])
                .output()
                .unwrap();
            assert!(mk.status.success(), "mklink /J failed: {:?}", mk);
            let alias_nested = alias.join("nested");
            assert!(
                super::verify_parent_within_root(&alias_nested, &can_root).is_err(),
                "parent junction in original path must be rejected before canonicalization"
            );

            // P2-R2-03-B: read-only open file handle deletion failure must propagate `Err`.
            let ro_victim = root.join("readonly_victim.jpg");
            let ro_file = super::open_create_new_pinned(&ro_victim).unwrap();
            let mut perms = fs::metadata(&ro_victim).unwrap().permissions();
            perms.set_readonly(true);
            fs::set_permissions(&ro_victim, perms).unwrap();
            let del_res = super::delete_opened_handle(ro_file);
            assert!(
                del_res.is_err(),
                "read-only handle deletion must propagate error"
            );
            let mut perms_clear = fs::metadata(&ro_victim).unwrap().permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms_clear.set_readonly(false);
            let _ = fs::set_permissions(&ro_victim, perms_clear);
        }

        let keeper = root.join("keep.jpg");
        {
            let mut kfile = super::open_create_new_pinned(&keeper).unwrap();
            kfile.write_all(b"keep-data").unwrap();
            kfile.sync_all().unwrap();
        }
        assert_eq!(fs::read(&keeper).unwrap(), b"keep-data");
        let _ = fs::remove_dir_all(&base);
    }
}
