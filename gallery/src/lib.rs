//! 레퍼런스 모음 폴더를 훑어 4x4 모아보기 HTML 한 장을 만든다.
//!
//! 판단(이름 쪼개기·판 나누기·HTML 조립)은 모두 순수 함수이고,
//! 파일 읽기는 [`FileSource`] 트레잇으로 주입받는다. 라이브러리 경로에서는
//! `unwrap`/`expect`를 쓰지 않고 오류를 [`GalleryError`]로 올린다.

pub mod apply;
pub mod serve;

use std::fmt;

/// 한 판에 들어가는 칸 수 (4x4).
pub const BOARD: usize = 25;

/// 모아보기를 만들다 생긴 오류.
#[derive(Debug, PartialEq, Eq)]
pub enum GalleryError {
    /// 폴더를 읽지 못했다.
    Read { path: String, reason: String },
    /// 훑을 구역이 하나도 주어지지 않았다.
    NoSections,
}

impl fmt::Display for GalleryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GalleryError::Read { path, reason } => {
                write!(f, "폴더를 읽지 못했습니다: {path} ({reason})")
            }
            GalleryError::NoSections => write!(f, "훑을 구역이 하나도 없습니다"),
        }
    }
}

impl std::error::Error for GalleryError {}

/// 폴더에서 이미지·영상 파일 이름을 가져오는 통로.
///
/// 진짜 파일 시스템 말고 시험용 가짜도 끼울 수 있게 트레잇으로 둔다.
pub trait FileSource {
    /// `rel` 폴더(뿌리 기준 상대 경로) 바로 아래의 이미지·영상 파일 이름을
    /// 돌려준다. 폴더가 없으면 빈 목록이다.
    fn list_media(&self, rel: &str) -> Result<Vec<String>, GalleryError>;
}

/// 모아보기에 넣을 구역 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionSpec {
    /// 화면에 보일 제목.
    pub title: String,
    /// 뿌리 기준 상대 폴더 경로.
    pub dir: String,
    /// 구역 설명 한 줄 (없으면 빈 문자열).
    pub note: String,
}

/// 칸의 종류.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Media {
    /// 그림 한 장.
    Image,
    /// 영상. `poster`는 같은 줄기의 이미지(뿌리 기준 상대 경로)로 첫 화면이다.
    Video { poster: Option<String> },
}

/// 칸 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// 뿌리 기준 상대 경로 (HTML `src`에 쓸 원본 꼴).
    pub rel_path: String,
    /// 파일 이름에서 뽑은 한글 쪽.
    pub korean: String,
    /// 파일 이름에서 뽑은 영어 원문 쪽 (없으면 빈 문자열).
    pub english: String,
    /// 확장자를 포함한 파일 이름 전체.
    pub file_name: String,
    /// 칸의 종류.
    pub media: Media,
}

/// 채워진 구역.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub title: String,
    pub note: String,
    pub items: Vec<Item>,
}

/// 모아보기 전체.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gallery {
    pub sections: Vec<Section>,
}

impl Section {
    /// 이 구역의 영상 칸 수.
    pub fn video_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i.media, Media::Video { .. }))
            .count()
    }
}

impl Gallery {
    /// 모든 구역의 칸 수 합.
    pub fn total(&self) -> usize {
        self.sections.iter().map(|s| s.items.len()).sum()
    }

    /// 모든 구역의 영상 칸 수 합.
    pub fn video_count(&self) -> usize {
        self.sections.iter().map(Section::video_count).sum()
    }
}

/// 이미지로 볼 확장자인지.
pub fn is_image(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".jpg", ".jpeg", ".png", ".webp", ".gif", ".avif"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

/// 영상으로 볼 확장자인지.
pub fn is_video(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".mp4", ".webm", ".m4v"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

/// 이미지이거나 영상인지.
pub fn is_media(name: &str) -> bool {
    is_image(name) || is_video(name)
}

/// 파일 이름 목록을 칸 목록으로 만든다.
///
/// 같은 폴더에서 영상 `S.mp4`와 줄기가 정확히 같은 이미지 `S.jpg`가 있으면
/// 칸 하나(영상, 이미지는 포스터)로 묶는다. 같은 줄기 이미지가 여럿이면
/// [`POSTER_ORDER`] 앞선 하나만 포스터로 쓰고 나머지는 이미지 칸으로 남는다.
/// 결과는 파일 이름순이다.
pub fn build_items(dir: &str, names: &[String]) -> Vec<Item> {
    let mut sorted: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|n| is_media(n))
        .collect();
    sorted.sort_unstable();

    let mut posters: Vec<(&str, &str)> = Vec::new();
    for v in sorted.iter().filter(|n| is_video(n)) {
        let stem = split_ext(v).0;
        let best = sorted
            .iter()
            .filter(|n| is_image(n) && split_ext(n).0 == stem)
            .min_by_key(|n| poster_rank(n));
        if let Some(img) = best {
            posters.push((v, img));
        }
    }

    let mut items = Vec::with_capacity(sorted.len());
    for n in sorted {
        if is_video(n) {
            let poster = posters.iter().find(|(v, _)| *v == n).map(|(_, img)| *img);
            items.push(make_video_item(dir, n, poster));
        } else if !posters.iter().any(|(_, img)| *img == n) {
            items.push(make_item(dir, n));
        }
    }
    items
}

/// 포스터로 쓸 이미지 확장자의 우선순위 (앞일수록 먼저).
const POSTER_ORDER: [&str; 6] = ["jpg", "jpeg", "png", "webp", "avif", "gif"];

fn poster_rank(name: &str) -> usize {
    let ext = split_ext(name).1.to_ascii_lowercase();
    POSTER_ORDER
        .iter()
        .position(|e| *e == ext)
        .unwrap_or(POSTER_ORDER.len())
}

/// 이름을 (줄기, 확장자)로 가른다. 점으로 시작하는 이름은 확장자가 없다.
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    }
}

/// 파일 이름을 `한글-영어원문` 규칙으로 쪼갠다.
///
/// 확장자를 뗀 뒤 **첫 번째** `-`에서 가른다. `-`가 없으면 전부 한글 쪽으로 본다.
/// 한글 쪽의 `_`는 공백으로 바꿔 읽기 좋게 만든다.
pub fn split_name(file_name: &str) -> (String, String) {
    let stem = match file_name.rfind('.') {
        Some(i) if i > 0 => &file_name[..i],
        _ => file_name,
    };
    match stem.find('-') {
        Some(i) => {
            let ko = stem[..i].replace('_', " ").trim().to_string();
            let en = stem[i + 1..].trim().to_string();
            (ko, en)
        }
        None => (stem.replace('_', " ").trim().to_string(), String::new()),
    }
}

/// HTML 본문에 그대로 넣어도 되게 막는다.
pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// 경로를 `src` 속성에 쓸 수 있게 퍼센트 인코딩한다.
///
/// 폴더 구분자 `/`는 남기고, 한글·공백·기호는 UTF-8 바이트로 인코딩한다.
pub fn encode_path(path: &str) -> String {
    const KEEP: &[u8] = b"-_.~/";
    let mut out = String::with_capacity(path.len() * 2);
    for b in path.as_bytes() {
        if b.is_ascii_alphanumeric() || KEEP.contains(b) {
            out.push(*b as char);
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
    out
}

/// 칸 목록을 16칸짜리 판으로 나눈다. 마지막 판은 모자랄 수 있다.
pub fn boards(items: &[Item]) -> Vec<&[Item]> {
    if items.is_empty() {
        return Vec::new();
    }
    items.chunks(BOARD).collect()
}

/// 파일 이름 하나를 칸으로 만든다.
pub fn make_item(dir: &str, file_name: &str) -> Item {
    let (korean, english) = split_name(file_name);
    Item {
        rel_path: join_rel(dir, file_name),
        korean,
        english,
        file_name: file_name.to_string(),
        media: Media::Image,
    }
}

/// 영상 파일 이름 하나를 칸으로 만든다. `poster_file`은 같은 폴더의 이미지 이름이다.
pub fn make_video_item(dir: &str, file_name: &str, poster_file: Option<&str>) -> Item {
    let mut item = make_item(dir, file_name);
    item.media = Media::Video {
        poster: poster_file.map(|p| join_rel(dir, p)),
    };
    item
}

fn join_rel(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{}/{}", dir.trim_end_matches('/'), name)
    }
}

/// 통로에서 구역들을 읽어 모아보기를 만든다.
pub fn collect(src: &dyn FileSource, specs: &[SectionSpec]) -> Result<Gallery, GalleryError> {
    if specs.is_empty() {
        return Err(GalleryError::NoSections);
    }
    let mut sections = Vec::with_capacity(specs.len());
    for spec in specs {
        let names = src.list_media(&spec.dir)?;
        let items = build_items(&spec.dir, &names);
        sections.push(Section {
            title: spec.title.clone(),
            note: spec.note.clone(),
            items,
        });
    }
    Ok(Gallery { sections })
}

/// 구역 제목으로 앵커 id를 만든다 (영숫자 아닌 것은 `-`로).
pub fn anchor_id(idx: usize, title: &str) -> String {
    let slug: String = title
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect();
    format!("s{idx}-{}", slug.trim_matches('-'))
}

/// 모아보기를 HTML 한 장으로 만든다. 디스크 뿌리를 모르므로 칸을 누르면
/// 뿌리 기준 상대 경로가 복사된다. 뿌리를 아는 쪽은 [`build_html_with_root`]를 쓴다.
pub fn build_html(gallery: &Gallery, title: &str, made_on: &str) -> String {
    build_html_with_root(gallery, title, made_on, "")
}

/// 모아보기를 HTML 한 장으로 만든다.
///
/// `disk_root`는 모아보기 폴더의 디스크 절대 경로(예: `D:\래퍼런스 모음`)다.
/// `<body data-root>`에 한 번만 넣고, 칸을 누르면 페이지 스크립트가
/// `disk_root` + 구분자 + 칸의 상대 경로를 클립보드에 복사한다(다른 모델에 붙여 넣기용).
/// 빈 문자열이면 상대 경로만 복사한다. Ctrl·가운데 단추로 누르면 예전처럼 원본이 새 창에서 열린다.
pub fn build_html_with_root(
    gallery: &Gallery,
    title: &str,
    made_on: &str,
    disk_root: &str,
) -> String {
    let mut h = String::with_capacity(gallery.total() * 300 + 8192);
    h.push_str("<!doctype html>\n<html lang=\"ko\">\n<head>\n<meta charset=\"utf-8\">\n");
    h.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>");
    h.push_str(&escape_html(title));
    h.push_str("</title>\n<style>\n");
    h.push_str(STYLE);
    h.push_str("</style>\n</head>\n");
    if disk_root.is_empty() {
        h.push_str("<body>\n");
    } else {
        h.push_str("<body data-root=\"");
        h.push_str(&escape_html(disk_root));
        h.push_str("\">\n");
    }
    h.push_str("<header>\n<div class=\"bar\">\n<div class=\"bar-l\">\n");
    h.push_str("<button type=\"button\" class=\"iconbtn\" id=\"rgSideToggle\" title=\"폴더 목록 접기/펼치기\" aria-label=\"폴더 목록 토글\">☰</button>\n");
    h.push_str("<div class=\"brand\"><h1>");
    h.push_str(&escape_html(title));
    h.push_str("</h1>\n<p class=\"sub\">만든 날 ");
    h.push_str(&escape_html(made_on));
    h.push_str(" · 모두 ");
    h.push_str(&gallery.total().to_string());
    h.push('장');
    if gallery.video_count() > 0 {
        h.push_str(" · 영상 ");
        h.push_str(&gallery.video_count().to_string());
        h.push('개');
    }
    h.push_str(" · 한 판은 5×5 · ");
    h.push_str(COPY_HINT);
    h.push_str("</p></div></div>\n");
    h.push_str("<div class=\"bar-c\"><div class=\"search-wrap\">");
    h.push_str("<input id=\"rgSearch\" type=\"search\" placeholder=\"검색 (이름·키워드·폴더)  /\" autocomplete=\"off\" aria-label=\"래퍼런스 검색\">");
    h.push_str("<span class=\"search-meta\" id=\"rgSearchMeta\"></span>");
    h.push_str("</div></div>\n");
    h.push_str("<div class=\"bar-r\">");
    h.push_str("<div class=\"seg\" id=\"rgFilterSeg\" role=\"group\" aria-label=\"필터\">");
    h.push_str("<button type=\"button\" data-f=\"all\" class=\"on\">전체</button>");
    h.push_str("<button type=\"button\" data-f=\"uncl\">미분류</button>");
    h.push_str("<button type=\"button\" data-f=\"img\">이미지</button>");
    h.push_str("<button type=\"button\" data-f=\"vid\">영상</button>");
    h.push_str("</div>");
    h.push_str("<div class=\"seg\" id=\"rgColSeg\" role=\"group\" aria-label=\"열 수\">");
    h.push_str("<button type=\"button\" data-c=\"4\">4열</button>");
    h.push_str("<button type=\"button\" data-c=\"5\" class=\"on\">5열</button>");
    h.push_str("<button type=\"button\" data-c=\"6\">6열</button>");
    h.push_str("</div>");
    h.push_str("<button type=\"button\" class=\"pillbtn\" id=\"rgCapToggle\" title=\"파일명 상세 표시 전환\">간결</button>");
    h.push_str("<button type=\"button\" class=\"pillbtn gold\" id=\"rgClassifyBtn\" title=\"미분류 파일들을 AI 에이전트에 바로 붙여넣을 정리 프롬프트로 복사합니다\">✦ AI 분류</button>");
    h.push_str("</div></div>\n");
    h.push_str("<nav id=\"rgSide\" aria-label=\"구역 폴더 목록\">\n");
    h.push_str("<div class=\"side-head\"><span>폴더 구역</span><span class=\"side-tip\">카드를 끌어서 이동</span></div>\n");
    h.push_str(
        "<button type=\"button\" class=\"side-all on\" id=\"rgSideAll\"><span>전체 보기</span><b>",
    );
    h.push_str(&gallery.total().to_string());
    h.push_str("</b></button>\n<div class=\"side-list\">");
    for (i, s) in gallery.sections.iter().enumerate() {
        let sec_dir = s
            .items
            .first()
            .and_then(|it| it.rel_path.rsplit_once('/').map(|(d, _)| d))
            .unwrap_or("");
        let is_uncl = s.title.contains("미분류") || sec_dir.contains("미분류");
        h.push_str("<a href=\"#");
        h.push_str(&anchor_id(i, &s.title));
        h.push_str("\" data-dir=\"");
        h.push_str(&escape_html(sec_dir));
        h.push('"');
        if is_uncl {
            h.push_str(" class=\"uncl\"");
        }
        h.push_str("><span class=\"nav-t\">");
        h.push_str(&escape_html(&s.title));
        h.push_str("</span> <b>");
        h.push_str(&s.items.len().to_string());
        h.push_str("</b></a>");
    }
    h.push_str("</div></nav>\n</header>\n<main>\n");

    for (i, s) in gallery.sections.iter().enumerate() {
        let sec_dir = s
            .items
            .first()
            .and_then(|it| it.rel_path.rsplit_once('/').map(|(d, _)| d))
            .unwrap_or("");
        h.push_str("<section id=\"");
        h.push_str(&anchor_id(i, &s.title));
        h.push_str("\" data-dir=\"");
        h.push_str(&escape_html(sec_dir));
        h.push_str("\">\n<h2>");
        h.push_str(&escape_html(&s.title));
        h.push_str(" <span class=\"count\">");
        h.push_str(&s.items.len().to_string());
        h.push('장');
        if s.video_count() > 0 {
            h.push_str(" · 영상 ");
            h.push_str(&s.video_count().to_string());
        }
        h.push_str("</span></h2>\n");
        if !s.note.is_empty() {
            h.push_str("<p class=\"note\">");
            h.push_str(&escape_html(&s.note));
            h.push_str("</p>\n");
        }
        if s.items.is_empty() {
            h.push_str("<p class=\"empty\">아직 없음</p>\n</section>\n");
            continue;
        }
        for (bi, board) in boards(&s.items).iter().enumerate() {
            h.push_str("<div class=\"boardlabel\">");
            h.push_str(&(bi + 1).to_string());
            h.push_str("판</div>\n<div class=\"board\">\n");
            for it in board.iter() {
                push_cell(&mut h, it);
            }
            h.push_str("</div>\n");
        }
        h.push_str("</section>\n");
    }
    h.push_str("</main>\n<script>\n");
    h.push_str(COPY_SCRIPT);
    if gallery.video_count() > 0 {
        h.push_str(HOVER_SCRIPT);
    }
    h.push_str(STUDIO_SCRIPT);
    h.push_str("</script>\n</body>\n</html>\n");
    h
}

/// 머리말에 붙는 쓰는 법 한 줄.
const COPY_HINT: &str =
    "<span class=\"hint\">칸을 누르면 파일 경로가 복사돼요 · Ctrl+누르기·가운데 단추는 원본 열기</span>";

/// 칸을 누르면 그 파일의 디스크 경로를 클립보드에 복사한다(문서 전체에 이벤트 위임).
///
/// - 경로 = `<body data-root>` + 구분자 + 칸 링크의 `href` 속성(퍼센트 인코딩을 풀고 `/`를 구분자로).
///   링크의 `.href` 속성 값은 `http://localhost…` 주소라서 쓰지 않고 `getAttribute('href')`를 쓴다.
/// - 복사 순서(2026-11-24 검수 뒤): **누르기 처리 안에서 바로** 숨긴 글상자 + `execCommand('copy')`로
///   복사한다. 동기라서 누른 순서대로 쓰이고 사용자 활성화도 살아 있다. 그 길이 안 될 때만
///   `navigator.clipboard.writeText`(비동기)를 쓰고, 요청 번호(`gen`)로 늦게 끝난 앞 요청의
///   알림·강조를 버린다. 앞 요청이 뒤 요청보다 늦게 클립보드에 쓴 것이 보이면 「다시 눌러 주세요」로 알린다.
/// - 숨긴 글상자를 쓴 뒤 포커스와 글 선택을 원래대로 되돌린다.
/// - 알림 상태: 숨김 → `wait`(비동기 복사 중) → `ok`(2.6초 뒤 저절로 숨김) / `bad`·`stale`(닫기 단추나
///   다음 누르기까지 남음). `ok`·`wait`는 누르기를 밑 칸으로 통과시킨다.
/// - 강조는 마지막에 복사한 칸 하나만(타이머 하나).
/// - 왼쪽 단추 + 꾸밈 키 없음 = 복사. Ctrl·⌘ = 원본 열기(링크 위는 브라우저 기본, 설명 글 위는 스크립트가 엶).
///   가운데 단추도 같다. Shift·Alt 는 링크 위에서 브라우저 기본 동작만 한다.
///   키보드는 칸 링크에서 Enter = 복사, Ctrl+Enter = 원본 열기.
/// - 설명 글에서 그 칸 안의 글자를 끌어 고른 경우는 복사하지 않는다.
const COPY_SCRIPT: &str = r#"(function(){
var root=document.body.getAttribute('data-root')||'';
var sep=root.indexOf('\\')>=0?'\\':'/';
function pathOf(a){
var rel=a.getAttribute('href')||'';
try{rel=decodeURIComponent(rel)}catch(e){}
if(!root){return rel}
var tail=rel.split('/').join(sep);
return root.charAt(root.length-1)===sep?root+tail:root+sep+tail;
}
var toast=null,msg=null,txt=null,timer=0;
var WORDS={ok:'경로를 복사했어요',wait:'복사하는 중…',bad:'복사하지 못했어요 — 아래 경로를 직접 고르세요',stale:'앞서 누른 칸의 경로가 늦게 들어갔어요 — 원하는 칸을 다시 눌러 주세요'};
function hide(){clearTimeout(timer);timer=0;if(toast){toast.className='toast'}}
function show(state,text){
if(!toast){toast=document.createElement('div');toast.className='toast';toast.setAttribute('role','status');
msg=document.createElement('b');txt=document.createElement('span');
var x=document.createElement('button');x.type='button';x.className='x';x.textContent='닫기';x.addEventListener('click',hide);
toast.appendChild(msg);toast.appendChild(txt);toast.appendChild(x);document.body.appendChild(toast)}
clearTimeout(timer);timer=0;
msg.textContent=WORDS[state];txt.textContent=text;
toast.className='toast show '+state;
if(state==='ok'){timer=setTimeout(hide,2600)}
}
var lit=null,litTimer=0;
function unflash(){clearTimeout(litTimer);litTimer=0;if(lit){lit.classList.remove('copied');lit=null}}
function flash(fig){unflash();lit=fig;fig.classList.add('copied');litTimer=setTimeout(unflash,900)}
function copyNow(text){
var active=document.activeElement,sel=window.getSelection?window.getSelection():null,ranges=[],i;
if(sel){for(i=0;i<sel.rangeCount;i++){ranges.push(sel.getRangeAt(i).cloneRange())}}
var t=document.createElement('textarea');t.value=text;t.setAttribute('readonly','');t.setAttribute('aria-hidden','true');t.tabIndex=-1;
t.style.cssText='position:fixed;left:-9999px;top:0;width:1px;height:1px;opacity:0';
var ok=false;
try{document.body.appendChild(t);t.focus({preventScroll:true});t.select();ok=document.execCommand('copy')===true}
catch(e){ok=false}
finally{
if(t.parentNode){t.parentNode.removeChild(t)}
if(sel){try{sel.removeAllRanges();for(i=0;i<ranges.length;i++){sel.addRange(ranges[i])}}catch(e){}}
if(active&&active!==document.body&&active.focus){try{active.focus({preventScroll:true})}catch(e){}}
}
return ok;
}
var gen=0,okGen=0,latest='';
function copy(text,fig){
var my=++gen;latest=text;unflash();
if(copyNow(text)){okGen=my;show('ok',text);flash(fig);return}
var cb=navigator.clipboard;
if(!cb||!cb.writeText){show('bad',text);return}
show('wait',text);
var p;try{p=cb.writeText(text)}catch(e){show('bad',text);return}
var guard=setTimeout(function(){if(my===gen&&okGen<my){show('bad',text)}},4000);
Promise.resolve(p).then(function(){
clearTimeout(guard);
if(my===gen){okGen=my;show('ok',text);flash(fig)}
else if(okGen>my){unflash();show('stale',latest)}
},function(){clearTimeout(guard);if(my===gen){show('bad',text)}});
}
function cellOf(e){
var t=e.target;var fig=t&&t.closest?t.closest('main figure'):null;if(!fig){return null}
var a=fig.querySelector('a[href]');if(!a){return null}
return {t:t,fig:fig,a:a,inLink:!!t.closest('a')};
}
function openOriginal(link){window.open(link.getAttribute('href'),'_blank','noopener')}
document.addEventListener('click',function(e){
if(e.button!==0){return}
var c=cellOf(e);if(!c){return}
if(e.ctrlKey||e.metaKey){if(!c.inLink){e.preventDefault();openOriginal(c.a)}return}
if(e.shiftKey||e.altKey){return}
var s=window.getSelection?window.getSelection():null;
if(!c.inLink&&s&&!s.isCollapsed&&s.containsNode(c.fig,true)){return}
e.preventDefault();
copy(pathOf(c.a),c.fig);
});
document.addEventListener('mousedown',function(e){if(e.button!==1){return}var c=cellOf(e);if(c&&!c.inLink){e.preventDefault()}});
document.addEventListener('auxclick',function(e){if(e.button!==1){return}var c=cellOf(e);if(c&&!c.inLink){e.preventDefault();openOriginal(c.a)}});
})();
"#;

fn push_cell(h: &mut String, it: &Item) {
    let enc = encode_path(&it.rel_path);
    match &it.media {
        Media::Image => {
            h.push_str("<figure><a href=\"");
            h.push_str(&enc);
            h.push_str(
                "\" target=\"_blank\" rel=\"noreferrer\"><img loading=\"lazy\" decoding=\"async\" src=\"",
            );
            h.push_str(&enc);
            h.push_str("\" alt=\"");
            h.push_str(&escape_html(&it.korean));
            h.push_str("\"></a><figcaption>");
            push_caption(h, it);
            h.push_str("</figcaption></figure>\n");
        }
        Media::Video { poster } => {
            // 칸은 소리 없는 미리보기만 한다(마우스를 올리면 재생). 누르면 이미지 칸처럼
            // 원본을 새 창에서 연다 — 칸 안 재생 단추는 「내리면 멈춤」과 부딪혀서 두지 않는다.
            h.push_str("<figure class=\"vid\"><a class=\"media\" href=\"");
            h.push_str(&enc);
            h.push_str("\" target=\"_blank\" rel=\"noreferrer\"><video muted loop playsinline");
            match poster {
                Some(p) => {
                    h.push_str(" preload=\"none\" poster=\"");
                    h.push_str(&encode_path(p));
                    h.push('"');
                }
                None => h.push_str(" preload=\"metadata\""),
            }
            h.push_str(" src=\"");
            h.push_str(&enc);
            h.push_str("\"></video><span class=\"badge\">영상</span></a><figcaption>");
            push_caption(h, it);
            h.push_str("</figcaption></figure>\n");
        }
    }
}

/// 칸 아래 글: 한글 이름, 영어 원문, 파일 이름 세 줄.
fn push_caption(h: &mut String, it: &Item) {
    h.push_str("<span class=\"ko\">");
    h.push_str(&escape_html(if it.korean.is_empty() {
        "(이름 없음)"
    } else {
        &it.korean
    }));
    h.push_str("</span>");
    if !it.english.is_empty() {
        h.push_str("<span class=\"en\">");
        h.push_str(&escape_html(&it.english));
        h.push_str("</span>");
    }
    h.push_str("<span class=\"fn\">");
    h.push_str(&escape_html(&it.file_name));
    h.push_str("</span>");
}

/// 마우스를 올리면 재생, 내리면 멈춤 (문서 전체에 이벤트 위임).
const HOVER_SCRIPT: &str = r#"(function(){
function vid(e){var t=e.target;return t&&t.closest?t.closest('video'):null}
document.addEventListener('mouseover',function(e){var v=vid(e);if(v&&!v.closest('.rg-lb')){var p=v.play();if(p&&p.catch){p.catch(function(){})}}});
document.addEventListener('mouseout',function(e){var v=vid(e);if(v&&!v.closest('.rg-lb')){v.pause()}});
})();
"#;

/// 스튜디오 UI: 좌측 접힘 사이드바·실시간 검색·필터·열/캡션 토글·라이트박스·드래그-드롭 폴더 이동·AI 분류 프롬프트 복사.
/// 주의: 기존 COPY_SCRIPT 의 1클릭 경로 복사·브라우저 동작 시험과 절대 충돌하지 않도록
/// 카드 내 보조 버튼(.rg-act)만 stopPropagation 하고 일반 클릭은 그대로 통과시킨다.
const STUDIO_SCRIPT: &str = r#"(function(){
var body=document.body;
var searchInput=document.getElementById('rgSearch');
var searchMeta=document.getElementById('rgSearchMeta');
var filterSeg=document.getElementById('rgFilterSeg');
var colSeg=document.getElementById('rgColSeg');
var capToggle=document.getElementById('rgCapToggle');
var sideToggle=document.getElementById('rgSideToggle');
var sideNav=document.getElementById('rgSide');
var sideAll=document.getElementById('rgSideAll');
var classifyBtn=document.getElementById('rgClassifyBtn');
var sideList=sideNav?sideNav.querySelector('.side-list'):null;

// 기본 간결 캡션 모드 (raw 파일명 숨김 -> 상단 '상세' 버튼으로 언제든 토글)
var savedCap=null,savedCols=null,savedSide=null;
try{savedCap=localStorage.getItem('rg_cap');savedCols=localStorage.getItem('rg_cols');savedSide=localStorage.getItem('rg_side')}catch(e){}
if(savedCap!=='full'){body.classList.add('compact');if(capToggle)capToggle.textContent='간결'}else{if(capToggle){capToggle.textContent='상세';capToggle.classList.add('on')}}
if(savedCols==='4'||savedCols==='6'){body.setAttribute('data-cols',savedCols);if(colSeg){colSeg.querySelectorAll('button').forEach(function(b){b.classList.toggle('on',b.getAttribute('data-c')===savedCols)})}}
if(savedSide==='closed'){body.classList.add('side-off')}

// 미분류 폴더를 사이드바 맨 위로 끌어올려 바로 보이게 정렬
if(sideList){
var uncls=[].slice.call(sideList.querySelectorAll('a.uncl'));
if(uncls.length){
var sep=document.createElement('div');sep.className='side-div';sep.textContent='분류 구역';
sideList.insertBefore(sep,sideList.firstChild);
for(var ui=uncls.length-1;ui>=0;ui--){sideList.insertBefore(uncls[ui],sideList.firstChild)}
var uh=document.createElement('div');uh.className='side-div gold';uh.textContent='미분류 대기';
sideList.insertBefore(uh,sideList.firstChild);
}
}

var sections=[].slice.call(document.querySelectorAll('main > section'));
var allFigs=[].slice.call(document.querySelectorAll('main figure'));
var selectedFigs=new Set();
var activeFilter='all';
var activeSecId='';
var searchQuery='';
var dragItems=[];

function relPathOf(fig){
var a=fig&&fig.querySelector('a[href]');if(!a)return '';
var rel=a.getAttribute('href')||'';
try{return decodeURIComponent(rel)}catch(e){return rel}
}

// 검색용 소문자 인덱스 미리 계산 + 드래그 가능 + 호버 보조 버튼(선택·확대) 부착
var figMeta=new WeakMap();
for(var i=0;i<allFigs.length;i++){
var f=allFigs[i];
var sec=f.closest('section');
var secTitle=sec&&sec.querySelector('h2')?sec.querySelector('h2').textContent:'';
var secDir=sec?sec.getAttribute('data-dir')||'':'';
var ko=f.querySelector('.ko')?f.querySelector('.ko').textContent:'';
var en=f.querySelector('.en')?f.querySelector('.en').textContent:'';
var fn=f.querySelector('.fn')?f.querySelector('.fn').textContent:'';
var isVid=f.classList.contains('vid');
var isUncl=secTitle.indexOf('미분류')>=0||secDir.indexOf('미분류')>=0;
figMeta.set(f,{text:(ko+' '+en+' '+fn+' '+secTitle).toLowerCase(),isVid:isVid,isUncl:isUncl,secId:sec?sec.id:'',secDir:secDir,ko:ko,en:en,fn:fn});
var mediaLink=f.querySelector('a[href]');if(mediaLink)mediaLink.setAttribute('draggable','true');

var tools=document.createElement('div');tools.className='rg-tools';
var chk=document.createElement('button');chk.type='button';chk.className='rg-act rg-chk';chk.title='선택 (여러 장 함께 드래그 이동)';chk.textContent='✓';
var zoom=document.createElement('button');zoom.type='button';zoom.className='rg-act rg-zoom';zoom.title='크게 보기 (더블클릭)';zoom.textContent='⤢';
tools.appendChild(chk);tools.appendChild(zoom);
f.appendChild(tools);
}

// 하단 일괄 이동 바 & 알림 바
var moveBar=document.createElement('div');moveBar.className='rg-movebar';
moveBar.innerHTML='<span id="rgSelCount">0개 선택됨</span><select id="rgMoveSel" aria-label="이동할 폴더"></select><button type="button" class="gold" id="rgMoveGo">이동</button><button type="button" id="rgMoveClr">선택 해제</button>';
document.body.appendChild(moveBar);
var selCountEl=moveBar.querySelector('#rgSelCount');
var moveSelEl=moveBar.querySelector('#rgMoveSel');
var moveGoBtn=moveBar.querySelector('#rgMoveGo');
var moveClrBtn=moveBar.querySelector('#rgMoveClr');

var navLinks=[].slice.call(document.querySelectorAll('#rgSide a[data-dir]'));
var folderOpts=[];
navLinks.forEach(function(a){
var d=a.getAttribute('data-dir')||'';
var t=a.querySelector('.nav-t')?a.querySelector('.nav-t').textContent:a.textContent;
if(d){folderOpts.push({dir:d,title:t});var o=document.createElement('option');o.value=d;o.textContent=t;moveSelEl.appendChild(o)}
});

function updateMoveBar(){
var n=selectedFigs.size;
selCountEl.textContent=n+'개 선택됨 (좌측 폴더로 드래그하거나 선택 이동)';
moveBar.classList.toggle('show',n>0);
}

function clearSelection(){
selectedFigs.forEach(function(f){f.classList.remove('rg-sel')});
selectedFigs.clear();
updateMoveBar();
}

moveClrBtn.addEventListener('click',clearSelection);

// 검색·필터 결과 없음 안내 배너 (폴더 스코프 검색 함정 1클릭 탈출!)
var mainEl=document.querySelector('main');
var emptyBox=document.createElement('div');emptyBox.id='rgEmpty';emptyBox.className='rg-empty';emptyBox.hidden=true;
if(mainEl){mainEl.insertBefore(emptyBox,mainEl.firstChild)}

function updateSearchPlaceholder(){
if(!searchInput)return;
searchInput.placeholder=activeSecId?'현재 폴더 내 검색  /':'검색 (이름·키워드·폴더)  /';
}

function resetAllFilters(){
searchQuery='';if(searchInput)searchInput.value='';
activeSecId='';activeFilter='all';
if(filterSeg){filterSeg.querySelectorAll('button').forEach(function(x){x.classList.toggle('on',x.getAttribute('data-f')==='all')})}
syncSideActive();applyFilters();
}

// 필터·검색 적용
function applyFilters(){
updateSearchPlaceholder();
var q=searchQuery.trim().toLowerCase();
var terms=q?q.split(/\s+/).filter(Boolean):[];
var filtering=Boolean(terms.length||activeFilter!=='all'||activeSecId);
body.classList.toggle('filtering',filtering);
var visibleCards=0;
for(var si=0;si<sections.length;si++){
var sec=sections[si];
if(activeSecId&&sec.id!==activeSecId){sec.hidden=true;continue}
var figs=[].slice.call(sec.querySelectorAll('figure'));
var secShown=0;
for(var fi=0;fi<figs.length;fi++){
var fig=figs[fi];
var m=figMeta.get(fig);
if(!m||fig.getAttribute('data-moved')==='1'){fig.hidden=true;continue}
var ok=true;
if(activeFilter==='vid'&&!m.isVid)ok=false;
else if(activeFilter==='img'&&m.isVid)ok=false;
else if(activeFilter==='uncl'&&!m.isUncl)ok=false;
if(ok&&terms.length){
for(var ti=0;ti<terms.length;ti++){if(m.text.indexOf(terms[ti])<0){ok=false;break}}
}
fig.hidden=!ok;
if(ok){secShown++;visibleCards++}
}
sec.hidden=filtering&&secShown===0;
}
if(searchMeta){
if(terms.length||activeFilter!=='all'||activeSecId){searchMeta.textContent=visibleCards+'건'}else{searchMeta.textContent=''}
}
if(emptyBox){
if(filtering&&visibleCards===0){
emptyBox.textContent='';
var msg=document.createElement('p');
if(activeFilter==='uncl'&&!terms.length){
msg.textContent='미분류 대기 항목이 0건이에요 — 깔끔하게 모두 정리되었습니다!';
}else if(activeSecId&&terms.length){
msg.textContent='현재 선택한 폴더 안에서 "'+searchQuery.trim()+'" 검색 결과가 없어요.';
}else{
msg.textContent='조건에 맞는 래퍼런스가 없습니다.';
}
emptyBox.appendChild(msg);
var acts=document.createElement('div');acts.className='rg-empty-acts';
if(activeSecId&&terms.length){
var bAll=document.createElement('button');bAll.type='button';bAll.className='gold';
bAll.textContent='전체 폴더에서 "'+searchQuery.trim()+'" 검색';
bAll.addEventListener('click',function(){activeSecId='';syncSideActive();applyFilters()});
acts.appendChild(bAll);
}
var bRst=document.createElement('button');bRst.type='button';bRst.textContent='필터 초기화';
bRst.addEventListener('click',resetAllFilters);
acts.appendChild(bRst);
emptyBox.appendChild(acts);
emptyBox.hidden=false;
}else{emptyBox.hidden=true}
}
}

var searchTimer=0;
if(searchInput){
searchInput.addEventListener('input',function(){
searchQuery=searchInput.value||'';
clearTimeout(searchTimer);
searchTimer=setTimeout(applyFilters,80);
});
}

if(filterSeg){
filterSeg.addEventListener('click',function(e){
var b=e.target.closest('button[data-f]');if(!b)return;
activeFilter=b.getAttribute('data-f');
filterSeg.querySelectorAll('button').forEach(function(x){x.classList.toggle('on',x===b)});
if(activeFilter==='uncl'||activeFilter==='all'){activeSecId='';syncSideActive()}
applyFilters();
});
}

if(colSeg){
colSeg.addEventListener('click',function(e){
var b=e.target.closest('button[data-c]');if(!b)return;
var c=b.getAttribute('data-c');
body.setAttribute('data-cols',c);
colSeg.querySelectorAll('button').forEach(function(x){x.classList.toggle('on',x===b)});
try{localStorage.setItem('rg_cols',c)}catch(err){}
});
}

if(capToggle){
capToggle.addEventListener('click',function(){
var isCompact=body.classList.toggle('compact');
capToggle.textContent=isCompact?'간결':'상세';
capToggle.classList.toggle('on',!isCompact);
try{localStorage.setItem('rg_cap',isCompact?'compact':'full')}catch(err){}
});
}

if(sideToggle){
sideToggle.addEventListener('click',function(){
var off=body.classList.toggle('side-off');
try{localStorage.setItem('rg_side',off?'closed':'open')}catch(err){}
});
}

function syncSideActive(){
if(sideAll)sideAll.classList.toggle('on',!activeSecId);
navLinks.forEach(function(a){
var id=(a.getAttribute('href')||'').replace(/^#/,'');
a.classList.toggle('on',Boolean(activeSecId&&id===activeSecId));
});
}

if(sideAll){
sideAll.addEventListener('click',function(){
activeSecId='';
syncSideActive();
applyFilters();
try{if(location.hash)history.replaceState(null,'',location.pathname+location.search)}catch(err){}
window.scrollTo({top:0,behavior:'smooth'});
});
}

navLinks.forEach(function(a){
a.addEventListener('click',function(e){
e.preventDefault();
var id=(a.getAttribute('href')||'').replace(/^#/,'');
activeSecId=(activeSecId===id)?'':id;
syncSideActive();
applyFilters();
window.scrollTo({top:0,behavior:'smooth'});
try{
if(activeSecId){history.replaceState(null,'','#'+encodeURIComponent(activeSecId))}
else if(location.hash){history.replaceState(null,'',location.pathname+location.search)}
}catch(err){}
});
});

// 초기 해시(#s24-22-X-미분류 등 한글 퍼센트 인코딩 포함)가 있으면 해당 구역으로 바로 포커스
function applyInitialHash(){
var h=(location.hash||'').replace(/^#/,'');
try{h=decodeURIComponent(h)}catch(e){}
if(!h){
if(activeSecId){activeSecId='';syncSideActive();applyFilters()}
return;
}
var target=document.getElementById(h);
if(target&&target.tagName==='SECTION'){
activeSecId=h;syncSideActive();applyFilters();
}
}
applyInitialHash();
window.addEventListener('hashchange',applyInitialHash);

// RefClip 확장 브릿지 RPC (`gallery-bridge.js`)
var bridgeSeq=1,bridgeWaiters={};
window.addEventListener('message',function(ev){
if(ev.source!==window||!ev.data||ev.data.__refclip_gallery!=='res')return;
var w=bridgeWaiters[ev.data.reqId];
if(w){clearTimeout(w.t);delete bridgeWaiters[ev.data.reqId];w.res(ev.data.resp)}
});
function callBridge(action,payload){
return new Promise(function(resolve){
if(document.documentElement.dataset.refclipBridge!=='1'){
resolve({ok:false,noBridge:true,message:'크롬에서 RefClip 확장을 새로고침한 뒤 http://127.0.0.1:5191/00_모아보기.html 로 열어 주세요'});
return;
}
var reqId='gb_'+(bridgeSeq++);
var t=setTimeout(function(){delete bridgeWaiters[reqId];resolve({ok:false,message:'RefClip 응답 시간 초과'})},30000);
bridgeWaiters[reqId]={res:resolve,t:t};
window.postMessage({__refclip_gallery:'req',reqId:reqId,action:action,payload:payload||{}},'*');
});
}

// 스튜디오 알림 토스트 (기존 COPY_SCRIPT 의 .toast 와 겹치지 않도록 별도 .rg-notice)
var noticeEl=null,noticeTimer=0;
function showNotice(msg,isErr,undoFn){
if(!noticeEl){noticeEl=document.createElement('div');noticeEl.className='rg-notice';document.body.appendChild(noticeEl)}
clearTimeout(noticeTimer);
noticeEl.textContent='';
noticeEl.className='rg-notice show'+(isErr?' err':'');
var sp=document.createElement('span');sp.textContent=msg;noticeEl.appendChild(sp);
if(undoFn){
var ub=document.createElement('button');ub.type='button';ub.textContent='실행 취소';
ub.addEventListener('click',function(){noticeEl.className='rg-notice';undoFn()});
noticeEl.appendChild(ub);
}
noticeTimer=setTimeout(function(){if(noticeEl)noticeEl.className='rg-notice'},5200);
}

function bumpNavCount(dir,delta){
navLinks.forEach(function(a){
if(a.getAttribute('data-dir')===dir){
var b=a.querySelector('b');
if(b){var v=Math.max(0,(parseInt(b.textContent,10)||0)+delta);b.textContent=String(v)}
}
});
}

function refreshSectionHeaderCount(sec){
if(!sec)return;
var cnt=sec.querySelector('h2 .count');if(!cnt)return;
var figs=[].slice.call(sec.querySelectorAll('figure')).filter(function(f){return f.getAttribute('data-moved')!=='1'});
var vids=figs.filter(function(f){return f.classList.contains('vid')}).length;
cnt.textContent=figs.length+'장'+(vids>0?' · 영상 '+vids:'');
}

var moveBusy=false;
async function performMove(figs,targetDir,isUndo){
if(!figs.length||!targetDir)return;
if(moveBusy){showNotice('이전 이동 작업이 완료될 때까지 잠시만 기다려 주세요',false);return}
var rels=[],fromMap={},sameCount=0;
figs.forEach(function(f){
var m=figMeta.get(f)||{};
if(m.secDir===targetDir){sameCount++;return}
var r=relPathOf(f);
if(r){rels.push(r);fromMap[r]=f}
});
if(!rels.length){
if(sameCount>0){showNotice('이미 "'+targetDir+'" 폴더에 있는 항목입니다',false)}
return;
}
moveBusy=true;
try{
showNotice(rels.length+'건을 "'+targetDir+'"(으)로 이동 중…',false);
var resp=await callBridge('MOVE_ITEMS',{items:rels,target_section:targetDir,rebuild_html:true});
if(resp&&resp.ok&&resp.status==='noop'){
showNotice(resp.message||'이미 해당 폴더에 있는 항목입니다',false);
return;
}
if(!resp||!resp.ok||!resp.data||!resp.data.moved||!resp.data.moved.length){
showNotice((resp&&resp.message)||'이동 실패',true);
return;
}
var moved=resp.data.moved;
var undoGroups={};
var touchedSecs=new Set();
moved.forEach(function(pair){
var f=fromMap[pair.from_rel];
if(f){
var oldSec=f.closest('section');
var oldDir=(figMeta.get(f)||{}).secDir||'';
if(oldSec)touchedSecs.add(oldSec);
bumpNavCount(oldDir,-1);
bumpNavCount(targetDir,+1);
// DOM 에서 즉시 새 구역으로 이동 (새로고침 없이 반영!)
var destSec=document.querySelector('main > section[data-dir="'+CSS.escape(targetDir)+'"]');
var a=f.querySelector('a[href]');
var enc=pair.to_rel.split('/').map(encodeURIComponent).join('/');
if(a)a.setAttribute('href',enc);
var img=f.querySelector('img');if(img)img.setAttribute('src',enc);
var vid=f.querySelector('video');
if(vid){
vid.setAttribute('src',enc);
var oldPoster=vid.getAttribute('poster');
if(pair.moved_poster&&oldPoster){
var pm=oldPoster.match(/(\.[^./?#]+)$/);
var pext=pm?pm[1]:'.jpg';
vid.setAttribute('poster',enc.replace(/\.[^./?#]+$/,pext));
}
}
if(destSec){
touchedSecs.add(destSec);
var bd=destSec.querySelector('.board');
if(bd){
bd.insertBefore(f,bd.firstChild);
var m=figMeta.get(f);
if(m){
var newSecTitle=destSec.querySelector('h2')?destSec.querySelector('h2').textContent:'';
m.secId=destSec.id;m.secDir=targetDir;m.isUncl=targetDir.indexOf('미분류')>=0;
m.text=(m.ko+' '+m.en+' '+m.fn+' '+newSecTitle).toLowerCase();
}
}
}else{f.setAttribute('data-moved','1')}
if(!undoGroups[oldDir])undoGroups[oldDir]=[];
undoGroups[oldDir].push(f);
}
});
touchedSecs.forEach(refreshSectionHeaderCount);
clearSelection();
applyFilters();
var undoDirs=Object.keys(undoGroups).filter(Boolean);
showNotice(
moved.length+'건 이동 완료 → '+targetDir,
false,
!isUndo&&undoDirs.length===1?function(){performMove(undoGroups[undoDirs[0]],undoDirs[0],true)}:null
);
}finally{
moveBusy=false;
}
}

moveGoBtn.addEventListener('click',function(){
performMove(Array.from(selectedFigs),moveSelEl.value,false);
});

// 드래그-드롭 (카드 1장 또는 다중 선택 묶음 -> 좌측 사이드바 폴더!)
document.addEventListener('dragstart',function(e){
var fig=e.target&&e.target.closest?e.target.closest('main figure'):null;
if(!fig)return;
dragItems=selectedFigs.has(fig)?Array.from(selectedFigs):[fig];
fig.classList.add('dragging');
if(e.dataTransfer){
e.dataTransfer.effectAllowed='move';
e.dataTransfer.setData('text/plain',dragItems.map(relPathOf).join('\n'));
}
body.classList.add('rg-dragging');
});
document.addEventListener('dragend',function(){
dragItems=[];
body.classList.remove('rg-dragging');
document.querySelectorAll('.dragging,.drop-over').forEach(function(el){el.classList.remove('dragging','drop-over')});
});

navLinks.forEach(function(a){
a.addEventListener('dragover',function(e){
if(!dragItems.length||!a.getAttribute('data-dir'))return;
e.preventDefault();
if(e.dataTransfer)e.dataTransfer.dropEffect='move';
a.classList.add('drop-over');
});
a.addEventListener('dragleave',function(){a.classList.remove('drop-over')});
a.addEventListener('drop',function(e){
e.preventDefault();
a.classList.remove('drop-over');
var targetDir=a.getAttribute('data-dir');
if(dragItems.length&&targetDir){performMove(dragItems.slice(),targetDir,false)}
});
});

// 라이트박스 (크게 보기 + 좌우 탐색 + 영상 소리 재생 + 폴더 이동 + 단축키 C/Space)
var lb=document.createElement('div');lb.className='rg-lb';lb.hidden=true;
lb.innerHTML='<div class="rg-lb-bg"></div><div class="rg-lb-box"><button type="button" class="rg-lb-x" title="닫기 (ESC)">×</button><button type="button" class="rg-lb-nav prev" title="이전 (←)">‹</button><div class="rg-lb-stage" id="rgLbStage"></div><button type="button" class="rg-lb-nav next" title="다음 (→)">›</button><div class="rg-lb-foot"><div class="rg-lb-info"><div class="rg-lb-title-row"><b id="rgLbKo"></b><em class="rg-lb-idx" id="rgLbIdx"></em></div><span id="rgLbFn"></span></div><div class="rg-lb-acts"><select id="rgLbMoveSel" aria-label="폴더 이동"></select><button type="button" id="rgLbMoveBtn">폴더 이동</button><button type="button" id="rgLbCopyBtn" title="단축키 C">경로 복사</button><a id="rgLbOpenBtn" target="_blank" rel="noreferrer">원본 새 창</a></div></div></div>';
document.body.appendChild(lb);
var lbStage=lb.querySelector('#rgLbStage');
var lbKo=lb.querySelector('#rgLbKo');
var lbIdx=lb.querySelector('#rgLbIdx');
var lbFn=lb.querySelector('#rgLbFn');
var lbMoveSel=lb.querySelector('#rgLbMoveSel');
var lbMoveBtn=lb.querySelector('#rgLbMoveBtn');
var lbCopyBtn=lb.querySelector('#rgLbCopyBtn');
var lbOpenBtn=lb.querySelector('#rgLbOpenBtn');
folderOpts.forEach(function(fo){var o=document.createElement('option');o.value=fo.dir;o.textContent=fo.title;lbMoveSel.appendChild(o)});

var lbFig=null;
var lbPrevBtn=lb.querySelector('.prev');
var lbNextBtn=lb.querySelector('.next');
function visibleFigs(){return allFigs.filter(function(f){return !f.hidden&&!f.closest('section').hidden})}
function clearLightboxStage(){
lbStage.querySelectorAll('video').forEach(function(v){
try{v.pause();v.removeAttribute('src');v.load()}catch(e){}
});
lbStage.textContent='';
}
function openLightbox(fig){
lbFig=fig;
var m=figMeta.get(fig)||{};
var a=fig.querySelector('a[href]');
var rawHref=a?a.getAttribute('href')||'':'';
clearLightboxStage();
if(m.isVid){
var v=document.createElement('video');v.src=rawHref;v.controls=true;v.autoplay=true;v.loop=true;v.playsInline=true;
lbStage.appendChild(v);
}else{
var im=document.createElement('img');im.src=rawHref;im.alt=m.ko||'';
lbStage.appendChild(im);
}
lbKo.textContent=m.ko||m.fn||'';
lbFn.textContent=(m.en?m.en+' · ':'')+(m.fn||'');
lbOpenBtn.setAttribute('href',rawHref);
if(m.secDir)lbMoveSel.value=m.secDir;
var list=visibleFigs();
var pos=list.indexOf(fig);
if(lbIdx){lbIdx.textContent=pos>=0&&list.length>0?(pos+1)+' / '+list.length:''}
var multi=list.length>1;
if(lbPrevBtn)lbPrevBtn.hidden=!multi;
if(lbNextBtn)lbNextBtn.hidden=!multi;
lb.hidden=false;
}
function closeLightbox(){
lb.hidden=true;clearLightboxStage();lbFig=null;
}
function stepLightbox(dir){
if(!lbFig)return;
var list=visibleFigs();
var idx=list.indexOf(lbFig);
if(idx<0)return;
var next=list[(idx+dir+list.length)%list.length];
if(next)openLightbox(next);
}
lb.querySelector('.rg-lb-bg').addEventListener('click',closeLightbox);
lb.querySelector('.rg-lb-x').addEventListener('click',closeLightbox);
lb.querySelector('.prev').addEventListener('click',function(){stepLightbox(-1)});
lb.querySelector('.next').addEventListener('click',function(){stepLightbox(1)});
lbCopyBtn.addEventListener('click',function(){
if(!lbFig)return;
var a=lbFig.querySelector('a[href]');
if(a)a.click();
});
lbMoveBtn.addEventListener('click',async function(){
if(!lbFig)return;
var target=lbMoveSel.value;
var cur=lbFig;
closeLightbox();
await performMove([cur],target,false);
});

// 카드 보조 버튼 클릭(선택·확대) 및 더블클릭 확대
document.addEventListener('click',function(e){
var act=e.target&&e.target.closest?e.target.closest('.rg-act'):null;
if(!act)return;
e.preventDefault();e.stopPropagation();
var fig=act.closest('figure');if(!fig)return;
if(act.classList.contains('rg-chk')){
if(selectedFigs.has(fig)){selectedFigs.delete(fig);fig.classList.remove('rg-sel')}
else{selectedFigs.add(fig);fig.classList.add('rg-sel')}
updateMoveBar();
}else if(act.classList.contains('rg-zoom')){
openLightbox(fig);
}
},true);

document.addEventListener('dblclick',function(e){
var fig=e.target&&e.target.closest?e.target.closest('main figure'):null;
if(fig){e.preventDefault();openLightbox(fig)}
});

// 단축키: '/' 검색, ESC 닫기/초기화, 라이트박스 ←/→/C(복사)/Space(재생토글)
document.addEventListener('keydown',function(e){
if(!lb.hidden){
if(e.key==='Escape'){closeLightbox();return}
if(e.key==='ArrowLeft'){stepLightbox(-1);return}
if(e.key==='ArrowRight'){stepLightbox(1);return}
if((e.key==='c'||e.key==='C')&&!e.ctrlKey&&!e.metaKey&&!/INPUT|TEXTAREA|SELECT/.test(document.activeElement.tagName)){e.preventDefault();lbCopyBtn.click();return}
if(e.key===' '&&!/INPUT|TEXTAREA|SELECT|BUTTON/.test(document.activeElement.tagName)){
var v=lbStage.querySelector('video');
if(v){e.preventDefault();if(v.paused){var p=v.play();if(p&&p.catch)p.catch(function(){})}else{v.pause()}}
return;
}
return;
}
if(e.key==='/'&&document.activeElement!==searchInput&&!/INPUT|TEXTAREA|SELECT/.test(document.activeElement.tagName)){
e.preventDefault();if(searchInput){searchInput.focus();searchInput.select()}
}else if(e.key==='Escape'){
if(searchInput&&searchInput.value){searchInput.value='';searchQuery='';applyFilters()}
else if(selectedFigs.size){clearSelection()}
}
});

// 우하단 '↑ 맨 위로' 플로팅 버튼 (5,000+ 장 탐색 편의)
var topBtn=document.createElement('button');topBtn.type='button';topBtn.id='rgTopBtn';topBtn.className='rg-topbtn';topBtn.title='맨 위로 이동';topBtn.setAttribute('aria-label','맨 위로 이동');topBtn.textContent='↑';
topBtn.addEventListener('click',function(){window.scrollTo({top:0,behavior:'smooth'})});
document.body.appendChild(topBtn);
window.addEventListener('scroll',function(){topBtn.classList.toggle('show',window.scrollY>600)},{passive:true});

// 상단 '✦ AI 분류' 버튼 (미분류 정리 프롬프트 즉시 복사)
if(classifyBtn){
classifyBtn.addEventListener('click',async function(){
var resp=await callBridge('LIST_UNCLASSIFIED',{});
if(!resp||!resp.ok||!resp.data){showNotice((resp&&resp.message)||'미분류 목록을 읽지 못했습니다',true);return}
var d=resp.data;
if(!d.total_count){showNotice('미분류 폴더가 비어 있습니다',false);return}
var lines=['RefClip 으로 모아 둔 미분류 래퍼런스 파일('+d.total_count+'건)을 시각적으로 확인해서 기존 폴더 체계에 맞게 분류·정리해 줘.','','## 미분류 목록'];
(d.items||[]).forEach(function(it,idx){
lines.push((idx+1)+'. ['+(it.platform==='pinterest'?'PIN':'X')+'/'+(it.kind==='video'?'영상':'이미지')+'] `'+it.full_path+'`'+(it.title?' — '+it.title:''));
});
lines.push('','## 기존 분류 구역');
(d.target_sections||[]).forEach(function(s){lines.push('- `'+s.dir+'` ('+s.item_count+'건)'+(s.note?' — '+s.note:''))});
lines.push('','## 규칙','1. 이미지(영상은 짝 .jpg 포스터)를 확인해 가장 알맞은 기존 폴더로 이동 (영어원문 쪽의 `x <작성자> <트윗ID>` / `pinterest <핀ID>` 식별자는 중복 방지용으로 유지, 영상과 포스터는 같은 줄기 이름으로 함께 이동, 덮어쓰기 금지).','2. 이동 후 `ids.tsv`·`hashes.tsv` 경로를 동기화하고 `'+(d.refgallery_bin||'refgallery')+' --root "'+(d.collection_root||'<collection_root>')+'"` 로 모아보기 HTML 을 갱신하고 이동 표를 보고해 줘.');
var text=lines.join('\n');
var ok=false;
try{var ta=document.createElement('textarea');ta.value=text;ta.style.cssText='position:fixed;left:-9999px';document.body.appendChild(ta);ta.select();ok=document.execCommand('copy');ta.remove()}catch(err){}
if(!ok&&navigator.clipboard&&navigator.clipboard.writeText){try{await navigator.clipboard.writeText(text);ok=true}catch(err){}}
showNotice(ok?'✦ 미분류 '+d.total_count+'건 AI 분류 프롬프트 복사 완료 — AI 채팅창에 Ctrl+V 하세요':'클립보드 복사 실패',!ok);
});
}
})();
"#;

const STYLE: &str = r#":root{--bg:#0e0e10;--surface:#151518;--card:#18181b;--fg:#f0f0f2;--dim:#8e8e98;--line:#26262b;--accent:#ffd45e;--side:252px;--hdr:58px}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--fg);font-family:"Malgun Gothic","맑은 고딕",system-ui,sans-serif;-webkit-font-smoothing:antialiased}
header{position:sticky;top:0;z-index:12;background:#0e0e10;border-bottom:1px solid var(--line)}
.bar{height:var(--hdr);padding:0 16px;display:flex;align-items:center;justify-content:space-between;gap:14px}
.bar-l{display:flex;align-items:center;gap:10px;min-width:0;flex-shrink:1}
.brand{min-width:0}
h1{margin:0;font-size:15px;font-weight:800;letter-spacing:-.2px;white-space:nowrap}
.sub{margin:1px 0 0;color:var(--dim);font-size:11px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;max-width:440px}
.hint{color:var(--accent)}
.iconbtn{width:32px;height:32px;border-radius:8px;border:1px solid var(--line);background:var(--surface);color:var(--fg);font-size:15px;cursor:pointer;display:inline-flex;align-items:center;justify-content:center;flex-shrink:0}
.iconbtn:hover{border-color:var(--accent);color:var(--accent)}
.bar-c{flex:1;max-width:420px;min-width:150px}
.search-wrap{position:relative;display:flex;align-items:center}
#rgSearch{width:100%;height:34px;border-radius:8px;border:1px solid var(--line);background:var(--surface);color:var(--fg);padding:0 66px 0 12px;font:inherit;font-size:12px;outline:none;transition:border-color .14s}
#rgSearch:focus{border-color:var(--accent);background:#1b1b20}
.search-meta{position:absolute;right:10px;font-size:11px;font-weight:700;color:var(--accent);pointer-events:none}
.bar-r{display:flex;align-items:center;gap:8px;flex-shrink:0}
.seg{display:inline-flex;background:var(--surface);border:1px solid var(--line);border-radius:8px;padding:2px;gap:2px}
.seg button{border:none;background:transparent;color:var(--dim);font:inherit;font-size:11px;font-weight:700;padding:4px 9px;border-radius:6px;cursor:pointer;white-space:nowrap}
.seg button:hover{color:var(--fg)}
.seg button.on{background:#27272e;color:var(--accent)}
.pillbtn{height:30px;padding:0 10px;border-radius:8px;border:1px solid var(--line);background:var(--surface);color:var(--fg);font:inherit;font-size:11px;font-weight:700;cursor:pointer;white-space:nowrap}
.pillbtn:hover,.pillbtn.on{border-color:var(--accent);color:var(--accent)}
.pillbtn.gold{background:rgba(255,212,94,.14);border-color:rgba(255,212,94,.55);color:var(--accent)}
.pillbtn.gold:hover{background:var(--accent);color:#121212}

nav{position:fixed;top:var(--hdr);left:0;height:calc(100vh - var(--hdr));width:var(--side);background:var(--surface);border-right:1px solid var(--line);display:flex;flex-direction:column;z-index:10;transition:transform .18s ease}
body.side-off nav{transform:translateX(-100%)}
.side-head{padding:11px 14px 8px;display:flex;align-items:center;justify-content:space-between;font-size:11px;font-weight:700;color:var(--dim);border-bottom:1px solid rgba(255,255,255,.04);flex-shrink:0}
.side-tip{font-size:10px;color:#6f6f79}
.side-all{margin:8px 10px 4px;padding:7px 10px;border-radius:8px;border:1px solid var(--line);background:var(--card);color:var(--fg);font:inherit;font-size:12px;font-weight:700;display:flex;align-items:center;justify-content:space-between;cursor:pointer;flex-shrink:0}
.side-all.on,.side-all:hover{border-color:var(--accent);color:var(--accent)}
.side-all b{font-variant-numeric:tabular-nums;font-size:11px;color:var(--accent)}
.side-list{flex:1;min-height:0;overflow-y:auto;padding:4px 10px 24px;display:flex;flex-direction:column;gap:2px;scrollbar-width:thin;scrollbar-color:#34343c transparent}
.side-div{font-size:10px;font-weight:800;letter-spacing:.4px;color:#6e6e78;padding:10px 8px 4px;text-transform:uppercase}
.side-div.gold{color:var(--accent)}
nav a{color:#c9c9d1;text-decoration:none;font-size:12px;border:1px solid transparent;border-radius:7px;padding:6px 9px;display:flex;align-items:center;justify-content:space-between;gap:8px;transition:background .1s,border-color .1s,color .1s}
nav a .nav-t{min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
nav a:hover{background:#202026;color:var(--fg)}
nav a.on{background:rgba(255,212,94,.12);border-color:rgba(255,212,94,.45);color:var(--accent)}
nav a.uncl{background:rgba(255,212,94,.06);border-color:rgba(255,212,94,.22);color:#f3e2a9}
nav a b{color:var(--dim);font-weight:600;font-size:11px;font-variant-numeric:tabular-nums;flex-shrink:0}
nav a.on b,nav a.uncl b{color:var(--accent)}
body.rg-dragging nav a{border-style:dashed;border-color:rgba(255,212,94,.25)}
nav a.drop-over{background:rgba(255,212,94,.24)!important;border:1px solid var(--accent)!important;color:#fff!important;transform:translateX(2px)}

main{margin-left:var(--side);padding:8px 24px 84px;transition:margin-left .18s ease}
body.side-off main{margin-left:0}
section{padding-top:24px}
section[hidden]{display:none}
h2{font-size:15px;font-weight:800;margin:0 0 4px;display:flex;align-items:center;gap:8px;border-left:3px solid var(--accent);padding-left:10px}
h2 .count{color:var(--dim);font-weight:500;font-size:12px}
.note{color:var(--dim);font-size:12px;margin:0 0 12px;padding-left:13px;line-height:1.5}
.empty{color:var(--dim);font-size:12px;padding-left:13px}
.rg-empty{margin:36px auto;max-width:520px;padding:26px 24px;border-radius:12px;border:1px dashed var(--line);background:var(--surface);text-align:center}
.rg-empty[hidden]{display:none}
.rg-empty p{margin:0 0 14px;font-size:13px;color:var(--dim)}
.rg-empty-acts{display:flex;justify-content:center;gap:8px;flex-wrap:wrap}
.rg-empty-acts button{height:32px;padding:0 13px;border-radius:8px;border:1px solid var(--line);background:#24242a;color:var(--fg);font:inherit;font-size:12px;font-weight:700;cursor:pointer}
.rg-empty-acts button:hover{border-color:var(--accent);color:var(--accent)}
.rg-empty-acts button.gold{background:var(--accent);border-color:var(--accent);color:#121212}
.boardlabel{color:#5e5e68;font-size:10px;font-weight:700;margin:16px 0 6px;letter-spacing:.8px}
body.filtering .boardlabel{display:none}
.board{display:grid;grid-template-columns:repeat(5,1fr);gap:14px}
body[data-cols="4"] .board{grid-template-columns:repeat(4,1fr)}
body[data-cols="6"] .board{grid-template-columns:repeat(6,1fr)}
figure{position:relative;margin:0;background:var(--card);border:1px solid var(--line);border-radius:10px;overflow:hidden;display:flex;flex-direction:column;cursor:copy;transition:border-color .14s,box-shadow .14s,transform .14s}
figure[hidden]{display:none}
figure:hover{border-color:#44444e;transform:translateY(-2px);box-shadow:0 10px 24px rgba(0,0,0,.35)}
figure.copied{border-color:var(--accent);box-shadow:0 0 0 2px var(--accent)}
figure.rg-sel{border-color:var(--accent);box-shadow:0 0 0 2px rgba(255,212,94,.45)}
figure.dragging{opacity:.45}
figure img,figure video{width:100%;height:220px;object-fit:contain;background:#0a0a0c;display:block}
body[data-cols="4"] figure img,body[data-cols="4"] figure video{height:255px}
body[data-cols="6"] figure img,body[data-cols="6"] figure video{height:185px}
.media{position:relative;display:block}
.badge{position:absolute;left:8px;top:8px;background:var(--accent);color:#121212;font-size:10px;font-weight:800;line-height:1;padding:3px 8px;border-radius:999px;pointer-events:none}
.rg-tools{position:absolute;top:8px;right:8px;display:flex;gap:5px;opacity:0;transition:opacity .12s;z-index:3}
figure:hover .rg-tools,figure.rg-sel .rg-tools{opacity:1}
.rg-act{width:26px;height:26px;border-radius:7px;border:1px solid rgba(255,255,255,.22);background:rgba(14,14,16,.86);color:#ececec;font-size:12px;font-weight:800;cursor:pointer;display:inline-flex;align-items:center;justify-content:center;backdrop-filter:blur(4px)}
.rg-act:hover{border-color:var(--accent);color:var(--accent)}
figure.rg-sel .rg-chk{background:var(--accent);border-color:var(--accent);color:#121212}
figcaption{padding:9px 10px 10px;display:flex;flex-direction:column;gap:2px;min-height:0}
.ko{font-size:12px;font-weight:600;line-height:1.35;color:var(--fg);word-break:break-word}
.en{font-size:11px;color:var(--dim);line-height:1.3;word-break:break-word}
.fn{font-size:10px;color:#62626c;line-height:1.25;word-break:break-all;margin-top:3px;font-family:Consolas,monospace}
body.compact .ko,body.compact .en{white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
body.compact .fn{display:none}

.toast{position:fixed;left:50%;bottom:22px;z-index:40;transform:translate(-50%,12px);max-width:min(92vw,960px);background:#1c1c20;color:var(--fg);border:1px solid var(--accent);border-radius:9px;padding:9px 14px;font-size:12px;line-height:1.45;display:flex;flex-direction:column;gap:2px;opacity:0;pointer-events:none;transition:opacity .15s,transform .15s;box-shadow:0 8px 24px rgba(0,0,0,.55)}
.toast.show{opacity:1;transform:translate(-50%,0)}
.toast.bad,.toast.stale{border-color:#ff6b6b;pointer-events:auto}
.toast b{font-weight:700;color:var(--accent)}
.toast.wait b{color:var(--dim)}
.toast.bad b,.toast.stale b{color:#ff8a8a}
.toast span{font-family:Consolas,monospace;font-size:11px;word-break:break-all;user-select:all;max-height:6.5em;overflow:auto}
.toast .x{display:none;align-self:flex-end;margin-top:4px;background:none;border:1px solid #555;border-radius:999px;color:var(--fg);font:inherit;font-size:11px;padding:2px 10px;cursor:pointer}
.toast.bad .x,.toast.stale .x{display:inline-block}

.rg-movebar{position:fixed;left:50%;bottom:22px;transform:translate(-50%,20px);z-index:22;background:rgba(20,20,24,.97);border:1px solid var(--accent);border-radius:11px;padding:8px 12px;display:flex;align-items:center;gap:8px;box-shadow:0 12px 32px rgba(0,0,0,.6);opacity:0;pointer-events:none;transition:opacity .15s,transform .15s;font-size:12px}
.rg-movebar.show{opacity:1;transform:translate(-50%,0);pointer-events:auto}
.rg-movebar select{height:30px;max-width:240px;background:#121215;color:var(--fg);border:1px solid var(--line);border-radius:6px;padding:0 8px;font:inherit;font-size:12px}
.rg-movebar button{height:30px;padding:0 11px;border-radius:7px;border:1px solid var(--line);background:#24242a;color:var(--fg);font:inherit;font-size:12px;font-weight:700;cursor:pointer}
.rg-movebar button.gold{background:var(--accent);border-color:var(--accent);color:#121212}

.rg-notice{position:fixed;right:20px;top:68px;z-index:42;background:#1a1a1f;border:1px solid var(--accent);border-radius:9px;padding:9px 13px;font-size:12px;color:var(--fg);display:flex;align-items:center;gap:10px;box-shadow:0 10px 28px rgba(0,0,0,.55);opacity:0;pointer-events:none;transform:translateY(-6px);transition:opacity .14s,transform .14s}
.rg-notice.show{opacity:1;pointer-events:auto;transform:translateY(0)}
.rg-notice.err{border-color:#ff6b6b;color:#ff9a9a}
.rg-notice button{border:1px solid var(--accent);background:rgba(255,212,94,.16);color:var(--accent);border-radius:6px;padding:3px 9px;font:inherit;font-size:11px;font-weight:700;cursor:pointer}

.rg-lb{position:fixed;inset:0;z-index:30;display:flex;align-items:center;justify-content:center}
.rg-lb[hidden]{display:none}
.rg-lb-bg{position:absolute;inset:0;background:rgba(8,8,10,.88);backdrop-filter:blur(6px)}
.rg-lb-box{position:relative;z-index:1;width:min(92vw,1180px);height:min(90vh,860px);background:#141417;border:1px solid var(--line);border-radius:14px;display:flex;flex-direction:column;overflow:hidden;box-shadow:0 24px 60px rgba(0,0,0,.75)}
.rg-lb-x{position:absolute;top:12px;right:12px;z-index:3;width:34px;height:34px;border-radius:50%;border:1px solid var(--line);background:rgba(18,18,22,.9);color:var(--fg);font-size:20px;cursor:pointer}
.rg-lb-x:hover{border-color:var(--accent);color:var(--accent)}
.rg-lb-nav{position:absolute;top:50%;transform:translateY(-50%);z-index:3;width:40px;height:56px;border-radius:10px;border:1px solid var(--line);background:rgba(18,18,22,.82);color:var(--fg);font-size:26px;cursor:pointer}
.rg-lb-nav.prev{left:12px}.rg-lb-nav.next{right:12px}
.rg-lb-nav:hover{border-color:var(--accent);color:var(--accent)}
.rg-lb-stage{flex:1;min-height:0;display:flex;align-items:center;justify-content:center;padding:18px 60px;background:#09090b}
.rg-lb-stage img,.rg-lb-stage video{max-width:100%;max-height:100%;object-fit:contain;border-radius:6px}
.rg-lb-foot{padding:12px 16px;border-top:1px solid var(--line);display:flex;align-items:center;justify-content:space-between;gap:12px;flex-wrap:wrap}
.rg-lb-info{min-width:0;display:flex;flex-direction:column;gap:2px}
.rg-lb-title-row{display:flex;align-items:center;gap:8px}
.rg-lb-info b{font-size:13px;color:var(--fg)}
.rg-lb-idx{font-style:normal;font-size:11px;font-weight:700;color:var(--accent);background:rgba(255,212,94,.12);padding:1px 7px;border-radius:999px;font-variant-numeric:tabular-nums}
.rg-lb-info span{font-size:11px;color:var(--dim);font-family:Consolas,monospace;word-break:break-all}
.rg-topbtn{position:fixed;right:22px;bottom:24px;z-index:18;width:38px;height:38px;border-radius:10px;border:1px solid var(--line);background:rgba(24,24,28,.92);color:var(--fg);font-size:16px;font-weight:800;cursor:pointer;display:inline-flex;align-items:center;justify-content:center;box-shadow:0 8px 22px rgba(0,0,0,.5);opacity:0;pointer-events:none;transform:translateY(10px);transition:opacity .15s,transform .15s,border-color .12s}
.rg-topbtn.show{opacity:1;pointer-events:auto;transform:translateY(0)}
.rg-topbtn:hover{border-color:var(--accent);color:var(--accent)}
.rg-lb-acts{display:flex;align-items:center;gap:7px;flex-wrap:wrap}
.rg-lb-acts select,.rg-lb-acts button,.rg-lb-acts a{height:30px;padding:0 10px;border-radius:7px;border:1px solid var(--line);background:#202026;color:var(--fg);font:inherit;font-size:12px;font-weight:700;text-decoration:none;display:inline-flex;align-items:center;cursor:pointer}
.rg-lb-acts button:hover,.rg-lb-acts a:hover{border-color:var(--accent);color:var(--accent)}

@media (max-width:1180px){.sub{display:none}.board{grid-template-columns:repeat(3,1fr)!important}}
@media (max-width:900px){nav{transform:translateX(-100%)}body.side-off nav{transform:translateX(0)}main{margin-left:0}.bar-c{max-width:220px}#rgColSeg{display:none}}
@media (max-width:600px){.board{grid-template-columns:repeat(2,1fr)!important}#rgFilterSeg,#rgCapToggle,.brand{display:none}}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct FakeFs(HashMap<String, Vec<String>>);

    impl FileSource for FakeFs {
        fn list_media(&self, rel: &str) -> Result<Vec<String>, GalleryError> {
            Ok(self.0.get(rel).cloned().unwrap_or_default())
        }
    }

    struct BrokenFs;

    impl FileSource for BrokenFs {
        fn list_media(&self, rel: &str) -> Result<Vec<String>, GalleryError> {
            Err(GalleryError::Read {
                path: rel.to_string(),
                reason: "접근 거부".to_string(),
            })
        }
    }

    #[test]
    fn 이름을_한글과_영어로_쪼갠다() {
        let (ko, en) = split_name("모토로라_연차보고서_1967-Motorola annual report, 1967.jpg");
        assert_eq!(ko, "모토로라 연차보고서 1967");
        assert_eq!(en, "Motorola annual report, 1967");
    }

    #[test]
    fn 하이픈이_없으면_전부_한글쪽이다() {
        let (ko, en) = split_name("표지_모음.png");
        assert_eq!(ko, "표지 모음");
        assert_eq!(en, "");
    }

    #[test]
    fn 영어쪽에_하이픈이_더_있어도_첫번째에서만_가른다() {
        let (ko, en) = split_name("웹_사이트-Co-op Design 2026.webp");
        assert_eq!(ko, "웹 사이트");
        assert_eq!(en, "Co-op Design 2026");
    }

    #[test]
    fn 확장자가_없어도_된다() {
        let (ko, en) = split_name("빈티지-Vintage");
        assert_eq!(ko, "빈티지");
        assert_eq!(en, "Vintage");
    }

    #[test]
    fn 점으로_시작하는_이름은_확장자로_보지_않는다() {
        let (ko, _) = split_name(".gitkeep");
        assert_eq!(ko, ".gitkeep");
    }

    #[test]
    fn 이미지_확장자만_고른다() {
        assert!(is_image("a.JPG"));
        assert!(is_image("b.webp"));
        assert!(!is_image("c.md"));
        assert!(!is_image("d"));
    }

    #[test]
    fn 한글과_공백은_퍼센트로_바뀐다() {
        assert_eq!(encode_path("a b.jpg"), "a%20b.jpg");
        assert_eq!(encode_path("04/가.jpg"), "04/%EA%B0%80.jpg");
        assert_eq!(encode_path("x-y_z.~/q"), "x-y_z.~/q");
    }

    #[test]
    fn html_특수문자를_막는다() {
        assert_eq!(escape_html("a<b>&\"'"), "a&lt;b&gt;&amp;&quot;&#39;");
    }

    #[test]
    fn 판은_스물다섯칸씩_끊는다() {
        let items: Vec<Item> = (0..55)
            .map(|i| make_item("d", &format!("{i:02}_가-A.jpg")))
            .collect();
        let b = boards(&items);
        assert_eq!(b.len(), 3);
        assert_eq!(b[0].len(), 25);
        assert_eq!(b[2].len(), 5);
    }

    #[test]
    fn 빈_목록은_판이_없다() {
        assert!(boards(&[]).is_empty());
    }

    #[test]
    fn 구역이_없으면_오류다() {
        let fs = FakeFs(HashMap::new());
        assert_eq!(collect(&fs, &[]).unwrap_err(), GalleryError::NoSections);
    }

    #[test]
    fn 폴더_읽기_실패는_오류로_올라온다() {
        let specs = vec![SectionSpec {
            title: "ㄱ".into(),
            dir: "없는 폴더".into(),
            note: String::new(),
        }];
        let err = collect(&BrokenFs, &specs).unwrap_err();
        assert!(matches!(err, GalleryError::Read { .. }));
    }

    #[test]
    fn 빈_폴더도_구역으로_남는다() {
        let fs = FakeFs(HashMap::from([("빈".to_string(), vec![])]));
        let specs = vec![SectionSpec {
            title: "빈 구역".into(),
            dir: "빈".into(),
            note: String::new(),
        }];
        let g = collect(&fs, &specs).expect("빈 폴더도 성공해야 한다");
        assert_eq!(g.total(), 0);
        let html = build_html(&g, "제목", "2026-11-12");
        assert!(html.contains("아직 없음"));
    }

    #[test]
    fn 이미지가_아닌_파일은_걸러진다() {
        let fs = FakeFs(HashMap::from([(
            "d".to_string(),
            vec!["b-B.jpg".into(), "메모.md".into(), "a-A.png".into()],
        )]));
        let specs = vec![SectionSpec {
            title: "ㄱ".into(),
            dir: "d".into(),
            note: String::new(),
        }];
        let g = collect(&fs, &specs).expect("성공해야 한다");
        assert_eq!(g.sections[0].items.len(), 2);
        assert_eq!(g.sections[0].items[0].file_name, "a-A.png");
    }

    #[test]
    fn html에_칸마다_파일이름이_들어간다() {
        let fs = FakeFs(HashMap::from([(
            "04".to_string(),
            vec!["모토로라_1967-Motorola 1967.jpg".into()],
        )]));
        let specs = vec![SectionSpec {
            title: "X 글".into(),
            dir: "04".into(),
            note: "메모".into(),
        }];
        let g = collect(&fs, &specs).expect("성공해야 한다");
        let html = build_html(&g, "래퍼런스 모음", "2026-11-12");
        assert!(html.contains("모토로라 1967"));
        assert!(html.contains("Motorola 1967"));
        assert!(html.contains("모토로라_1967-Motorola 1967.jpg"));
        assert!(html.contains("04/%EB%AA%A8"));
        assert!(html.contains("grid-template-columns:repeat(5,1fr)"));
        assert!(html.contains("loading=\"lazy\""));
    }

    #[test]
    fn 따옴표가_든_이름도_깨지지_않는다() {
        let fs = FakeFs(HashMap::from([(
            "d".to_string(),
            vec!["인용-He said \"hi\" & <b>.jpg".into()],
        )]));
        let specs = vec![SectionSpec {
            title: "ㄱ".into(),
            dir: "d".into(),
            note: String::new(),
        }];
        let g = collect(&fs, &specs).expect("성공해야 한다");
        let html = build_html(&g, "t", "d");
        assert!(html.contains("&quot;hi&quot;"));
        assert!(html.contains("&lt;b&gt;"));
        assert!(!html.contains("<b>.jpg"));
    }

    #[test]
    fn 앵커는_영숫자가_아니면_바꾼다() {
        assert_eq!(anchor_id(2, "X 글 대표"), "s2-X-글-대표");
    }

    fn one_dir(files: &[&str]) -> Gallery {
        let fs = FakeFs(HashMap::from([(
            "d".to_string(),
            files.iter().map(|s| s.to_string()).collect(),
        )]));
        let specs = vec![SectionSpec {
            title: "ㄱ".into(),
            dir: "d".into(),
            note: String::new(),
        }];
        collect(&fs, &specs).expect("성공해야 한다")
    }

    #[test]
    fn 영상_확장자는_대소문자를_가리지_않는다() {
        assert!(is_video("a.mp4"));
        assert!(is_video("A.MP4"));
        assert!(is_video("b.WebM"));
        assert!(is_video("c.m4v"));
        assert!(!is_video("d.mov"));
        assert!(!is_video("e.jpg"));
        assert!(is_media("e.jpg") && is_media("a.mp4") && !is_media("x.md"));
    }

    #[test]
    fn 영상과_같은_줄기_이미지는_칸_하나다() {
        let g = one_dir(&["a.mp4", "a.jpg", "b.jpg"]);
        let items = &g.sections[0].items;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].file_name, "a.mp4");
        assert_eq!(
            items[0].media,
            Media::Video {
                poster: Some("d/a.jpg".to_string())
            }
        );
        assert_eq!(items[1].file_name, "b.jpg");
        assert_eq!(items[1].media, Media::Image);
    }

    #[test]
    fn 포스터_없는_영상도_칸이_된다() {
        let g = one_dir(&["x-X.mp4"]);
        assert_eq!(g.total(), 1);
        assert_eq!(g.sections[0].items[0].media, Media::Video { poster: None });
        let html = build_html(&g, "t", "d");
        assert!(html.contains("preload=\"metadata\""));
        assert!(!html.contains("poster="));
        assert!(html.contains("<video "));
    }

    #[test]
    fn 같은_줄기_이미지가_여럿이면_순서대로_하나만_포스터다() {
        let g = one_dir(&["d.mp4", "d.png", "d.jpg"]);
        let items = &g.sections[0].items;
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0].media,
            Media::Video {
                poster: Some("d/d.jpg".to_string())
            }
        );
        assert_eq!(items[1].file_name, "d.png");
        assert_eq!(items[1].media, Media::Image);
    }

    #[test]
    fn 대문자_확장자도_짝이_된다() {
        let g = one_dir(&["E.MP4", "E.JPG"]);
        assert_eq!(g.total(), 1);
        assert_eq!(
            g.sections[0].items[0].media,
            Media::Video {
                poster: Some("d/E.JPG".to_string())
            }
        );
    }

    #[test]
    fn 줄기가_다르면_짝이_아니다() {
        let g = one_dir(&["f.mp4", "f_2.jpg"]);
        assert_eq!(g.total(), 2);
        assert_eq!(g.sections[0].items[0].media, Media::Video { poster: None });
        let g2 = one_dir(&["g.mp4", "G.jpg"]);
        assert_eq!(g2.total(), 2, "줄기는 대소문자까지 같아야 한다");
    }

    #[test]
    fn 합계와_영상_수를_센다() {
        let g = one_dir(&["a.mp4", "a.jpg", "b.jpg", "c.webm"]);
        assert_eq!(g.total(), 3);
        assert_eq!(g.video_count(), 2);
        let html = build_html(&g, "t", "d");
        assert!(html.contains("모두 3장 · 영상 2개 · 한 판은 5×5"), "{html}");
        assert!(html.contains("3장 · 영상 2</span>"));
    }

    #[test]
    fn 영상_칸은_미리보기만_하고_원본_링크는_새창_링크로_남는다() {
        // 칸 안에 재생 단추를 두면 「마우스를 내리면 멈춤」과 부딪힌다(직접 누른 영상도 멈춤).
        // 그래서 칸은 소리 없는 미리보기만 한다. 2026-11-24부터 그냥 누르면 경로 복사이고,
        // 이 새 창 링크는 Ctrl·가운데 단추로 원본을 열 때 쓰인다.
        let g = one_dir(&["가-A.mp4", "가-A.jpg"]);
        let html = build_html(&g, "t", "d");
        let start = html
            .find("<figure class=\"vid\">")
            .expect("영상 칸이 있어야 한다");
        let end = start + html[start..].find("</figure>").expect("닫혀야 한다");
        let cell = &html[start..end];
        assert!(
            cell.contains("<a class=\"media\" href=\"d/%EA%B0%80-A.mp4\" target=\"_blank\" rel=\"noreferrer\">"),
            "{cell}"
        );
        assert!(cell.contains("<video muted loop playsinline preload=\"none\""));
        assert!(!cell.contains("controls"), "{cell}");
        assert!(!cell.contains("class=\"open\""), "{cell}");
        assert!(cell.contains("poster=\"d/%EA%B0%80-A.jpg\""));
        assert!(cell.contains("<span class=\"badge\">영상</span>"));
        assert!(cell.contains("<span class=\"fn\">가-A.mp4</span>"));
    }

    #[test]
    fn 스크립트는_늘_하나고_영상이_있을_때만_미리보기가_붙는다() {
        // 2026-11-24부터 칸 누르기 = 경로 복사라서 그림만 있는 모아보기도 스크립트가 있다.
        let none = build_html(&one_dir(&["a.jpg"]), "t", "d");
        assert_eq!(none.matches("<script").count(), 1);
        assert!(none.contains("clipboard"));
        assert!(
            !none.contains("mouseover"),
            "영상이 없으면 미리보기 재생 코드는 없다"
        );
        assert!(!none.contains("모두 1장 · 영상"));
        let some = build_html(&one_dir(&["a.mp4"]), "t", "d");
        assert_eq!(some.matches("<script").count(), 1);
        assert!(some.contains("clipboard"));
        assert!(some.contains("mouseover") && some.contains("mouseout"));
        assert!(some.find("<script") > some.find("</main>"));
    }

    #[test]
    fn 뿌리를_주면_body에_한번만_들어간다() {
        let g = one_dir(&["가-A.jpg", "나-B.mp4", "나-B.jpg"]);
        let html = build_html_with_root(&g, "t", "d", r"D:\래퍼런스 모음");
        assert!(html.contains("<body data-root=\"D:\\래퍼런스 모음\">\n<header>"));
        assert_eq!(html.matches("data-root=").count(), 1, "칸마다 넣지 않는다");
        assert_eq!(html.matches("<body").count(), 1);
    }

    #[test]
    fn 뿌리가_없으면_body에_속성이_없다() {
        let html = build_html(&one_dir(&["a.jpg"]), "t", "d");
        assert!(html.contains("</head>\n<body>\n<header>"));
        assert!(!html.contains("<body data-root"));
    }

    #[test]
    fn 뿌리의_특수문자는_막는다() {
        let html = build_html_with_root(&one_dir(&["a.jpg"]), "t", "d", r#"C:\a "b" & <c>"#);
        assert!(html.contains("data-root=\"C:\\a &quot;b&quot; &amp; &lt;c&gt;\""));
    }

    #[test]
    fn 뿌리를_줘도_칸_꼴은_그대로다() {
        let g = one_dir(&["b.jpg", "가-A.mp4", "가-A.jpg"]);
        let plain = build_html(&g, "t", "d");
        let rooted = build_html_with_root(&g, "t", "d", r"D:\모음");
        let cells = |h: &str| -> String {
            let s = h.find("<main>").expect("main");
            let e = h.find("</main>").expect("/main");
            h[s..e].to_string()
        };
        assert_eq!(cells(&plain), cells(&rooted));
    }

    #[test]
    fn 머리말에_쓰는_법이_있다() {
        let html = build_html(&one_dir(&["a.jpg"]), "t", "d");
        assert!(
            html.contains("한 판은 5×5 · <span class=\"hint\">칸을 누르면 파일 경로가 복사돼요")
        );
        assert!(html.contains("Ctrl+누르기·가운데 단추는 원본 열기"));
    }

    #[test]
    fn 복사_스크립트는_href_속성에서_경로를_만든다() {
        let html = build_html(&one_dir(&["a.jpg"]), "t", "d");
        // a.href(주소 전체) 말고 속성 값(상대 경로)을 읽어야 디스크 경로가 된다.
        assert!(html.contains("a.getAttribute('href')"));
        assert!(!html.contains("a.href"));
        assert!(!html.contains(".href,"), "원본 열기도 속성 값을 쓴다");
        assert!(html.contains("decodeURIComponent"));
        assert!(html.contains("navigator.clipboard"));
        assert!(html.contains("execCommand('copy')"));
        assert!(html.contains("e.ctrlKey") && html.contains("e.button!==0"));
        assert!(html.contains("e.preventDefault()"));
    }

    #[test]
    fn 바로_복사가_비동기_복사보다_먼저다() {
        // 검수(2026-11-24) 1번: 비동기 복사를 먼저 하면 늦게 끝난 앞 요청이 마지막 칸을 덮었다.
        // 누르기 처리 안의 동기 복사를 먼저 하고, 그게 안 될 때만 비동기 복사를 쓴다.
        let html = build_html(&one_dir(&["a.jpg"]), "t", "d");
        let sync = html.find("if(copyNow(text))").expect("동기 복사 시도");
        let asy = html.find("cb.writeText(text)").expect("비동기 복사 시도");
        assert!(sync < asy);
        assert!(html.contains("if(my===gen)"), "늦게 끝난 앞 요청은 버린다");
        assert!(html.contains("finally{"), "임시 글상자는 예외에도 뗀다");
        assert!(
            html.contains("active.focus({preventScroll:true})"),
            "포커스를 되돌린다"
        );
    }

    #[test]
    fn 성공_알림은_누르기를_통과시키고_실패_알림만_잡는다() {
        // 검수 4번: 성공 알림이 밑 칸 누르기를 삼켰다.
        let html = build_html(&one_dir(&["a.jpg"]), "t", "d");
        assert!(html.contains(".toast.show{opacity:1;transform:translate(-50%,0)}"));
        assert!(html.contains(".toast.bad,.toast.stale{border-color:#ff6b6b;pointer-events:auto}"));
        assert!(html.contains("if(state==='ok'){timer=setTimeout(hide,2600)}"));
    }

    #[test]
    fn 설명_글에서도_ctrl과_가운데_단추로_원본을_연다() {
        // 검수 5번: 설명 글은 링크가 아니라서 Ctrl·가운데 단추로 눌러도 아무 일이 없었다.
        let html = build_html(&one_dir(&["a.jpg"]), "t", "d");
        assert!(html.contains(
            "if(e.ctrlKey||e.metaKey){if(!c.inLink){e.preventDefault();openOriginal(c.a)}return}"
        ));
        assert!(html.contains("document.addEventListener('auxclick'"));
    }

    #[test]
    fn 기존_이미지_칸은_그대로다() {
        let html = build_html(&one_dir(&["b.jpg"]), "t", "d");
        assert!(html.contains(
            "<figure><a href=\"d/b.jpg\" target=\"_blank\" rel=\"noreferrer\"><img loading=\"lazy\" decoding=\"async\" src=\"d/b.jpg\""
        ));
    }
}
