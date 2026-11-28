//! `refserve` — HTTP Range 를 지원하는 로컬 정적 파일 서버.
//!
//! 쓰는 법: refserve --root <폴더> [--port 5191] [--bind 127.0.0.1]
//!
//! 종료는 프로세스 종료로 한다. 자식 프로세스는 만들지 않는다.

use std::net::{IpAddr, TcpListener};
use std::path::PathBuf;
use std::process::ExitCode;

use refgallery::serve::{serve, MAX_CONNECTIONS};

const HELP: &str = "쓰는 법: refserve --root <폴더> [--port 5191] [--bind 127.0.0.1]";

struct Args {
    root: PathBuf,
    port: u16,
    bind: IpAddr,
}

fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut root = None;
    let mut port = 5191u16;
    let mut bind: IpAddr = IpAddr::from([127, 0, 0, 1]);
    let mut i = 0;
    while i < argv.len() {
        let key = argv[i].as_str();
        let val = argv
            .get(i + 1)
            .ok_or_else(|| format!("{key} 뒤에 값이 없습니다"))?;
        match key {
            "--root" => root = Some(PathBuf::from(val)),
            "--port" => {
                port = val
                    .parse()
                    .map_err(|_| format!("포트가 숫자가 아닙니다: {val}"))?
            }
            "--bind" => {
                bind = val
                    .parse()
                    .map_err(|_| format!("주소가 틀렸습니다: {val}"))?
            }
            _ => return Err(format!("모르는 옵션: {key}")),
        }
        i += 2;
    }
    let root = root.ok_or_else(|| "--root 가 필요합니다".to_string())?;
    Ok(Args { root, port, bind })
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse_args(&argv) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}\n{HELP}");
            return ExitCode::from(2);
        }
    };
    if !args.root.is_dir() {
        eprintln!("뿌리 폴더가 없습니다: {}", args.root.display());
        return ExitCode::from(2);
    }
    let listener = match TcpListener::bind((args.bind, args.port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("포트를 열 수 없습니다 {}:{}: {e}", args.bind, args.port);
            return ExitCode::from(1);
        }
    };
    println!(
        "refserve: http://{}:{}/ 뿌리 {}",
        args.bind,
        args.port,
        args.root.display()
    );
    match serve(listener, args.root, MAX_CONNECTIONS) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("수신 오류: {e}");
            ExitCode::from(1)
        }
    }
}
