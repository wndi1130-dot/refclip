//! 모아보기 페이지 스크립트를 진짜 브라우저(헤드리스 크롬)에서 돌려 보는 동작 시험.
//!
//! 2026-11-24 검수(웹 GPT-6.2 xhigh)에서 「글자 비교 시험만으로는 누르기 순서·알림·포커스를
//! 볼 수 없다」는 지적이 나와 더했다. 클립보드(`execCommand`·`navigator.clipboard`)와
//! `window.open`은 페이지 안에서 가짜로 바꿔 끼우고, 실제 실행 파일이 만든 HTML 로
//! 바로 복사·연달아 누르기·늦게 끝난 비동기 요청·알림 상태·꾸밈 키·글 선택을 본다.
//!
//! 크롬은 `REFGALLERY_CHROME` 또는 기본 설치 위치에서 찾는다. 없으면 실패한다(조용히 건너뛰지 않는다).
//! 크롬은 시험 전용 임시 프로필(`--user-data-dir`)로 띄워 사용자의 크롬과 섞이지 않고,
//! 제한시간을 넘기면 끈다.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn temp_root(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let p = std::env::temp_dir().join(format!("refgallery 브라우저 {tag} {nanos}"));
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

fn chrome() -> PathBuf {
    if let Ok(p) = std::env::var("REFGALLERY_CHROME") {
        return PathBuf::from(p);
    }
    let candidates = [
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    ];
    for c in candidates {
        if Path::new(c).is_file() {
            return PathBuf::from(c);
        }
    }
    panic!("크롬을 찾지 못했다 — REFGALLERY_CHROME 에 chrome.exe 경로를 주세요");
}

/// 디스크 경로를 `file:///` 주소로 (한글·공백·기호는 UTF-8 퍼센트 인코딩).
fn file_url(path: &Path) -> String {
    let s = path.display().to_string().replace('\\', "/");
    let mut out = String::from("file:///");
    for b in s.trim_start_matches('/').as_bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~/:".contains(b) {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// 헤드리스 크롬으로 페이지를 열고, 가상 시간을 다 쓴 뒤의 DOM 을 받는다.
/// 제한시간을 넘기면 크롬을 끄고 실패한다.
fn dump_dom(page: &Path, profile: &Path, limit: Duration) -> String {
    let mut child = Command::new(chrome())
        .args([
            "--headless=new",
            "--disable-gpu",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            &format!("--user-data-dir={}", profile.display()),
            "--virtual-time-budget=60000",
            "--dump-dom",
            &file_url(page),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("크롬이 떠야 한다");
    let mut stdout = child.stdout.take().expect("표준 출력이 있어야 한다");
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > limit => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("크롬이 {limit:?} 안에 끝나지 않아 껐다");
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => panic!("크롬 상태를 읽지 못했다: {e}"),
        }
    }
    reader.join().expect("출력 읽기 스레드")
}

/// 페이지 안에서 도는 시험 스크립트. 결과는 `<pre id="result">` 에 한 줄씩(ok:/fail:/path:) 쓴다.
const HARNESS: &str = r#"<script>
(async function(){
const out=[];const ok=(n,c,d)=>out.push((c?'ok:':'fail:')+n+(c?'':' | '+d));
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
const figs=[...document.querySelectorAll('main figure')];
const links=figs.map(f=>f.querySelector('a'));
const root=document.body.getAttribute('data-root');
const want=i=>root+'\\'+decodeURIComponent(links[i].getAttribute('href')).split('/').join('\\');
let copied=[];let execOk=true;
document.execCommand=function(c){if(c!=='copy'){return false}const el=document.activeElement;copied.push(el&&el.tagName==='TEXTAREA'?el.value:'<글상자 아님>');return execOk};
let opened=[];window.open=function(u){opened.push(u);return null};
const clip={impl:null};Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:t=>clip.impl(t)}});
const toast=()=>document.querySelector('.toast');
const cls=()=>toast()?toast().className:'';
const shown=()=>toast()?toast().querySelector('span').textContent:'';
const lit=()=>document.querySelectorAll('figure.copied').length;
let lastPrevented=null;
window.addEventListener('click',e=>{lastPrevented=e.defaultPrevented;e.preventDefault()});
window.addEventListener('auxclick',e=>{lastPrevented=e.defaultPrevented;e.preventDefault()});
function click(el,o){const e=new MouseEvent('click',Object.assign({bubbles:true,cancelable:true,button:0},o||{}));el.dispatchEvent(e)}

for(let i=0;i<figs.length;i++){click(links[i]);out.push('path:'+copied[copied.length-1])}
await sleep(3000);

links[0].focus();copied=[];click(links[0]);
ok('바로복사_경로',copied[0]===want(0),copied[0]);
ok('바로복사_알림',cls()==='toast show ok',cls());
ok('바로복사_포커스_되돌림',document.activeElement===links[0],document.activeElement&&document.activeElement.tagName);
ok('바로복사_강조',figs[0].classList.contains('copied'),'');
ok('바로복사_기본동작_막음',lastPrevented===true,String(lastPrevented));

copied=[];click(links[0]);click(links[1]);click(links[2]);
ok('연달아_마지막_경로',copied.length===3&&copied[2]===want(2),JSON.stringify(copied));
ok('연달아_강조는_하나',lit()===1&&figs[2].classList.contains('copied'),String(lit()));
ok('연달아_알림은_마지막',shown()===want(2),shown());
await sleep(1000);ok('강조_꺼짐',lit()===0,String(lit()));
await sleep(2000);ok('성공알림_저절로_숨음',cls()==='toast',cls());

execOk=false;let n=0;
clip.impl=t=>{n++;return n===1?new Promise((_,j)=>setTimeout(()=>j(new Error('늦은 거절')),1500)):Promise.resolve()};
click(links[0]);ok('비동기_복사중_표시',cls()==='toast show wait',cls());
click(links[1]);await sleep(50);
ok('비동기_마지막이_성공',cls()==='toast show ok'&&shown()===want(1),cls()+' '+shown());
await sleep(2000);
ok('늦은_거절은_무시',shown()===want(1)&&cls().indexOf('bad')<0,cls()+' '+shown());
await sleep(1500);

n=0;clip.impl=t=>{n++;return n===1?new Promise(r=>setTimeout(r,1500)):Promise.resolve()};
click(links[0]);click(links[1]);await sleep(2000);
ok('늦은_성공은_다시누르기_알림',cls()==='toast show stale'&&shown()===want(1),cls()+' '+shown());
ok('늦은_성공뒤_강조없음',lit()===0,String(lit()));
await sleep(5000);ok('다시누르기_알림은_남음',cls()==='toast show stale',cls());
{const x=toast().querySelector('.x');if(x){x.click()}}ok('닫기_단추',cls()==='toast',cls());

clip.impl=t=>Promise.reject(new Error('거절'));
click(links[2]);await sleep(50);
ok('둘다_실패',cls()==='toast show bad'&&shown()===want(2),cls()+' '+shown());
await sleep(10000);ok('실패알림은_남음',cls()==='toast show bad',cls());
clip.impl=t=>new Promise(()=>{});
click(links[1]);ok('멈춘_요청_복사중',cls()==='toast show wait',cls());
await sleep(4500);ok('멈춘_요청_제한시간뒤_실패',cls()==='toast show bad'&&shown()===want(1),cls()+' '+shown());

execOk=true;clip.impl=t=>Promise.resolve();click(links[0]);await sleep(20);
ok('성공알림은_누르기_통과',cls().indexOf('show')>=0&&getComputedStyle(toast()).pointerEvents==='none',cls()+' '+getComputedStyle(toast()).pointerEvents);
execOk=false;clip.impl=t=>Promise.reject(new Error('거절'));click(links[0]);await sleep(20);
ok('실패알림은_누르기_잡음',getComputedStyle(toast()).pointerEvents==='auto',getComputedStyle(toast()).pointerEvents);
execOk=true;

copied=[];opened=[];
const cap=figs[1].querySelector('figcaption .ko');
click(cap,{ctrlKey:true});
ok('설명글_ctrl은_원본열기',opened.length===1&&opened[0]===links[1].getAttribute('href')&&copied.length===0,JSON.stringify(opened)+JSON.stringify(copied));
click(links[1],{ctrlKey:true});
ok('링크_ctrl은_브라우저_기본',copied.length===0&&lastPrevented===false&&opened.length===1,String(lastPrevented));
click(links[1],{shiftKey:true});
ok('링크_shift는_브라우저_기본',copied.length===0&&lastPrevented===false,String(lastPrevented));
cap.dispatchEvent(new MouseEvent('auxclick',{bubbles:true,cancelable:true,button:1}));
ok('설명글_가운데단추는_원본열기',opened.length===2,JSON.stringify(opened));
click(cap);ok('설명글_그냥누르기는_복사',copied[copied.length-1]===want(1),JSON.stringify(copied));

copied=[];
const r=document.createRange();r.selectNodeContents(cap);const s=getSelection();s.removeAllRanges();s.addRange(r);
click(cap);ok('같은칸_글선택뒤는_복사안함',copied.length===0,JSON.stringify(copied));
const cap2=figs[2].querySelector('figcaption .ko');click(cap2);
ok('다른칸은_복사',copied.length===1&&copied[0]===want(2),JSON.stringify(copied));
ok('글선택_되돌림',String(getSelection())===cap.textContent,String(getSelection()));
s.removeAllRanges();

document.body.insertAdjacentHTML('beforeend','<pre id="res'+'ult">'+out.join('\n')+'\nend</pre>');
})().catch(e=>document.body.insertAdjacentHTML('beforeend','<pre id="res'+'ult">fail:예외 | '+e+'\nend</pre>'));
</script>"#;

/// 이 시험이 기대하는 항목 (하나라도 빠지거나 fail 이면 실패).
const EXPECTED: [&str; 31] = [
    "바로복사_경로",
    "바로복사_알림",
    "바로복사_포커스_되돌림",
    "바로복사_강조",
    "바로복사_기본동작_막음",
    "연달아_마지막_경로",
    "연달아_강조는_하나",
    "연달아_알림은_마지막",
    "강조_꺼짐",
    "성공알림_저절로_숨음",
    "비동기_복사중_표시",
    "비동기_마지막이_성공",
    "늦은_거절은_무시",
    "늦은_성공은_다시누르기_알림",
    "늦은_성공뒤_강조없음",
    "다시누르기_알림은_남음",
    "닫기_단추",
    "둘다_실패",
    "실패알림은_남음",
    "멈춘_요청_복사중",
    "멈춘_요청_제한시간뒤_실패",
    "성공알림은_누르기_통과",
    "실패알림은_누르기_잡음",
    "설명글_ctrl은_원본열기",
    "링크_ctrl은_브라우저_기본",
    "링크_shift는_브라우저_기본",
    "설명글_가운데단추는_원본열기",
    "설명글_그냥누르기는_복사",
    "같은칸_글선택뒤는_복사안함",
    "다른칸은_복사",
    "글선택_되돌림",
];

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

#[test]
fn 진짜_브라우저에서_누르기_동작이_검수_기준을_지킨다() {
    let root = temp_root("동작");
    let dir = root.join("01_시험 모음");
    fs::create_dir_all(&dir).expect("폴더");
    let names = [
        "가_1-A one.png",
        "나_2-B & two.png",
        "다_3-C [three] 100%.png",
    ];
    for n in names {
        write_png(&dir.join(n));
    }
    // REFGALLERY_BIN 을 주면 그 실행 파일(예: bin\ 에 깔린 것, 옛 판)이 만든 HTML 을 본다.
    let bin = std::env::var("REFGALLERY_BIN")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_refgallery").to_string());
    let out = Command::new(&bin)
        .args(["--root", &root.display().to_string()])
        .output()
        .expect("refgallery 가 돌아야 한다");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let html = fs::read_to_string(root.join("00_모아보기.html")).expect("HTML");
    assert_eq!(html.matches("</body>").count(), 1);
    let page = root.join("시험.html");
    fs::write(
        &page,
        html.replace("</body>", &format!("{HARNESS}\n</body>")),
    )
    .expect("시험 페이지");

    let profile = temp_root("프로필");
    let dom = dump_dom(&page, &profile, Duration::from_secs(120));
    let _ = fs::remove_dir_all(&profile);

    let start = dom
        .find("<pre id=\"result\">")
        .unwrap_or_else(|| panic!("결과가 없다 — 스크립트가 끝까지 돌지 않았다:\n{dom}"));
    let body = &dom[start + "<pre id=\"result\">".len()..];
    let body = unescape(&body[..body.find("</pre>").expect("결과 닫힘")]);
    let lines: Vec<&str> = body.lines().collect();
    assert_eq!(lines.last(), Some(&"end"), "{body}");

    let fails: Vec<&&str> = lines.iter().filter(|l| l.starts_with("fail:")).collect();
    assert!(fails.is_empty(), "실패한 항목:\n{fails:#?}");
    for want in EXPECTED {
        assert!(
            lines.contains(&format!("ok:{want}").as_str()),
            "{want} 결과가 없다:\n{body}"
        );
    }

    // 복사된 경로를 페이지 바깥(디스크)에서 따로 확인한다.
    let paths: Vec<&str> = lines
        .iter()
        .filter_map(|l| l.strip_prefix("path:"))
        .collect();
    assert_eq!(paths.len(), names.len(), "{body}");
    for (p, n) in paths.iter().zip(names) {
        assert!(Path::new(p).is_file(), "복사된 경로가 파일이 아니다: {p}");
        assert!(p.ends_with(n), "{p} 는 {n} 으로 끝나야 한다");
        assert!(p.starts_with(&root.display().to_string()), "{p}");
    }
    fs::remove_dir_all(&root).ok();
}
