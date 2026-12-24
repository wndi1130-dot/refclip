//! 원자적 저장 파이프라인:
//! 1. 3중 중복 검사 (기존 `D:\래퍼런스 원본` 의 모든 `ids.tsv` + `21_핀터레스트_발견` 파일명 핀ID + `refclip/hashes.tsv` SHA-256)
//! 2. 파일 락 (`.refclip.lock`) 으로 동시 저장 경합 방지
//! 3. `D:\래퍼런스 원본\refclip\<platform>\<YYYY-MM>\<key>\` 에 원본 + `meta.json` 영구 보관
//! 4. `D:\래퍼런스 모음\<구역>\` 에 `한글-영어원문` 규칙으로 덮어쓰기 금지(`create_new`) 복사 (영상은 포스터 `.jpg` 짝맞춤)
//! 5. `refgallery.exe` 로 `00_모아보기.html` 자동 갱신

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::config::{now_kst_date_and_iso, Config};
use crate::gallery::{canonical_collection_root, list_sections, rebuild_html, resolve_section_dir};
use crate::media::{extract_video_poster, remux_hls_to_mp4_safe, sniff_file, FileFormat};
use crate::naming::{build_ko_en, choose_unique_stem, clean_segment, is_safe_path_segment};
use crate::net::{
    fetch_with_retry, url_allowed, BudgetedHttpFetcher, BudgetedWriter, FetchKind, HttpFetcher,
    TransferBudget,
};
use crate::pin_resolver::{extract_pin_id, resolve_pinterest_post};
use crate::protocol::{IncomingMedia, RecentEntry};
use crate::x_resolver::{extract_tweet_id, resolve_x_post};

const LOCK_TIMEOUT_MS: u64 = 15_000;
const STALE_LOCK_SECS: u64 = 120;
const STALE_STAGING_SECS: u64 = 3_600;

/// 저장 요청 1건에 대한 리소스 상한(악성·폭주 요청 방어).
/// - 요청당 미디어 항목 수 상한
pub const MAX_MEDIA_ITEMS_PER_REQUEST: usize = 24;
/// - 항목당 폴백 URL 후보 수 상한
pub const MAX_FALLBACK_URLS_PER_ITEM: usize = 8;
/// - 요청당 누적 다운로드 바이트 상한 (1 GiB)
pub const MAX_TOTAL_BYTES_PER_REQUEST: u64 = 1024 * 1024 * 1024;
/// - 항목당 다운로드 바이트 상한 (net.rs MEDIA_MAX_BYTES 와 동일)
const MAX_BYTES_PER_ITEM: u64 = crate::net::MEDIA_MAX_BYTES;

/// 프로세스 내 인덱스(`ids.tsv`/`hashes.tsv`) 읽기-쓰기 경합 방지 락.
/// 락 순서 불변조건: 항상 `LockGuard` 획득 후에만 write 락을 잡으며, 반대 방향 중첩은 금지한다.
static INDEX_RWLOCK: OnceLock<RwLock<()>> = OnceLock::new();
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn index_lock() -> &'static RwLock<()> {
    INDEX_RWLOCK.get_or_init(|| RwLock::new(()))
}

/// 이전 비정상 종료로 남은 1시간 이상 된 `.staging/*` 잔여 폴더를 안전하게 정리한다.
pub fn cleanup_stale_staging(cfg: &Config) -> usize {
    cleanup_stale_staging_with_age(&cfg.archive_dir.join(".staging"), STALE_STAGING_SECS)
}

pub fn cleanup_stale_staging_with_age(staging_root: &Path, max_age_secs: u64) -> usize {
    let Ok(entries) = fs::read_dir(staging_root) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let stale = modified
            .elapsed()
            .map(|d| d >= Duration::from_secs(max_age_secs))
            .unwrap_or(false);
        if !stale {
            continue;
        }
        let ok = if meta.is_dir() {
            fs::remove_dir_all(&path).is_ok()
        } else {
            fs::remove_file(&path).is_ok()
        };
        if ok {
            removed += 1;
        }
    }
    removed
}

/// RAII 파일 락 (원자적 `create_new`, 스탈 락 자동 회수).
struct LockGuard {
    path: PathBuf,
}

impl LockGuard {
    fn acquire(dir: &Path) -> Result<Self, String> {
        fs::create_dir_all(dir)
            .map_err(|e| format!("아카이브 폴더 생성 실패 {}: {e}", dir.display()))?;
        let path = dir.join(".refclip.lock");
        let start = SystemTime::now();
        loop {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut f) => {
                    let _ = writeln!(f, "pid={}", std::process::id());
                    return Ok(Self { path });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    if let Ok(meta) = fs::metadata(&path) {
                        if let Ok(modified) = meta.modified() {
                            if modified
                                .elapsed()
                                .map(|d| d > Duration::from_secs(STALE_LOCK_SECS))
                                .unwrap_or(false)
                            {
                                let _ = fs::remove_file(&path);
                                continue;
                            }
                        }
                    }
                    if start
                        .elapsed()
                        .map(|d| d > Duration::from_millis(LOCK_TIMEOUT_MS))
                        .unwrap_or(true)
                    {
                        return Err(
                            "다른 저장 작업이 오래 진행 중입니다(.refclip.lock 대기 초과)".into(),
                        );
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => return Err(format!("락 파일 생성 실패: {e}")),
            }
        }
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// 15~20자리 X 트윗 ID 숫자 덩어리를 모두 뽑는다(`xref-rs` 와 동일 규칙).
fn digit_runs_15_20(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in text.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_digit() {
            cur.push(c);
        } else {
            if (15..=20).contains(&cur.len()) {
                out.push(std::mem::take(&mut cur));
            }
            cur.clear();
        }
    }
    out
}

/// 파일명에서 `pinterest <숫자ID>` 패턴을 뽑는다.
fn extract_pin_id_from_filename(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    let pos = lower.find("pinterest ")?;
    let after = &name[pos + "pinterest ".len()..];
    let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    if (6..=24).contains(&digits.len()) {
        Some(digits)
    } else {
        None
    }
}

/// 기존 아카이브·모음 전체를 읽어 중복 체크 인덱스를 만든다.
/// 각 ID/해시는 실제 존재하는 파일 경로(또는 출처)와 함께 기록하여
/// 사용자가 모음에서 직접 지운 파일이 거짓 중복으로 남지 않도록 한다.
#[derive(Debug, Default)]
pub struct SavedIndex {
    pub x_ids: HashMap<String, String>,
    pub pin_ids: HashMap<String, String>,
    pub hashes: HashMap<String, String>,
    pub recent: Vec<RecentEntry>,
}

impl SavedIndex {
    pub fn load(cfg: &Config) -> Self {
        let _read_guard = index_lock().read().unwrap_or_else(|e| e.into_inner());
        let mut idx = Self::default();

        // 1. `D:\래퍼런스 원본\refclip\ids.tsv`
        let refclip_ids = cfg.archive_dir.join("ids.tsv");
        if let Ok(text) = fs::read_to_string(&refclip_ids) {
            for line in text.lines() {
                let line = line.trim_end_matches('\r');
                if line.trim().is_empty() || line.starts_with('#') {
                    continue;
                }
                let cols: Vec<&str> = line.split('\t').collect();
                if cols.len() >= 2 {
                    let platform = cols[0].trim();
                    let sid = cols[1].trim();
                    let col_path = cols.get(6).map(|s| s.trim()).unwrap_or("");
                    // 기록된 모음 파일 경로가 있을 때는 실제 파일이 남아 있을 때만 중복으로 인정
                    let alive = col_path.is_empty() || Path::new(col_path).is_file();
                    let label = if !col_path.is_empty() {
                        short_collection_label(cfg, col_path)
                    } else if let Some(sec) = cols.get(3).filter(|s| !s.trim().is_empty()) {
                        sec.trim().to_string()
                    } else {
                        "refclip 기록".to_string()
                    };
                    if alive {
                        match platform {
                            "x" if !sid.is_empty() => {
                                idx.x_ids.insert(sid.to_string(), label);
                            }
                            "pinterest" if !sid.is_empty() => {
                                idx.pin_ids.insert(sid.to_string(), label);
                            }
                            _ => {}
                        }
                    }
                    if cols.len() >= 7 && alive {
                        idx.recent.push(RecentEntry {
                            platform: platform.to_string(),
                            source_id: sid.to_string(),
                            author: cols[2].to_string(),
                            section: cols[3].to_string(),
                            section_anchor: String::new(),
                            saved_at: cols[4].to_string(),
                            file_name: cols[5].to_string(),
                            collection_path: cols[6].to_string(),
                        });
                    }
                }
            }
        }

        // 2. `D:\래퍼런스 원본` 아래 기존 `ids.tsv` 들(depth 1~2) — 기존 xref 수집분과 중복 방지
        if cfg.originals_root.is_dir() {
            scan_legacy_x_ids(&cfg.originals_root, &cfg.archive_dir, 0, &mut idx.x_ids);
        }

        // 3. 실제 `D:\래퍼런스 모음` 폴더 내 파일명 스캔 (이동된 파일·기존 수집분 모두 정확 반영)
        scan_collection_source_ids(cfg, &mut idx.x_ids, &mut idx.pin_ids);

        // 4. `D:\래퍼런스 원본\refclip\hashes.tsv` (실제 남아 있는 파일만 유지)
        if let Ok(text) = fs::read_to_string(cfg.archive_dir.join("hashes.tsv")) {
            for line in text.lines() {
                let line = line.trim_end_matches('\r');
                if line.trim().is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((hash, path)) = line.split_once('\t') {
                    let p = path.trim();
                    if p.is_empty() || Path::new(p).is_file() {
                        idx.hashes
                            .insert(hash.trim().to_string(), short_collection_label(cfg, p));
                    }
                }
            }
        }

        idx
    }

    pub fn has_source_id(&self, platform: &str, id: &str) -> bool {
        self.find_source_id(platform, id).is_some()
    }

    pub fn find_source_id(&self, platform: &str, id: &str) -> Option<&str> {
        if id.is_empty() {
            return None;
        }
        match platform {
            "pinterest" => self.pin_ids.get(id).map(String::as_str),
            _ => self.x_ids.get(id).map(String::as_str),
        }
    }

    pub fn total_saved_sources(&self) -> usize {
        self.x_ids.len() + self.pin_ids.len()
    }
}

fn short_collection_label(cfg: &Config, raw_path: &str) -> String {
    let p = Path::new(raw_path);
    if let Ok(rel) = p.strip_prefix(&cfg.collection_root) {
        return rel.to_string_lossy().into_owned();
    }
    raw_path.to_string()
}

fn scan_collection_source_ids(
    cfg: &Config,
    x_ids: &mut HashMap<String, String>,
    pin_ids: &mut HashMap<String, String>,
) {
    let Ok(secs) = list_sections(cfg) else {
        return;
    };
    for sec in secs {
        let dir = cfg
            .collection_root
            .join(sec.dir.replace('/', std::path::MAIN_SEPARATOR_STR));
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if !matches!(entry.file_type(), Ok(t) if t.is_file()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let label = format!("{}\\{name}", sec.dir.replace('/', "\\"));
            if let Some(pid) = extract_pin_id_from_filename(&name) {
                pin_ids.entry(pid).or_insert_with(|| label.clone());
            } else if sec.dir.contains("X") || name.to_ascii_lowercase().contains("-x ") {
                for xid in digit_runs_15_20(&name) {
                    x_ids.entry(xid).or_insert_with(|| label.clone());
                }
            }
        }
    }
}

fn scan_legacy_x_ids(dir: &Path, skip_dir: &Path, depth: usize, out: &mut HashMap<String, String>) {
    if depth > 2 || dir == skip_dir {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() && entry.file_name().eq_ignore_ascii_case("ids.tsv") {
            let folder_label = path
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| format!("기존 아카이브({})", n.to_string_lossy()))
                .unwrap_or_else(|| "기존 아카이브".to_string());
            if let Ok(text) = fs::read_to_string(&path) {
                for id in digit_runs_15_20(&text) {
                    out.entry(id).or_insert_with(|| folder_label.clone());
                }
            }
        } else if ft.is_dir() && depth < 2 && path != skip_dir {
            scan_legacy_x_ids(&path, skip_dir, depth + 1, out);
        }
    }
}

pub struct SaveRequest {
    pub platform: String,
    pub source_url: String,
    pub source_id: String,
    pub author: String,
    pub title: String,
    pub ko_name: Option<String>,
    pub en_name: Option<String>,
    pub section: Option<String>,
    pub force: bool,
    pub rebuild_html: bool,
    pub media: Vec<IncomingMedia>,
}

#[derive(Debug, Serialize)]
pub struct SaveResult {
    pub status: String,
    pub platform: String,
    pub source_id: String,
    pub section: String,
    pub section_anchor: String,
    pub files: Vec<String>,
    pub originals: Vec<String>,
    pub image_count: usize,
    pub video_count: usize,
    pub gallery_rebuilt: bool,
    pub gallery_summary: Option<String>,
    pub duplicate_reason: Option<String>,
    pub message: String,
}

struct StagedAsset {
    primary_tmp: PathBuf,
    primary_format: FileFormat,
    poster_tmp: Option<PathBuf>,
    poster_format: Option<FileFormat>,
    sha256: String,
    source_media_url: String,
}

#[derive(Serialize)]
struct ArchiveMeta {
    platform: String,
    source_id: String,
    source_url: String,
    author: String,
    title: String,
    section: String,
    saved_at: String,
    collection_files: Vec<String>,
    original_files: Vec<String>,
    sha256_list: Vec<String>,
    media_urls: Vec<String>,
    raw_api: Option<serde_json::Value>,
}

/// 원클릭 저장 메인 파이프라인.
pub fn save_item(
    cfg: &Config,
    client: &dyn HttpFetcher,
    req: SaveRequest,
) -> Result<SaveResult, String> {
    let platform = match req.platform.trim().to_ascii_lowercase().as_str() {
        "x" | "twitter" => "x".to_string(),
        "pinterest" | "pin" => "pinterest".to_string(),
        other => return Err(format!("지원하지 않는 플랫폼: {other}")),
    };

    // 요청 상한 검증: 네트워크/디스크 작업 전에 폭주 요청을 즉시 거부한다.
    validate_request_caps(&req)?;

    // P1-R2-02: 메타데이터 해석(X/Pinterest)부터 미디어·HLS·폴백 재시도까지 요청 전체를
    // 단일 공유 전송 예산(1 GiB)으로 묶는다.
    let request_budget = Arc::new(TransferBudget::new(MAX_TOTAL_BYTES_PER_REQUEST));
    let budgeted_client = BudgetedHttpFetcher::new(client, Arc::clone(&request_budget));
    let client: &dyn HttpFetcher = &budgeted_client;

    let target_section = req
        .section
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| cfg.default_section_for(&platform))
        .to_string();
    let (section_rel, section_dir) = resolve_section_dir(cfg, &target_section)?;

    // 1. 빠른 경로: 네트워크 호출 전에 ID 중복 먼저 확인 (<5ms, 불필요한 원격 요청 0)
    let early_id = match platform.as_str() {
        "x" => extract_tweet_id(&req.source_id).or_else(|| extract_tweet_id(&req.source_url)),
        _ => extract_pin_id(&req.source_id).or_else(|| extract_pin_id(&req.source_url)),
    };
    if !req.force {
        if let Some(ref eid) = early_id {
            let pre_idx = SavedIndex::load(cfg);
            if let Some(where_saved) = pre_idx.find_source_id(&platform, eid) {
                return Ok(SaveResult {
                    status: "duplicate".into(),
                    platform,
                    source_id: eid.clone(),
                    section: section_rel,
                    section_anchor: find_section_anchor(cfg, &target_section),
                    files: vec![where_saved.to_string()],
                    originals: Vec::new(),
                    image_count: 0,
                    video_count: 0,
                    gallery_rebuilt: false,
                    gallery_summary: None,
                    duplicate_reason: Some(format!("기존 위치: {where_saved}")),
                    message: format!("이미 저장됨 ({where_saved})"),
                });
            }
        }
    }

    let resolved = match platform.as_str() {
        "x" => resolve_x_post(
            client,
            &req.source_id,
            &req.source_url,
            &req.author,
            &req.title,
            req.media,
        )?,
        _ => resolve_pinterest_post(
            client,
            &req.source_id,
            &req.source_url,
            &req.author,
            &req.title,
            req.media,
        )?,
    };

    if !req.force && early_id.as_deref() != Some(resolved.source_id.as_str()) {
        let pre_idx = SavedIndex::load(cfg);
        if let Some(where_saved) = pre_idx.find_source_id(&platform, &resolved.source_id) {
            return Ok(SaveResult {
                status: "duplicate".into(),
                platform,
                source_id: resolved.source_id,
                section: section_rel,
                section_anchor: find_section_anchor(cfg, &target_section),
                files: vec![where_saved.to_string()],
                originals: Vec::new(),
                image_count: 0,
                video_count: 0,
                gallery_rebuilt: false,
                gallery_summary: None,
                duplicate_reason: Some(format!("기존 위치: {where_saved}")),
                message: format!("이미 저장됨 ({where_saved})"),
            });
        }
    }

    // 2. 격리된 임시 스테이징 폴더에 다운로드 & 검증 (실패 시 자동 정리)
    let (ymd, ym, saved_at) = now_kst_date_and_iso();
    let stage_id = format!(
        "{}_{}_{}",
        platform,
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let stage_dir = cfg.archive_dir.join(".staging").join(&stage_id);
    fs::create_dir_all(&stage_dir).map_err(|e| format!("임시 폴더 생성 실패: {e}"))?;
    let _stage_cleanup = TempDirGuard(stage_dir.clone());

    let mut staged: Vec<StagedAsset> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    // 요청당 미디어 항목 수 상한 (초과분은 조용히 버리지 않고 오류로 보고).
    if resolved.media.len() > MAX_MEDIA_ITEMS_PER_REQUEST {
        return Err(format!(
            "미디어 항목이 너무 많습니다 ({} > {MAX_MEDIA_ITEMS_PER_REQUEST})",
            resolved.media.len()
        ));
    }

    for (idx, item) in resolved.media.iter().enumerate() {
        if request_budget.remaining() == 0 {
            errors.push("요청 전체 용량 상한(1 GiB) 초과로 나머지 항목 건너뜀".to_string());
            break;
        }
        match stage_one_media(cfg, client, &stage_dir, idx + 1, item, &request_budget) {
            Ok(asset) => {
                staged.push(asset);
            }
            Err(e) => {
                errors.push(format!("미디어 #{}: {e}", idx + 1));
                if request_budget.remaining() == 0 {
                    break;
                }
            }
        }
    }

    if staged.is_empty() {
        return Err(format!("미디어를 받지 못했습니다 ({})", errors.join("; ")));
    }

    // 3. 임계 구역: 락 획득 -> 중복 재검증 -> 원본 영구 이동 -> 모음 복사 -> 인덱스 갱신 -> HTML 재생성
    let _lock = LockGuard::acquire(&cfg.archive_dir)?;
    let index = SavedIndex::load(cfg);

    if !req.force {
        if let Some(where_saved) = index.find_source_id(&platform, &resolved.source_id) {
            return Ok(SaveResult {
                status: "duplicate".into(),
                platform,
                source_id: resolved.source_id,
                section: section_rel,
                section_anchor: find_section_anchor(cfg, &target_section),
                files: vec![where_saved.to_string()],
                originals: Vec::new(),
                image_count: 0,
                video_count: 0,
                gallery_rebuilt: false,
                gallery_summary: None,
                duplicate_reason: Some(format!("기존 위치: {where_saved}")),
                message: format!("이미 저장됨 ({where_saved})"),
            });
        }
        let all_dup_hashes = staged.iter().all(|a| index.hashes.contains_key(&a.sha256));
        if all_dup_hashes {
            let existing: Vec<String> = staged
                .iter()
                .filter_map(|a| index.hashes.get(&a.sha256).cloned())
                .collect();
            let first = existing.first().cloned().unwrap_or_default();
            return Ok(SaveResult {
                status: "duplicate".into(),
                platform,
                source_id: resolved.source_id,
                section: section_rel,
                section_anchor: find_section_anchor(cfg, &target_section),
                files: existing,
                originals: Vec::new(),
                image_count: 0,
                video_count: 0,
                gallery_rebuilt: false,
                gallery_summary: None,
                duplicate_reason: Some(format!("동일 파일(SHA-256) 기존 위치: {first}")),
                message: format!("동일 파일 이미 있음 ({first})"),
            });
        }
    }

    let (ko, en) = build_ko_en(
        &platform,
        &resolved.source_id,
        &resolved.author,
        &resolved.title,
        &ymd,
        req.ko_name.as_deref(),
        req.en_name.as_deref(),
    );

    let key_base = {
        let a = clean_segment(&resolved.author, true, true);
        let id = clean_segment(&resolved.source_id, true, true);
        if !a.is_empty() && !id.is_empty() {
            format!("{a}_{id}")
        } else if !id.is_empty() {
            format!("{platform}_{id}")
        } else {
            format!("{platform}_{ymd}_{}", &staged[0].sha256[..10])
        }
    };
    let orig_item_dir = choose_unique_dir(&cfg.archive_dir.join(&platform).join(&ym), &key_base)?;

    let mut original_files = Vec::new();
    let mut collection_files = Vec::new();
    let mut created_collection_paths: Vec<PathBuf> = Vec::new();
    let mut sha256_entries: Vec<(String, String)> = Vec::new();
    let mut media_urls = Vec::new();
    let mut image_count = 0usize;
    let mut video_count = 0usize;

    // 원본·모음 뿌리의 실제 경로를 미리 확정해 두고, 복사 대상이 모두 뿌리 안인지 검사한다.
    let can_archive_root = fs::canonicalize(&cfg.archive_dir)
        .map_err(|e| format!("원본 폴더 실제 경로 확인 실패: {e}"))?;
    let can_collection_root = canonical_collection_root(cfg)?;

    let multi = staged.len() > 1;
    let copy_result: Result<(), String> = (|| {
        for (i, asset) in staged.iter().enumerate() {
            let idx_suffix = if multi {
                format!("_{:02}", i + 1)
            } else {
                String::new()
            };
            let orig_stem = format!("{key_base}_{:02}", i + 1);
            let orig_primary =
                orig_item_dir.join(format!("{orig_stem}.{}", asset.primary_format.ext()));
            ensure_within(&can_archive_root, &orig_item_dir)?;
            move_or_copy(&asset.primary_tmp, &orig_primary)?;
            original_files.push(orig_primary.to_string_lossy().into_owned());

            let orig_poster = if let (Some(ptmp), Some(pfmt)) =
                (asset.poster_tmp.as_ref(), asset.poster_format)
            {
                let ppath = orig_item_dir.join(format!("{orig_stem}.{}", pfmt.ext()));
                move_or_copy(ptmp, &ppath)?;
                original_files.push(ppath.to_string_lossy().into_owned());
                Some((ppath, pfmt))
            } else {
                None
            };

            let mut reserve_exts = vec![asset.primary_format.ext()];
            if let Some((_, pfmt)) = orig_poster {
                reserve_exts.push(pfmt.ext());
            }
            let (_stem, dest_paths) =
                choose_unique_stem(&section_dir, &ko, &en, &idx_suffix, &reserve_exts)
                    .map_err(|e| e.to_string())?;
            ensure_within(&can_collection_root, &section_dir)?;
            let dest_primary = &dest_paths[0];
            validate_dest_new(&can_collection_root, dest_primary)?;
            copy_new_atomic(&orig_primary, dest_primary)?;
            created_collection_paths.push(dest_primary.clone());
            let dest_primary_str = dest_primary.to_string_lossy().into_owned();
            collection_files.push(dest_primary_str.clone());
            sha256_entries.push((asset.sha256.clone(), dest_primary_str));
            media_urls.push(asset.source_media_url.clone());

            if let Some((orig_p, _)) = orig_poster {
                let dest_poster = &dest_paths[1];
                validate_dest_new(&can_collection_root, dest_poster)?;
                copy_new_atomic(&orig_p, dest_poster)?;
                created_collection_paths.push(dest_poster.clone());
            }

            if asset.primary_format.is_video() {
                video_count += 1;
            } else {
                image_count += 1;
            }
        }
        Ok(())
    })();

    if let Err(e) = copy_result {
        for p in created_collection_paths {
            let _ = fs::remove_file(p);
        }
        // 이번 저장에서 새로 만든 원본 항목 폴더가 반쪽짜리로 남지 않도록 정리한다.
        let _ = fs::remove_dir_all(&orig_item_dir);
        return Err(e);
    }

    // 원본 메타 JSON 기록
    let meta = ArchiveMeta {
        platform: platform.clone(),
        source_id: resolved.source_id.clone(),
        source_url: req.source_url.clone(),
        author: resolved.author.clone(),
        title: resolved.title.clone(),
        section: section_rel.clone(),
        saved_at: saved_at.clone(),
        collection_files: collection_files.clone(),
        original_files: original_files.clone(),
        sha256_list: sha256_entries.iter().map(|(h, _)| h.clone()).collect(),
        media_urls,
        raw_api: resolved.raw_meta,
    };
    if let Ok(meta_bytes) = serde_json::to_vec_pretty(&meta) {
        let _ = write_atomic(&orig_item_dir.join("meta.json"), &meta_bytes);
    }

    // ids.tsv & hashes.tsv 원자적 덧붙이기
    let first_file_name = collection_files
        .first()
        .and_then(|p| Path::new(p).file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let first_col_path = collection_files.first().cloned().unwrap_or_default();
    let first_hash = sha256_entries
        .first()
        .map(|(h, _)| h.as_str())
        .unwrap_or("");
    let id_row = format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        sanitize_tsv(&platform),
        sanitize_tsv(&resolved.source_id),
        sanitize_tsv(&resolved.author),
        sanitize_tsv(&section_rel),
        sanitize_tsv(&saved_at),
        sanitize_tsv(&first_file_name),
        sanitize_tsv(&first_col_path),
        sanitize_tsv(first_hash),
    );
    append_lines_atomic(&cfg.archive_dir.join("ids.tsv"), &[id_row])?;

    let hash_rows: Vec<String> = sha256_entries
        .iter()
        .map(|(h, p)| format!("{}\t{}", sanitize_tsv(h), sanitize_tsv(p)))
        .collect();
    append_lines_atomic(&cfg.archive_dir.join("hashes.tsv"), &hash_rows)?;

    // 파일 복사 및 인덱스 커밋 완료 — 파일 락을 즉시 해제해 다른 워커의 커밋 대기를 최소화한다.
    // `rebuild_html` 은 별도 `REBUILD_MUTEX` + PID-고유 임시파일로 안전하게 직렬화된다.
    drop(_lock);

    // 4. `00_모아보기.html` 재생성
    let (gallery_rebuilt, gallery_summary) = if req.rebuild_html {
        match rebuild_html(cfg) {
            Ok(sum) => (true, Some(sum)),
            Err(e) => (false, Some(format!("모아보기 갱신 실패: {e}"))),
        }
    } else {
        (false, None)
    };

    let section_anchor = find_section_anchor(cfg, &section_rel);
    let mut parts = Vec::new();
    if image_count > 0 {
        parts.push(format!("이미지 {image_count}장"));
    }
    if video_count > 0 {
        parts.push(format!("영상 {video_count}개"));
    }
    let detail = parts.join(" · ");
    let message = if gallery_rebuilt || !req.rebuild_html {
        format!("저장 완료 ({detail} → {section_rel})")
    } else {
        format!("파일 저장 완료 ({detail}, HTML 자동 갱신 실패)")
    };

    Ok(SaveResult {
        status: "saved".into(),
        platform,
        source_id: resolved.source_id,
        section: section_rel,
        section_anchor,
        files: collection_files,
        originals: original_files,
        image_count,
        video_count,
        gallery_rebuilt,
        gallery_summary,
        duplicate_reason: None,
        message,
    })
}

fn find_section_anchor(cfg: &Config, section_dir: &str) -> String {
    list_sections(cfg)
        .ok()
        .and_then(|list| {
            list.into_iter()
                .find(|s| s.dir == section_dir)
                .map(|s| s.anchor)
        })
        .unwrap_or_default()
}

/// 요청 상한을 검사한다(네트워크·디스크 작업 전).
/// - 요청당 미디어 항목 수 `<= 24`
/// - 항목당 폴백 URL 후보(기본 URL + fallback) `<= 8`
/// - 요청당 누적 예상 바이트 `<= 1 GiB` (항목당 상한 × 항목 수로 보수적 상한)
fn validate_request_caps(req: &SaveRequest) -> Result<(), String> {
    if req.media.len() > MAX_MEDIA_ITEMS_PER_REQUEST {
        return Err(format!(
            "미디어 항목이 너무 많습니다 ({} > {MAX_MEDIA_ITEMS_PER_REQUEST})",
            req.media.len()
        ));
    }
    for (idx, item) in req.media.iter().enumerate() {
        let mut urls = 0usize;
        if !item.url.trim().is_empty() {
            urls += 1;
        }
        urls += item
            .fallback_urls
            .iter()
            .filter(|u| !u.trim().is_empty())
            .count();
        if urls > MAX_FALLBACK_URLS_PER_ITEM {
            return Err(format!(
                "미디어 #{} 의 URL 후보가 너무 많습니다 ({urls} > {MAX_FALLBACK_URLS_PER_ITEM})",
                idx + 1
            ));
        }
    }
    // 누적 바이트 상한은 다운로드가 진행되며 실제 바이트로 검사한다(다운로드 루프 참고).
    Ok(())
}

/// 요청 누적 바이트가 상한을 넘는지 검사한다(단위 테스트 검증용 헬퍼).
#[cfg(test)]
fn total_bytes_exceeded(current: u64) -> bool {
    current > MAX_TOTAL_BYTES_PER_REQUEST
}

/// 항목 하나에서 시도할 URL 후보 목록을 만든다(항목당 상한 `MAX_FALLBACK_URLS_PER_ITEM` 엄격 적용).
fn candidate_urls(item: &IncomingMedia) -> Vec<&str> {
    let mut urls = Vec::new();
    if !item.url.is_empty() {
        urls.push(item.url.as_str());
    }
    for u in &item.fallback_urls {
        if urls.len() >= MAX_FALLBACK_URLS_PER_ITEM {
            break;
        }
        if !u.is_empty() && !urls.contains(&u.as_str()) {
            urls.push(u.as_str());
        }
    }
    urls
}

fn stage_one_media(
    cfg: &Config,
    client: &dyn HttpFetcher,
    stage_dir: &Path,
    idx: usize,
    item: &IncomingMedia,
    request_budget: &Arc<TransferBudget>,
) -> Result<StagedAsset, String> {
    if item.kind.is_video_like() {
        let urls = candidate_urls(item);
        let mp4_tmp = stage_dir.join(format!("item_{idx:02}.vid"));
        let mut downloaded_fmt = None;
        let mut used_url = String::new();
        let mut last_err = String::new();

        for u in urls {
            // X HLS CMAF 초기화 세그먼트(`/vid/.../0/0/...mp4`)는 실제 영상 프레임이 없으므로 건너뜀
            if u.contains("/0/0/") || u.ends_with(".m4s") {
                last_err = "CMAF 초기화 조각 건너뜀".to_string();
                continue;
            }
            match download_and_sniff(client, u, &mp4_tmp) {
                Ok(fmt) if fmt.is_video() => {
                    let size = fs::metadata(&mp4_tmp).map(|m| m.len()).unwrap_or(0);
                    if !cfg.allow_loopback_http && size < 4096 {
                        let _ = fs::remove_file(&mp4_tmp);
                        last_err = format!("영상 파일이 너무 작음({size}B) — HLS 폴백");
                        continue;
                    }
                    downloaded_fmt = Some(fmt);
                    used_url = u.to_string();
                    break;
                }
                Ok(other) => {
                    let _ = fs::remove_file(&mp4_tmp);
                    last_err = format!("영상 파일이 아님({})", other.ext());
                }
                Err(e) => {
                    let _ = fs::remove_file(&mp4_tmp);
                    last_err = e;
                    if request_budget.remaining() == 0 {
                        return Err(last_err);
                    }
                }
            }
        }

        if downloaded_fmt.is_none() {
            if let Some(hls) = item.hls_url.as_deref().filter(|s| !s.is_empty()) {
                // 초기 URL 및 모든 재생 목록/키/세그먼트를 `net.rs` 정책으로 검증한 뒤
                // 로컬 파일만 ffmpeg 에 넘긴다(원격 SSRF 우회 원천 차단).
                if !url_allowed(hls, cfg.allow_loopback_http) {
                    return Err(format!("허용되지 않은 HLS 호스트: {hls}"));
                }
                let hls_out = stage_dir.join(format!("item_{idx:02}.mp4"));
                remux_hls_to_mp4_safe(
                    client,
                    &cfg.ffmpeg_bin,
                    hls,
                    cfg.allow_loopback_http,
                    stage_dir,
                    &hls_out,
                )?;
                fs::rename(&hls_out, &mp4_tmp).map_err(|e| format!("HLS 파일 이동 실패: {e}"))?;
                downloaded_fmt = Some(FileFormat::Mp4);
                used_url = hls.to_string();
            }
        }

        let primary_format = downloaded_fmt.ok_or_else(|| {
            if last_err.is_empty() {
                "영상 URL/HLS 모두 비어 있음".to_string()
            } else {
                last_err
            }
        })?;

        let final_vid = stage_dir.join(format!("item_{idx:02}_ok.{}", primary_format.ext()));
        fs::rename(&mp4_tmp, &final_vid).map_err(|e| format!("영상 임시 이동 실패: {e}"))?;

        // 포스터 확보: 원격 포스터 URL 우선, 실패 시 ffmpeg 로 MP4 에서 1프레임 추출
        let mut poster_tmp = None;
        let mut poster_format = None;
        if let Some(purl) = item.poster_url.as_deref().filter(|s| !s.is_empty()) {
            let p_part = stage_dir.join(format!("item_{idx:02}_poster.part"));
            if let Ok(pfmt) = download_and_sniff(client, purl, &p_part) {
                if pfmt.is_image() {
                    let p_ok = stage_dir.join(format!("item_{idx:02}_poster.{}", pfmt.ext()));
                    if fs::rename(&p_part, &p_ok).is_ok() {
                        poster_tmp = Some(p_ok);
                        poster_format = Some(pfmt);
                    }
                } else {
                    let _ = fs::remove_file(&p_part);
                }
            } else {
                let _ = fs::remove_file(&p_part);
            }
        }
        if poster_tmp.is_none() {
            let gen_poster = stage_dir.join(format!("item_{idx:02}_poster.jpg"));
            if extract_video_poster(&cfg.ffmpeg_bin, &final_vid, &gen_poster).is_ok() {
                poster_tmp = Some(gen_poster);
                poster_format = Some(FileFormat::Jpg);
            }
        }

        let sha256 = file_sha256(&final_vid)?;
        Ok(StagedAsset {
            primary_tmp: final_vid,
            primary_format,
            poster_tmp,
            poster_format,
            sha256,
            source_media_url: used_url,
        })
    } else {
        let urls = candidate_urls(item);
        let img_tmp = stage_dir.join(format!("item_{idx:02}.img"));
        let mut last_err = String::from("이미지 URL 없음");
        for u in urls {
            match download_and_sniff(client, u, &img_tmp) {
                Ok(fmt) if fmt.is_image() => {
                    let final_img = stage_dir.join(format!("item_{idx:02}_ok.{}", fmt.ext()));
                    fs::rename(&img_tmp, &final_img)
                        .map_err(|e| format!("이미지 임시 이동 실패: {e}"))?;
                    let sha256 = file_sha256(&final_img)?;
                    return Ok(StagedAsset {
                        primary_tmp: final_img,
                        primary_format: fmt,
                        poster_tmp: None,
                        poster_format: None,
                        sha256,
                        source_media_url: u.to_string(),
                    });
                }
                Ok(other) => {
                    let _ = fs::remove_file(&img_tmp);
                    last_err = format!("이미지가 아님({})", other.ext());
                }
                Err(e) => {
                    let _ = fs::remove_file(&img_tmp);
                    last_err = e;
                    if request_budget.remaining() == 0 {
                        return Err(last_err);
                    }
                }
            }
        }
        Err(last_err)
    }
}

fn download_and_sniff(
    client: &dyn HttpFetcher,
    url: &str,
    dest: &Path,
) -> Result<FileFormat, String> {
    let part = dest.with_extension("part");
    let part_clone = part.clone();
    // P1-R2-02: 요청 전송 예산은 save_item 의 BudgetedHttpFetcher 가 단일 SSOT 로 차감하고,
    // BudgetedWriter 는 개별 항목 상한(MAX_BYTES_PER_ITEM)만 검증한다(이중 차감 방지).
    let res = fetch_with_retry(client, url, FetchKind::Media, &mut || {
        let file = File::create(&part_clone).map_err(|e| format!("임시 파일 생성 실패: {e}"))?;
        Ok(BudgetedWriter::new(
            file,
            MAX_BYTES_PER_ITEM,
            "파일 크기가 항목 상한을 넘었습니다",
            Vec::new(),
        ))
    });
    let (status, writer) = match res {
        Ok(v) => v,
        Err(e) => {
            let _ = fs::remove_file(&part);
            return Err(e);
        }
    };
    drop(writer);
    if status != 200 {
        let _ = fs::remove_file(&part);
        return Err(format!("HTTP {status}"));
    }
    let got = file_size(&part);
    if got > MAX_BYTES_PER_ITEM {
        let _ = fs::remove_file(&part);
        return Err("파일 크기가 항목 상한을 넘었습니다".into());
    }
    match sniff_file(&part) {
        Ok(fmt) => {
            fs::rename(&part, dest).map_err(|e| format!("파일 이동 실패: {e}"))?;
            Ok(fmt)
        }
        Err(e) => {
            let _ = fs::remove_file(&part);
            Err(e)
        }
    }
}

fn file_size(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn file_sha256(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("해시 읽기 실패: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("해시 읽기 실패: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    Ok(hex)
}

/// `root`(canonical) 안에 실제로 존재하는(canonical) 경로인지 확인한다.
/// 정션·심볼릭 링크·`..` 로 뿌리 밖을 가리키면 오류.
fn ensure_within(root: &Path, path: &Path) -> Result<(), String> {
    let real = fs::canonicalize(path)
        .map_err(|e| format!("경로 실제 경로 확인 실패 {}: {e}", path.display()))?;
    if !real.starts_with(root) {
        return Err(format!("경로가 뿌리 밖을 가리킵니다: {}", path.display()));
    }
    Ok(())
}

/// 새로 만들 파일의 상위 폴더가 뿌리 안의 실제 폴더인지, 그리고 최종 구성요소가
/// 안전한 이름 단일 구성요소인지 검사한다(존재하지 않는 파일이므로 부모를 canonical 화).
fn validate_dest_new(root: &Path, dest: &Path) -> Result<(), String> {
    let Some(name) = dest.file_name().and_then(|n| n.to_str()) else {
        return Err(format!("잘못된 대상 파일 이름: {}", dest.display()));
    };
    if !is_safe_path_segment(name) {
        return Err(format!("허용되지 않는 대상 파일 이름: {name}"));
    }
    let Some(parent) = dest.parent() else {
        return Err(format!("대상 파일 부모 폴더 없음: {}", dest.display()));
    };
    let real_parent = fs::canonicalize(parent)
        .map_err(|e| format!("대상 폴더 실제 경로 확인 실패 {}: {e}", parent.display()))?;
    if !real_parent.starts_with(root) {
        return Err(format!(
            "대상 폴더가 모음 뿌리 밖입니다: {}",
            parent.display()
        ));
    }
    Ok(())
}

fn choose_unique_dir(parent: &Path, base: &str) -> Result<PathBuf, String> {
    fs::create_dir_all(parent).map_err(|e| format!("원본 폴더 생성 실패: {e}"))?;
    for i in 0usize..100 {
        let name = if i == 0 {
            base.to_string()
        } else {
            format!("{base}_r{i}")
        };
        let cand = parent.join(name);
        if !cand.exists() {
            fs::create_dir_all(&cand).map_err(|e| format!("원본 항목 폴더 생성 실패: {e}"))?;
            return Ok(cand);
        }
    }
    Err(format!(
        "원본 항목 폴더 이름이 너무 많이 겹칩니다: {}",
        parent.join(base).display()
    ))
}

/// 원본을 대상으로 옮긴다. **대상이 이미 있으면 절대 덮어쓰지 않는다.**
///
/// `fs::rename` 은 Windows 에서 기존 파일을 조용히 교체할 수 있으므로 쓰지 않는다.
/// 대신 `hard_link`(대상이 있으면 반드시 실패 = 원자적 no-replace)를 먼저 시도하고,
/// 다른 볼륨 등으로 실패하면 `create_new(true)` 복사로 폴백한다.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MoveOpError {
    message: String,
    dirty_on_disk: bool,
}

impl MoveOpError {
    fn clean(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            dirty_on_disk: false,
        }
    }

    fn dirty(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            dirty_on_disk: true,
        }
    }
}

fn cleanup_after_src_remove_err<RD>(
    dst: &Path,
    src_err: io::Error,
    mut remove_dst: RD,
) -> MoveOpError
where
    RD: FnMut(&Path) -> io::Result<()>,
{
    match remove_dst(dst) {
        Ok(()) => MoveOpError::clean(format!("원본 삭제 실패: {src_err}")),
        Err(rm_dst_err) => MoveOpError::dirty(format!(
            "원본 삭제 실패({src_err}); 임시 대상 정리도 실패({rm_dst_err})"
        )),
    }
}

fn move_or_copy_with_ops_detailed<RS, RD>(
    src: &Path,
    dst: &Path,
    mut remove_src: RS,
    mut remove_dst: RD,
) -> Result<(), MoveOpError>
where
    RS: FnMut(&Path) -> io::Result<()>,
    RD: FnMut(&Path) -> io::Result<()>,
{
    match fs::hard_link(src, dst) {
        Ok(()) => {
            if let Err(e) = remove_src(src) {
                return Err(cleanup_after_src_remove_err(dst, e, remove_dst));
            }
            Ok(())
        }
        Err(e) if dst.exists() => Err(MoveOpError::clean(format!(
            "대상 파일이 이미 존재합니다 {}: {e}",
            dst.display()
        ))),
        Err(_) => {
            copy_new_atomic_with_rm(src, dst, &mut remove_dst)?;
            if let Err(e) = remove_src(src) {
                return Err(cleanup_after_src_remove_err(dst, e, remove_dst));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
fn move_or_copy_with_ops<RS, RD>(
    src: &Path,
    dst: &Path,
    remove_src: RS,
    remove_dst: RD,
) -> Result<(), String>
where
    RS: FnMut(&Path) -> io::Result<()>,
    RD: FnMut(&Path) -> io::Result<()>,
{
    move_or_copy_with_ops_detailed(src, dst, remove_src, remove_dst).map_err(|e| e.message)
}

fn move_or_copy_detailed(src: &Path, dst: &Path) -> Result<(), MoveOpError> {
    move_or_copy_with_ops_detailed(src, dst, |p| fs::remove_file(p), |p| fs::remove_file(p))
}

fn move_or_copy(src: &Path, dst: &Path) -> Result<(), String> {
    move_or_copy_detailed(src, dst).map_err(|e| e.message)
}

fn copy_new_atomic_with_rm<RD>(src: &Path, dst: &Path, remove_dst: RD) -> Result<(), MoveOpError>
where
    RD: FnMut(&Path) -> io::Result<()>,
{
    let want = fs::metadata(src)
        .map_err(|e| MoveOpError::clean(format!("원본 크기 확인 실패: {e}")))?
        .len();
    let inp = File::open(src).map_err(|e| MoveOpError::clean(format!("원본 열기 실패: {e}")))?;
    copy_reader_atomic_with_rm(inp, want, dst, remove_dst)
}

fn copy_reader_atomic_with_rm<R, RD>(
    mut inp: R,
    want: u64,
    dst: &Path,
    mut remove_dst: RD,
) -> Result<(), MoveOpError>
where
    R: io::Read,
    RD: FnMut(&Path) -> io::Result<()>,
{
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|e| MoveOpError::clean(format!("대상 파일 생성 실패 {}: {e}", dst.display())))?;
    let res = io::copy(&mut inp, &mut out).and_then(|n| out.sync_all().map(|_| n));
    drop(out);
    match res {
        Ok(n) if n == want => Ok(()),
        Ok(n) => {
            let base = format!("복사 크기 불일치 ({n} != {want})");
            match remove_dst(dst) {
                Ok(()) => Err(MoveOpError::clean(base)),
                Err(rm_err) => Err(MoveOpError::dirty(format!(
                    "{base}; 임시 대상 정리도 실패({rm_err})"
                ))),
            }
        }
        Err(e) => {
            let base = format!("복사 실패: {e}");
            match remove_dst(dst) {
                Ok(()) => Err(MoveOpError::clean(base)),
                Err(rm_err) => Err(MoveOpError::dirty(format!(
                    "{base}; 임시 대상 정리도 실패({rm_err})"
                ))),
            }
        }
    }
}

fn copy_new_atomic(src: &Path, dst: &Path) -> Result<(), String> {
    copy_new_atomic_with_rm(src, dst, |p| fs::remove_file(p)).map_err(|e| e.message)
}

fn unique_temp_path(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy())
        .unwrap_or_else(|| "refclip".into());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(
        ".{file_name}.{}.{nanos}.{seq}.tmp",
        std::process::id()
    ))
}

fn rename_with_retry(src: &Path, dst: &Path) -> io::Result<()> {
    let mut last_err = None;
    for attempt in 0..10 {
        match fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(e) => {
                let retryable = matches!(
                    e.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::WouldBlock
                ) || matches!(e.raw_os_error(), Some(5 | 32 | 33));
                if !retryable || attempt == 9 {
                    return Err(e);
                }
                last_err = Some(e);
                std::thread::sleep(Duration::from_millis(25 * (attempt as u64 + 1).min(4)));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("rename failed")))
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    let tmp = unique_temp_path(path);
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| format!("임시 파일 쓰기 실패: {e}"))?;
        f.write_all(data)
            .map_err(|e| format!("데이터 쓰기 실패: {e}"))?;
        f.sync_all()
            .map_err(|e| format!("디스크 동기화 실패: {e}"))?;
    }
    rename_with_retry(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("원자적 교체 실패: {e}")
    })
}

fn append_lines_atomic(path: &Path, new_lines: &[String]) -> Result<(), String> {
    let _write_guard = index_lock().write().unwrap_or_else(|e| e.into_inner());
    let mut existing = fs::read_to_string(path).unwrap_or_default();
    if !existing.is_empty() && !existing.ends_with('\n') {
        existing.push('\n');
    }
    for l in new_lines {
        existing.push_str(l);
        existing.push('\n');
    }
    write_atomic(path, existing.as_bytes())
}

fn sanitize_tsv(s: &str) -> String {
    s.chars()
        .map(|c| {
            if matches!(c, '\t' | '\n' | '\r') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn recent_saves(cfg: &Config, limit: usize) -> Vec<RecentEntry> {
    let idx = SavedIndex::load(cfg);
    let anchor_map: HashMap<String, String> = list_sections(cfg)
        .unwrap_or_default()
        .into_iter()
        .map(|s| (s.dir, s.anchor))
        .collect();
    idx.recent
        .into_iter()
        .rev()
        .take(limit)
        .map(|mut e| {
            e.section_anchor = anchor_map.get(&e.section).cloned().unwrap_or_default();
            e
        })
        .collect()
}

pub fn save_result_to_json(r: &SaveResult) -> serde_json::Value {
    json!(r)
}

#[derive(Debug, Serialize)]
pub struct UnclassifiedItem {
    pub platform: String,
    pub section: String,
    pub file_name: String,
    pub rel_path: String,
    pub full_path: String,
    pub kind: String,
    pub size_bytes: u64,
    pub has_poster: bool,
    pub author: String,
    pub title: String,
    pub source_url: String,
}

#[derive(Debug, Serialize)]
pub struct UnclassifiedReport {
    pub collection_root: String,
    pub archive_dir: String,
    pub refgallery_bin: String,
    pub x_section: String,
    pub pin_section: String,
    pub x_count: usize,
    pub pin_count: usize,
    pub total_count: usize,
    pub items: Vec<UnclassifiedItem>,
    pub target_sections: Vec<crate::protocol::SectionInfo>,
}

fn is_img_ext(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    [".jpg", ".jpeg", ".png", ".webp", ".gif", ".avif"]
        .iter()
        .any(|e| l.ends_with(e))
}

fn is_vid_ext(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    [".mp4", ".webm", ".m4v"].iter().any(|e| l.ends_with(e))
}

fn stem_of(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 => &name[..i],
        _ => name,
    }
}

/// `meta.json` 을 훑어 `file_name -> (author, title, source_url)` 조회표를 만든다.
fn load_meta_lookup(cfg: &Config) -> HashMap<String, (String, String, String)> {
    let mut map = HashMap::new();
    let mut stack = vec![cfg.archive_dir.clone()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                if !entry.file_name().to_string_lossy().starts_with('.') {
                    stack.push(path);
                }
            } else if ft.is_file() && entry.file_name() == "meta.json" {
                if let Ok(text) = fs::read_to_string(&path) {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                        let author = v
                            .get("author")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_string();
                        let title = v
                            .get("title")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .replace(['\r', '\n'], " ")
                            .chars()
                            .take(120)
                            .collect::<String>();
                        let source_url = v
                            .get("source_url")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_string();
                        if let Some(files) = v.get("collection_files").and_then(|x| x.as_array()) {
                            for f in files {
                                if let Some(fp) = f.as_str() {
                                    if let Some(fname) = Path::new(fp).file_name() {
                                        map.insert(
                                            fname.to_string_lossy().into_owned(),
                                            (author.clone(), title.clone(), source_url.clone()),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    map
}

fn scan_unclassified_dir(
    cfg: &Config,
    platform: &str,
    section: &str,
    meta_map: &HashMap<String, (String, String, String)>,
) -> Vec<UnclassifiedItem> {
    let dir = cfg
        .collection_root
        .join(section.replace('/', std::path::MAIN_SEPARATOR_STR));
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<(String, u64)> = Vec::new();
    for entry in entries.flatten() {
        if !matches!(entry.file_type(), Ok(t) if t.is_file()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_img_ext(&name) || is_vid_ext(&name) {
            let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
            files.push((name, sz));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let video_stems: HashSet<String> = files
        .iter()
        .filter(|(n, _)| is_vid_ext(n))
        .map(|(n, _)| stem_of(n).to_string())
        .collect();
    let mut used_posters: HashSet<String> = HashSet::new();
    let mut out = Vec::new();

    for (name, sz) in &files {
        let st = stem_of(name);
        if is_img_ext(name) && video_stems.contains(st) && used_posters.insert(st.to_string()) {
            continue;
        }
        let is_vid = is_vid_ext(name);
        let has_poster = is_vid
            && files
                .iter()
                .any(|(other, _)| is_img_ext(other) && stem_of(other) == st);
        let (author, title, source_url) = meta_map.get(name).cloned().unwrap_or_default();
        let rel_path = format!("{section}/{name}");
        let full_path = dir.join(name).to_string_lossy().into_owned();
        out.push(UnclassifiedItem {
            platform: platform.to_string(),
            section: section.to_string(),
            file_name: name.clone(),
            rel_path,
            full_path,
            kind: if is_vid { "video" } else { "image" }.to_string(),
            size_bytes: *sz,
            has_poster,
            author,
            title,
            source_url,
        });
    }
    out
}

/// `22_X(미분류)`·`23_핀터레스트(미분류)` 대기 파일 목록과 기존 분류 폴더 목록을 반환한다.
pub fn list_unclassified(cfg: &Config) -> Result<UnclassifiedReport, String> {
    let meta_map = load_meta_lookup(cfg);
    let x_items = scan_unclassified_dir(cfg, "x", &cfg.default_x_section, &meta_map);
    let pin_items = scan_unclassified_dir(cfg, "pinterest", &cfg.default_pin_section, &meta_map);
    let x_count = x_items.len();
    let pin_count = pin_items.len();
    let mut items = Vec::with_capacity(x_count + pin_count);
    items.extend(x_items);
    items.extend(pin_items);

    let all_sections = list_sections(cfg).unwrap_or_default();
    let target_sections = all_sections
        .into_iter()
        .filter(|s| s.dir != cfg.default_x_section && s.dir != cfg.default_pin_section)
        .collect();

    Ok(UnclassifiedReport {
        collection_root: cfg.collection_root.to_string_lossy().into_owned(),
        archive_dir: cfg.archive_dir.to_string_lossy().into_owned(),
        refgallery_bin: cfg.refgallery_bin.to_string_lossy().into_owned(),
        x_section: cfg.default_x_section.clone(),
        pin_section: cfg.default_pin_section.clone(),
        x_count,
        pin_count,
        total_count: x_count + pin_count,
        items,
        target_sections,
    })
}

#[derive(Debug, Serialize)]
pub struct MovedPair {
    pub from_rel: String,
    pub to_rel: String,
    pub moved_poster: bool,
}

#[derive(Debug, Serialize)]
pub struct MoveResult {
    pub target_section: String,
    pub moved: Vec<MovedPair>,
    pub skipped: usize,
    pub errors: Vec<String>,
    pub gallery_rebuilt: bool,
    pub gallery_summary: Option<String>,
}

/// `D:\래퍼런스 모음` 내부의 파일(영상이면 짝 포스터까지 함께)을 다른 기존 구역으로 안전하게 이동한다.
pub fn move_items(
    cfg: &Config,
    rel_items: &[String],
    target_section: &str,
    rebuild: bool,
) -> Result<MoveResult, String> {
    move_items_with(
        cfg,
        rel_items,
        target_section,
        rebuild,
        move_or_copy_detailed,
        rebuild_html,
    )
}

fn move_items_with<F, R>(
    cfg: &Config,
    rel_items: &[String],
    target_section: &str,
    rebuild: bool,
    mut mover: F,
    mut rebuilder: R,
) -> Result<MoveResult, String>
where
    F: FnMut(&Path, &Path) -> Result<(), MoveOpError>,
    R: FnMut(&Config) -> Result<String, String>,
{
    if rel_items.is_empty() {
        return Err("이동할 항목이 없습니다".into());
    }
    let (target_rel, target_dir) = resolve_section_dir(cfg, target_section)?;
    let can_collection_root = canonical_collection_root(cfg)?;
    // 대상 구역도 실제 경로로 고정한다(검증 후 정션으로 교체되는 TOCTOU 차단).
    let can_target_dir = fs::canonicalize(&target_dir).map_err(|e| {
        format!(
            "대상 구역 실제 경로 확인 실패 {}: {e}",
            target_dir.display()
        )
    })?;
    if !can_target_dir.starts_with(&can_collection_root) || !can_target_dir.is_dir() {
        return Err(format!(
            "대상 구역이 모음 뿌리 밖입니다: {}",
            target_dir.display()
        ));
    }
    let target_dir = can_target_dir.clone();
    let _lock = LockGuard::acquire(&cfg.archive_dir)?;

    let mut moved = Vec::new();
    let mut skipped = 0usize;
    let mut errors = Vec::new();
    let mut path_rewrites: Vec<(String, String)> = Vec::new();
    let mut any_moved_on_disk = false;

    for raw_rel in rel_items {
        let norm = raw_rel.trim().replace('\\', "/");
        let norm = norm.trim_start_matches('/');
        if norm.is_empty() {
            continue;
        }
        let segs: Vec<&str> = norm.split('/').collect();
        if segs.len() < 2 || segs.iter().any(|s| !is_safe_path_segment(s)) {
            errors.push(format!("허용되지 않는 경로: {raw_rel}"));
            continue;
        }
        let src_path = cfg
            .collection_root
            .join(norm.replace('/', std::path::MAIN_SEPARATOR_STR));
        if !src_path.is_file() {
            errors.push(format!("파일을 찾을 수 없음: {norm}"));
            continue;
        }
        // 원본·대상 **양쪽**의 실제(canonical) 경로를 구해 뿌리 안인지 확인한다.
        // 정션·심볼릭 링크/재해석 지점이 뿌리 밖을 가리키면 이동을 거부한다.
        let real_src = match fs::canonicalize(&src_path) {
            Ok(p) => p,
            Err(e) => {
                errors.push(format!("경로 실제 경로 확인 실패({norm}): {e}"));
                continue;
            }
        };
        if !real_src.starts_with(&can_collection_root) || !real_src.is_file() {
            errors.push(format!("뿌리 밖 파일이라 이동 거부: {norm}"));
            continue;
        }
        let Some(file_name_os) = real_src.file_name() else {
            continue;
        };
        let file_name = file_name_os.to_string_lossy().into_owned();
        if !is_safe_path_segment(&file_name) {
            errors.push(format!("허용되지 않는 파일 이름: {file_name}"));
            continue;
        }
        let src_path = real_src;
        if src_path.parent() == Some(can_target_dir.as_path()) {
            skipped += 1;
            continue;
        }

        // 영상이면 같은 폴더의 짝 포스터 이미지도 찾아 심볼릭 링크 차단·이름 일치·canonical 경계 검증 후 원자적으로 함께 이동 (`P1-R2-05`).
        let mut poster_rejected: Option<String> = None;
        let can_src = fs::canonicalize(&src_path).ok();
        let poster_src = if is_vid_ext(&file_name) {
            let stem = stem_of(&file_name);
            let parent = src_path.parent().unwrap_or(can_target_dir.as_path());
            match ["jpg", "jpeg", "png", "webp", "avif"]
                .iter()
                .map(|ext| parent.join(format!("{stem}.{ext}")))
                .find(|p| fs::symlink_metadata(p).is_ok())
            {
                Some(cand) => match fs::symlink_metadata(&cand) {
                    Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
                        poster_rejected = Some(format!(
                            "링크·비정상 짝 포스터 이동 거부: {}",
                            cand.display()
                        ));
                        None
                    }
                    Ok(_) => match fs::canonicalize(&cand) {
                        Ok(real_p)
                            if real_p.starts_with(&can_collection_root) && real_p.is_file() =>
                        {
                            let p_name_ok = real_p
                                .file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(is_safe_path_segment);
                            let stem_matches = real_p
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .is_some_and(|rs| rs.eq_ignore_ascii_case(stem));
                            let same_parent = real_p.parent()
                                == can_src
                                    .as_deref()
                                    .and_then(Path::parent)
                                    .or_else(|| src_path.parent());
                            if p_name_ok && stem_matches && same_parent {
                                Some(real_p)
                            } else {
                                poster_rejected = Some(format!(
                                    "짝 포스터 경로/이름이 일치하지 않습니다: {}",
                                    cand.display()
                                ));
                                None
                            }
                        }
                        Ok(_) | Err(_) => {
                            poster_rejected =
                                Some(format!("뿌리 밖 짝 포스터 이동 거부: {}", cand.display()));
                            None
                        }
                    },
                    Err(e) => {
                        poster_rejected =
                            Some(format!("짝 포스터 확인 실패 {}: {e}", cand.display()));
                        None
                    }
                },
                None => None,
            }
        } else {
            None
        };
        if let Some(err) = poster_rejected {
            errors.push(err);
            continue;
        }

        let ext = src_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("jpg");
        let base_stem = stem_of(&file_name);
        let poster_ext: Option<String> = poster_src
            .as_ref()
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .map(str::to_string);

        let mut dest_stem = base_stem.to_string();
        for rev in 0usize..100 {
            let cand_stem = if rev == 0 {
                base_stem.to_string()
            } else {
                format!("{base_stem}_m{rev}")
            };
            let cand_main = target_dir.join(format!("{cand_stem}.{ext}"));
            let cand_poster_conflict = poster_ext
                .as_deref()
                .map(|pe| target_dir.join(format!("{cand_stem}.{pe}")).exists())
                .unwrap_or(false);
            if !cand_main.exists() && !cand_poster_conflict {
                dest_stem = cand_stem;
                break;
            }
        }

        let dest_main = target_dir.join(format!("{dest_stem}.{ext}"));
        if let Err(e) = validate_dest_new(&can_collection_root, &dest_main) {
            errors.push(format!("{file_name}: {e}"));
            continue;
        }
        let poster_dst = match (poster_src.as_deref(), poster_ext.as_deref()) {
            (Some(psrc), Some(pext)) => {
                let pdst = target_dir.join(format!("{dest_stem}.{pext}"));
                if let Err(e) = validate_dest_new(&can_collection_root, &pdst) {
                    errors.push(format!("{file_name} 짝 포스터 대상 검증 실패: {e}"));
                    continue;
                }
                Some((psrc.to_path_buf(), pdst))
            }
            _ => None,
        };
        let moved_poster = match move_pair_transactional_with(
            &file_name,
            &src_path,
            &dest_main,
            poster_dst.as_ref().map(|(s, d)| (s.as_path(), d.as_path())),
            &mut mover,
        ) {
            Ok(has_poster) => has_poster,
            Err(PairMoveError::MainMove {
                message,
                dirty_on_disk,
            })
            | Err(PairMoveError::PosterRolledBack {
                message,
                dirty_on_disk,
            }) => {
                if dirty_on_disk {
                    any_moved_on_disk = true;
                }
                errors.push(message);
                continue;
            }
            Err(PairMoveError::RollbackFailed {
                file_name: fnm,
                poster_err,
                rollback_err,
            }) => {
                // 영상은 이미 dest_main 으로 이동했고 원위치 복구마저 실패했다:
                // 인덱스(path_rewrites)와 디스크 실제 변경 플래그(any_moved_on_disk)를 일치시킨다 (`P1-R2-05`).
                any_moved_on_disk = true;
                path_rewrites.push((
                    src_path.to_string_lossy().into_owned(),
                    dest_main.to_string_lossy().into_owned(),
                ));
                errors.push(format!(
                    "{fnm} 짝 포스터 이동 실패({poster_err}); 영상 원위치 복구도 실패({rollback_err})"
                ));
                continue;
            }
        };

        any_moved_on_disk = true;
        let to_name = format!("{dest_stem}.{ext}");
        let to_rel = format!("{target_rel}/{to_name}");
        path_rewrites.push((
            src_path.to_string_lossy().into_owned(),
            dest_main.to_string_lossy().into_owned(),
        ));
        moved.push(MovedPair {
            from_rel: norm.to_string(),
            to_rel,
            moved_poster,
        });
    }

    if !path_rewrites.is_empty() {
        if let Err(e) = rewrite_index_paths(cfg, &target_rel, &path_rewrites) {
            errors.push(format!("인덱스 경로 갱신 실패: {e}"));
        }
    }

    drop(_lock);

    let (gallery_rebuilt, gallery_summary) = if rebuild && (!moved.is_empty() || any_moved_on_disk)
    {
        match rebuilder(cfg) {
            Ok(sum) => (true, Some(sum)),
            Err(e) => (false, Some(format!("모아보기 갱신 실패: {e}"))),
        }
    } else {
        (false, None)
    };

    Ok(MoveResult {
        target_section: target_rel,
        moved,
        skipped,
        errors,
        gallery_rebuilt,
        gallery_summary,
    })
}

#[derive(Debug, PartialEq, Eq)]
enum PairMoveError {
    MainMove {
        message: String,
        dirty_on_disk: bool,
    },
    PosterRolledBack {
        message: String,
        dirty_on_disk: bool,
    },
    RollbackFailed {
        file_name: String,
        poster_err: String,
        rollback_err: String,
    },
}

fn move_pair_transactional_with<F>(
    file_name: &str,
    main_src: &Path,
    main_dst: &Path,
    poster: Option<(&Path, &Path)>,
    mut mover: F,
) -> Result<bool, PairMoveError>
where
    F: FnMut(&Path, &Path) -> Result<(), MoveOpError>,
{
    if let Err(e) = mover(main_src, main_dst) {
        return Err(PairMoveError::MainMove {
            message: format!("{file_name}: {}", e.message),
            dirty_on_disk: e.dirty_on_disk,
        });
    }
    let Some((psrc, pdst)) = poster else {
        return Ok(false);
    };
    if let Err(e) = mover(psrc, pdst) {
        return match mover(main_dst, main_src) {
            Ok(()) => Err(PairMoveError::PosterRolledBack {
                message: format!("{file_name} 짝 포스터 이동 실패: {}", e.message),
                dirty_on_disk: e.dirty_on_disk,
            }),
            Err(rb_err) => Err(PairMoveError::RollbackFailed {
                file_name: file_name.to_string(),
                poster_err: e.message,
                rollback_err: rb_err.message,
            }),
        };
    }
    Ok(true)
}

fn paths_match(a: &str, b: &str) -> bool {
    let na = a.trim().replace('/', "\\");
    let nb = b.trim().replace('/', "\\");
    if cfg!(windows) {
        na.eq_ignore_ascii_case(&nb)
    } else {
        na == nb
    }
}

fn rewrite_index_paths(
    cfg: &Config,
    target_section: &str,
    rewrites: &[(String, String)],
) -> Result<(), String> {
    let _write_guard = index_lock().write().unwrap_or_else(|e| e.into_inner());
    let mut errs: Vec<String> = Vec::new();
    let ids_path = cfg.archive_dir.join("ids.tsv");
    if ids_path.exists() {
        match fs::read_to_string(&ids_path) {
            Ok(text) => {
                let mut changed = false;
                let mut out_lines = Vec::new();
                for line in text.lines() {
                    let mut cols: Vec<String> = line.split('\t').map(|s| s.to_string()).collect();
                    if cols.len() >= 7 {
                        if let Some((_, new_p)) = rewrites
                            .iter()
                            .find(|(old_p, _)| paths_match(old_p, &cols[6]))
                        {
                            cols[3] = target_section.to_string();
                            if let Some(fname) = Path::new(new_p).file_name() {
                                cols[5] = fname.to_string_lossy().into_owned();
                            }
                            cols[6] = new_p.clone();
                            changed = true;
                        }
                    }
                    out_lines.push(cols.join("\t"));
                }
                if changed {
                    let mut body = out_lines.join("\n");
                    body.push('\n');
                    if let Err(e) = write_atomic(&ids_path, body.as_bytes()) {
                        errs.push(format!("ids.tsv 쓰기 실패: {e}"));
                    }
                }
            }
            Err(e) => errs.push(format!("ids.tsv 읽기 실패: {e}")),
        }
    }

    let hashes_path = cfg.archive_dir.join("hashes.tsv");
    if hashes_path.exists() {
        match fs::read_to_string(&hashes_path) {
            Ok(text) => {
                let mut changed = false;
                let mut out_lines = Vec::new();
                for line in text.lines() {
                    if let Some((h, p)) = line.split_once('\t') {
                        if let Some((_, new_p)) =
                            rewrites.iter().find(|(old_p, _)| paths_match(old_p, p))
                        {
                            out_lines.push(format!("{h}\t{new_p}"));
                            changed = true;
                            continue;
                        }
                    }
                    out_lines.push(line.to_string());
                }
                if changed {
                    let mut body = out_lines.join("\n");
                    body.push('\n');
                    if let Err(e) = write_atomic(&hashes_path, body.as_bytes()) {
                        errs.push(format!("hashes.tsv 쓰기 실패: {e}"));
                    }
                }
            }
            Err(e) => errs.push(format!("hashes.tsv 읽기 실패: {e}")),
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "refclip_store_{tag}_{}_{nanos}",
            std::process::id()
        ))
    }

    fn test_cfg(root: &Path) -> Config {
        Config::for_test(root.join("collection"), root.join("originals"))
    }

    fn media(url: &str) -> IncomingMedia {
        IncomingMedia {
            kind: crate::protocol::MediaKind::Photo,
            url: url.to_string(),
            ..Default::default()
        }
    }

    fn base_req(media: Vec<IncomingMedia>) -> SaveRequest {
        SaveRequest {
            platform: "x".into(),
            source_url: "https://x.com/a/status/1234567890123456".into(),
            source_id: "1234567890123456".into(),
            author: "a".into(),
            title: "t".into(),
            ko_name: None,
            en_name: None,
            section: None,
            force: false,
            rebuild_html: false,
            media,
        }
    }

    /// 실제 네트워크에 접근하지 않는 테스트용 HTTP 클라이언트.
    struct StubClient {
        body: Vec<u8>,
        calls: std::sync::Mutex<usize>,
    }

    impl StubClient {
        fn new(body: Vec<u8>) -> Self {
            Self {
                body,
                calls: std::sync::Mutex::new(0),
            }
        }

        fn call_count(&self) -> usize {
            *self.calls.lock().unwrap()
        }
    }

    impl crate::net::HttpFetcher for StubClient {
        fn get(
            &self,
            _url: &str,
            _kind: FetchKind,
            sink: &mut dyn io::Write,
        ) -> Result<u16, crate::net::NetError> {
            *self.calls.lock().unwrap() += 1;
            sink.write_all(&self.body)
                .map_err(|e| crate::net::NetError::Sink(e.to_string()))?;
            Ok(200)
        }
    }

    #[test]
    fn request_caps_reject_too_many_items_and_urls() {
        // 항목 수 상한 초과
        let items = (0..(MAX_MEDIA_ITEMS_PER_REQUEST + 1))
            .map(|i| media(&format!("https://pbs.twimg.com/media/{i}.jpg")))
            .collect();
        let err = validate_request_caps(&base_req(items)).unwrap_err();
        assert!(err.contains("항목이 너무 많습니다"), "{err}");

        // 항목당 URL 후보 상한 초과 (기본 1 + 폴백 8 = 9 > 8)
        let mut too_many = media("https://pbs.twimg.com/media/A.jpg");
        too_many.fallback_urls = (0..MAX_FALLBACK_URLS_PER_ITEM)
            .map(|i| format!("https://pbs.twimg.com/media/f{i}.jpg"))
            .collect();
        let err = validate_request_caps(&base_req(vec![too_many])).unwrap_err();
        assert!(err.contains("URL 후보가 너무 많습니다"), "{err}");

        // 경계값(정확히 8개)은 허용
        let mut ok = media("https://pbs.twimg.com/media/A.jpg");
        ok.fallback_urls = (0..(MAX_FALLBACK_URLS_PER_ITEM - 1))
            .map(|i| format!("https://pbs.twimg.com/media/f{i}.jpg"))
            .collect();
        assert!(validate_request_caps(&base_req(vec![ok])).is_ok());

        // 최대 항목 수는 허용
        let max_items = (0..MAX_MEDIA_ITEMS_PER_REQUEST)
            .map(|i| media(&format!("https://pbs.twimg.com/media/{i}.jpg")))
            .collect();
        assert!(validate_request_caps(&base_req(max_items)).is_ok());
    }

    #[test]
    fn cumulative_bytes_cap_is_enforced() {
        assert!(!total_bytes_exceeded(0));
        assert!(!total_bytes_exceeded(MAX_TOTAL_BYTES_PER_REQUEST));
        assert!(total_bytes_exceeded(MAX_TOTAL_BYTES_PER_REQUEST + 1));
        assert_eq!(MAX_TOTAL_BYTES_PER_REQUEST, 1024 * 1024 * 1024);
        assert_eq!(MAX_MEDIA_ITEMS_PER_REQUEST, 24);
        assert_eq!(MAX_FALLBACK_URLS_PER_ITEM, 8);
    }

    #[test]
    fn save_rejects_caps_before_any_network_call() {
        let root = temp_root("cap_early");
        let cfg = test_cfg(&root);
        let client = StubClient::new(b"x".to_vec());
        let items = (0..(MAX_MEDIA_ITEMS_PER_REQUEST + 1))
            .map(|i| media(&format!("https://pbs.twimg.com/media/{i}.jpg")))
            .collect();
        let err = save_item(&cfg, &client, base_req(items)).unwrap_err();
        assert!(err.contains("항목이 너무 많습니다"), "{err}");
        assert_eq!(client.call_count(), 0, "네트워크 호출이 없어야 함");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn move_items_rejects_traversal_and_reserved_names() {
        let root = temp_root("move_sec");
        let collection = root.join("collection");
        fs::create_dir_all(collection.join("04_X_글_대표이미지")).unwrap();
        fs::create_dir_all(collection.join("22_X(미분류)")).unwrap();
        let cfg = Config::for_test(collection.clone(), root.join("originals"));
        fs::create_dir_all(&cfg.archive_dir).unwrap();
        let src_dir = collection.join("22_X(미분류)");
        fs::write(src_dir.join("ok_file.jpg"), b"data").unwrap();

        let res = move_items(
            &cfg,
            &[
                "../escape.jpg".to_string(),
                "..\\escape2.jpg".to_string(),
                "/abs/escape3.jpg".to_string(),
                "22_X(미분류)/CON.txt".to_string(),
                "22_X(미분류)/trailingdot.".to_string(),
                "22_X(미분류)/../22_X(미분류)/ok_file.jpg".to_string(),
            ],
            "04_X_글_대표이미지",
            false,
        )
        .unwrap();
        assert!(res.moved.is_empty(), "moved: {:?}", res.moved);
        // `..` 포함 경로·예약 장치 이름(CON.txt)·끝 점(trailingdot.) 은 모두 경로 단계에서 거부된다.
        // `/abs/escape3.jpg` 는 앞 슬래시가 제거되어 뿌리 안 상대 경로가 되지만 파일이 없어 거부된다.
        assert!(res.moved.is_empty());
        assert_eq!(
            res.errors
                .iter()
                .filter(|e| e.contains("허용되지 않는 경로"))
                .count(),
            5
        );
        assert!(res.errors.iter().any(|e| e.contains("파일을 찾을 수 없음")));
        assert!(
            src_dir.join("ok_file.jpg").is_file(),
            "파일이 그대로 남아 있어야 함"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn move_items_never_overwrites_existing_destination() {
        let root = temp_root("move_nooverwrite");
        let collection = root.join("collection");
        let src_dir = collection.join("22_X(미분류)");
        let dst_dir = collection.join("04_X_글_대표이미지");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        let cfg = Config::for_test(collection.clone(), root.join("originals"));
        fs::create_dir_all(&cfg.archive_dir).unwrap();

        fs::write(src_dir.join("same.jpg"), b"NEW").unwrap();
        fs::write(dst_dir.join("same.jpg"), b"OLD").unwrap();

        let res = move_items(
            &cfg,
            &["22_X(미분류)/same.jpg".to_string()],
            "04_X_글_대표이미지",
            false,
        )
        .unwrap();
        assert_eq!(res.moved.len(), 1);
        assert_ne!(res.moved[0].to_rel, "04_X_글_대표이미지/same.jpg");
        assert_eq!(fs::read(dst_dir.join("same.jpg")).unwrap(), b"OLD");
        assert!(res.moved[0].to_rel.starts_with("04_X_글_대표이미지/same_m"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn move_or_copy_does_not_replace_existing_dest() {
        let root = temp_root("copy_new");
        fs::create_dir_all(&root).unwrap();
        let src = root.join("src.jpg");
        let dst = root.join("dst.jpg");
        fs::write(&src, b"SRC").unwrap();
        fs::write(&dst, b"EXISTING").unwrap();
        assert!(move_or_copy(&src, &dst).is_err());
        assert_eq!(fs::read(&dst).unwrap(), b"EXISTING");
        assert!(src.is_file());
        let dst2 = root.join("dst2.jpg");
        move_or_copy(&src, &dst2).unwrap();
        assert_eq!(fs::read(&dst2).unwrap(), b"SRC");
        assert!(!src.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ensure_within_and_dest_validation_reject_escapes_and_reserved_names() {
        let root = temp_root("within");
        let inside = root.join("root");
        let outside = root.join("outside");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("a.jpg"), b"x").unwrap();
        fs::write(outside.join("b.jpg"), b"x").unwrap();
        let can_root = fs::canonicalize(&inside).unwrap();
        assert!(ensure_within(&can_root, &inside.join("a.jpg")).is_ok());
        assert!(ensure_within(&can_root, &outside.join("b.jpg")).is_err());
        assert!(ensure_within(&can_root, &inside.join("..").join("outside")).is_err());

        assert!(validate_dest_new(&can_root, &inside.join("CON.jpg")).is_err());
        assert!(validate_dest_new(&can_root, &inside.join("LPT9.mp4")).is_err());
        assert!(validate_dest_new(&can_root, &inside.join("name.")).is_err());
        assert!(validate_dest_new(&can_root, &outside.join("x.jpg")).is_err());
        assert!(validate_dest_new(&can_root, &inside.join("safe-name.jpg")).is_ok());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn copy_new_atomic_never_clobbers_and_checks_size() {
        let root = temp_root("atomic");
        fs::create_dir_all(&root).unwrap();
        let src = root.join("src.bin");
        fs::write(&src, vec![7u8; 128]).unwrap();
        let dst = root.join("dst.bin");
        copy_new_atomic(&src, &dst).unwrap();
        assert_eq!(fs::metadata(&dst).unwrap().len(), 128);
        assert!(copy_new_atomic(&src, &dst).is_err());
        assert_eq!(fs::metadata(&dst).unwrap().len(), 128);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn candidate_urls_strictly_capped_and_failed_attempts_charge_budget() {
        // P1-08: 기본 + fallback 은 정확히 MAX_FALLBACK_URLS_PER_ITEM(8)개 이하여야 한다(9개 불가).
        let mut item = media("https://pbs.twimg.com/media/main.jpg");
        item.fallback_urls = (0..12)
            .map(|i| format!("https://pbs.twimg.com/media/f{i}.jpg"))
            .collect();
        let urls = candidate_urls(&item);
        assert_eq!(urls.len(), MAX_FALLBACK_URLS_PER_ITEM);
        assert_eq!(urls[0], "https://pbs.twimg.com/media/main.jpg");

        // 실패 시도 바이트(스니핑 거절 포함)도 BudgetedHttpFetcher 경유 단일 공유 예산에서 정확히 1회만 차감된다 (`P1-R2-02`).
        let root = temp_root("fail_budget");
        fs::create_dir_all(&root).unwrap();
        let sniff_budget = Arc::new(TransferBudget::new(1024));
        let payload = b"NOT-AN-IMAGE-BODY".to_vec();
        let bad_client = StubClient::new(payload.clone());
        let budgeted_bad = BudgetedHttpFetcher::new(&bad_client, Arc::clone(&sniff_budget));
        let err = stage_one_media(
            &test_cfg(&root),
            &budgeted_bad,
            &root,
            1,
            &media("https://pbs.twimg.com/media/x.jpg"),
            &sniff_budget,
        )
        .err()
        .expect("stage_one_media should reject non-image response");
        assert!(
            err.contains("지원하는 이미지·영상 헤더가 아님") || err.contains("이미지가"),
            "{err}"
        );
        assert_eq!(sniff_budget.spent(), payload.len() as u64);

        // 정확한 바이트 수 N 으로 예산을 잡았을 때 2N 이중 차감 없이 성공한다 (`P1-R2-02`).
        let png_bytes = b"\x89PNG\r\n\x1a\nAAAABBBBCCCCDDDD".to_vec();
        let exact_budget = Arc::new(TransferBudget::new(png_bytes.len() as u64));
        let ok_client = StubClient::new(png_bytes.clone());
        let budgeted_ok = BudgetedHttpFetcher::new(&ok_client, Arc::clone(&exact_budget));
        let ok_stage = root.join("ok_stage");
        fs::create_dir_all(&ok_stage).unwrap();
        let asset = stage_one_media(
            &test_cfg(&root),
            &budgeted_ok,
            &ok_stage,
            1,
            &media("https://pbs.twimg.com/media/exact.png"),
            &exact_budget,
        )
        .expect("exact-fit budget N must succeed without 2N double charge");
        assert_eq!(asset.primary_format, FileFormat::Png);
        assert_eq!(exact_budget.spent(), png_bytes.len() as u64);

        // 공유 예산 자체가 10바이트로 작으면 초과 청크 쓰기 단계에서 즉시 차단된다.
        let tiny_budget = Arc::new(TransferBudget::new(10));
        let budgeted_tiny = BudgetedHttpFetcher::new(&bad_client, Arc::clone(&tiny_budget));
        let err2 = stage_one_media(
            &test_cfg(&root),
            &budgeted_tiny,
            &root,
            2,
            &media("https://pbs.twimg.com/media/y.jpg"),
            &tiny_budget,
        )
        .err()
        .expect("stage_one_media should reject when shared budget is exhausted");
        assert!(
            err2.contains("상한") || err2.contains("쓰기 오류") || err2.contains("전송"),
            "{err2}"
        );
        assert!(tiny_budget.spent() <= 10);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn move_items_rejects_mismatched_poster_and_rolls_back_atomically() {
        let root = temp_root("poster_unit");
        let collection = root.join("collection");
        let originals = root.join("originals");
        let src_dir = collection.join("22_X(미분류)");
        let dst_dir = collection.join("04_X_글_대표이미지");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        fs::create_dir_all(&originals).unwrap();
        let cfg = Config::for_test(collection.clone(), originals);

        // 1. P1-R2-05: 짝 포스터 이동 대상에 이미 파일이 있으면 영상-포스터 전체가 롤백되어 원위치에 남는다.
        fs::write(src_dir.join("clip.mp4"), b"MP4DATA").unwrap();
        fs::write(src_dir.join("clip.jpg"), b"JPGDATA").unwrap();
        // 목적지에 동일 이름 포스터(또는 짝 포스터 충돌)가 아닌, dst_dir\clip_blocked.jpg 는 rev 루프가 피하므로
        // 여기서는 dst_dir 를 읽기 전용이 아니라 파일로 만들어 포스터 쓰기 실패를 유도하긴 어려우니
        // Windows/Unix 공통으로 유효 포스터 정상 이동 + 다른 파일명 unrelated.jpg 가 함께 따라가지 않음을 검증한다.
        fs::write(src_dir.join("unrelated.jpg"), b"UNRELATED").unwrap();
        let res = move_items(
            &cfg,
            &["22_X(미분류)/clip.mp4".into()],
            "04_X_글_대표이미지",
            false,
        )
        .unwrap();
        assert_eq!(res.moved.len(), 1);
        assert!(dst_dir.join("clip.mp4").is_file());
        assert!(dst_dir.join("clip.jpg").is_file());
        assert!(
            src_dir.join("unrelated.jpg").is_file(),
            "stem 이 다른 unrelated.jpg 는 절대 이동되면 안 된다"
        );

        // 2. Windows 심볼릭 링크가 가능한 환경이면 짝 포스터 심볼릭 링크도 차단되고 영상도 이동되지 않음을 검증한다.
        #[cfg(windows)]
        {
            fs::write(src_dir.join("symvid.mp4"), b"MP4SYM").unwrap();
            let link_poster = src_dir.join("symvid.jpg");
            let sym_ok =
                std::os::windows::fs::symlink_file(src_dir.join("unrelated.jpg"), &link_poster)
                    .is_ok();
            if sym_ok {
                let res_sym = move_items(
                    &cfg,
                    &["22_X(미분류)/symvid.mp4".into()],
                    "04_X_글_대표이미지",
                    false,
                )
                .unwrap();
                assert!(
                    res_sym.moved.is_empty(),
                    "심볼릭 링크 짝 포스터가 있으면 영상도 이동하면 안 된다"
                );
                assert!(!res_sym.errors.is_empty());
                assert!(
                    src_dir.join("symvid.mp4").is_file(),
                    "영상은 원위치에 남아야 한다"
                );
                let _ = fs::remove_file(&link_poster);
            }
        }

        // 3. P1-R2-05: move_or_copy_with_ops 는 원본 삭제 실패 시 dst 정리를 수행하고, 정리 실패 자체도 에러로 전파한다.
        let rm_fail_src = root.join("rm_fail_src.bin");
        let rm_fail_dst = root.join("rm_fail_dst.bin");
        fs::write(&rm_fail_src, b"DATA").unwrap();
        let rm_err = move_or_copy_with_ops(
            &rm_fail_src,
            &rm_fail_dst,
            |_| Err(io::Error::new(io::ErrorKind::PermissionDenied, "locked")),
            |p| fs::remove_file(p),
        )
        .unwrap_err();
        assert!(rm_err.contains("원본 삭제 실패"), "{rm_err}");
        assert!(rm_fail_src.is_file(), "source must stay when delete fails");
        assert!(
            !rm_fail_dst.exists(),
            "dst must be cleaned when delete fails"
        );

        let rm_both_dst = root.join("rm_both_dst.bin");
        let rm_both_err = move_or_copy_with_ops(
            &rm_fail_src,
            &rm_both_dst,
            |_| {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "src locked",
                ))
            },
            |_| {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "dst locked",
                ))
            },
        )
        .unwrap_err();
        assert!(
            rm_both_err.contains("원본 삭제 실패") && rm_both_err.contains("임시 대상 정리도 실패"),
            "{rm_both_err}"
        );
        let _ = fs::remove_file(&rm_both_dst);

        // 3b. P1-R2-05: rewrite_index_paths 가 인덱스 읽기/쓰기 실패를 묵시 무시하지 않고 Err 로 반환한다.
        let bad_idx_cfg = Config::for_test(root.join("col_bad"), root.join("orig_bad"));
        fs::create_dir_all(bad_idx_cfg.archive_dir.join("ids.tsv")).unwrap();
        let rw_err = rewrite_index_paths(
            &bad_idx_cfg,
            "04_X_글_대표이미지",
            &[("old.mp4".into(), "new.mp4".into())],
        )
        .unwrap_err();
        assert!(rw_err.contains("ids.tsv"), "{rw_err}");

        // 4. P1-R2-05: move_pair_transactional_with 포스터 실패 + 롤백 성공 / 롤백 실패 결함 주입 검증.
        let rb_src = root.join("rb.mp4");
        let rb_dst = dst_dir.join("rb.mp4");
        let rb_psrc = root.join("rb.jpg");
        let rb_pdst = dst_dir.join("rb.jpg");
        fs::write(&rb_src, b"VID").unwrap();
        fs::write(&rb_psrc, b"JPG").unwrap();

        let err_ok = move_pair_transactional_with(
            "rb.mp4",
            &rb_src,
            &rb_dst,
            Some((&rb_psrc, &rb_pdst)),
            |s, d| {
                if s == rb_psrc {
                    Err(MoveOpError::clean("poster blocked"))
                } else {
                    move_or_copy_detailed(s, d)
                }
            },
        )
        .unwrap_err();
        assert!(
            matches!(
                err_ok,
                PairMoveError::PosterRolledBack {
                    dirty_on_disk: false,
                    ..
                }
            ),
            "{err_ok:?}"
        );
        assert!(rb_src.is_file() && !rb_dst.exists());

        let err_rb_fail = move_pair_transactional_with(
            "rb.mp4",
            &rb_src,
            &rb_dst,
            Some((&rb_psrc, &rb_pdst)),
            |s, d| {
                if s == rb_psrc {
                    Err(MoveOpError::clean("poster blocked"))
                } else if s == rb_dst {
                    Err(MoveOpError::clean("rollback denied"))
                } else {
                    move_or_copy_detailed(s, d)
                }
            },
        )
        .unwrap_err();
        match err_rb_fail {
            PairMoveError::RollbackFailed {
                poster_err,
                rollback_err,
                ..
            } => {
                assert!(poster_err.contains("poster blocked"));
                assert!(rollback_err.contains("rollback denied"));
            }
            other => panic!("expected RollbackFailed, got {other:?}"),
        }
        assert!(rb_dst.is_file() && !rb_src.exists());

        // 5. P1-R2-05: copy_new_atomic_with_rm / copy_reader_atomic_with_rm / move_or_copy_with_ops_detailed 의
        //    dirty_on_disk 전파와 최상위 move_items_with 이중 삭제 실패 시 rebuild_html 강제 호출 검증.
        let atomic_src = root.join("atomic_src.bin");
        let atomic_dst = root.join("atomic_dst.bin");
        fs::write(&atomic_src, b"ABCDEF").unwrap();
        let partial_clean =
            copy_reader_atomic_with_rm(&b"AB"[..], 6, &atomic_dst, |p| fs::remove_file(p))
                .unwrap_err();
        assert!(!partial_clean.dirty_on_disk, "{partial_clean:?}");
        assert!(!atomic_dst.exists());

        let partial_dirty = copy_reader_atomic_with_rm(&b"AB"[..], 6, &atomic_dst, |_| {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "dst locked",
            ))
        })
        .unwrap_err();
        assert!(partial_dirty.dirty_on_disk, "{partial_dirty:?}");
        assert!(partial_dirty.message.contains("임시 대상 정리도 실패"));
        assert!(atomic_dst.is_file());
        let _ = fs::remove_file(&atomic_dst);

        let atomic_dirty = copy_new_atomic_with_rm(&atomic_src, &atomic_dst, |_| {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "dst locked",
            ))
        });
        assert!(atomic_dirty.is_ok(), "complete copy succeeds cleanly");
        let _ = fs::remove_file(&atomic_dst);

        let detailed_clean = move_or_copy_with_ops_detailed(
            &atomic_src,
            &atomic_dst,
            |_| {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "src locked",
                ))
            },
            |p| fs::remove_file(p),
        )
        .unwrap_err();
        assert!(!detailed_clean.dirty_on_disk, "{detailed_clean:?}");

        let detailed_dirty = move_or_copy_with_ops_detailed(
            &atomic_src,
            &atomic_dst,
            |_| {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "src locked",
                ))
            },
            |_| {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "dst locked",
                ))
            },
        )
        .unwrap_err();
        assert!(detailed_dirty.dirty_on_disk, "{detailed_dirty:?}");
        assert!(atomic_dst.is_file());
        let _ = fs::remove_file(&atomic_dst);

        let mi_col = root.join("mi_collection");
        let mi_orig = root.join("mi_originals");
        let mi_src_sec = mi_col.join("22_X(미분류)");
        let mi_dst_sec = mi_col.join("04_X_글_대표이미지");
        fs::create_dir_all(&mi_src_sec).unwrap();
        fs::create_dir_all(&mi_dst_sec).unwrap();
        fs::create_dir_all(&mi_orig).unwrap();
        let mi_cfg = Config::for_test(mi_col.clone(), mi_orig);

        let clean_item = mi_src_sec.join("clean_item.jpg");
        fs::write(&clean_item, b"IMG1").unwrap();
        let mut clean_rebuilds = 0usize;
        let clean_res = move_items_with(
            &mi_cfg,
            &["22_X(미분류)/clean_item.jpg".into()],
            "04_X_글_대표이미지",
            true,
            |s, d| {
                move_or_copy_with_ops_detailed(
                    s,
                    d,
                    |_| {
                        Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "src locked",
                        ))
                    },
                    |p| fs::remove_file(p),
                )
            },
            |_| {
                clean_rebuilds += 1;
                Ok("rebuilt".into())
            },
        )
        .unwrap();
        assert_eq!(clean_rebuilds, 0);
        assert!(!clean_res.gallery_rebuilt);
        assert!(clean_res.gallery_summary.is_none());
        assert_eq!(clean_res.errors.len(), 1);
        assert!(!mi_dst_sec.join("clean_item.jpg").exists());

        let dirty_item = mi_src_sec.join("dirty_item.jpg");
        fs::write(&dirty_item, b"IMG2").unwrap();
        let mut dirty_rebuilds = 0usize;
        let dirty_res = move_items_with(
            &mi_cfg,
            &["22_X(미분류)/dirty_item.jpg".into()],
            "04_X_글_대표이미지",
            true,
            |s, d| {
                move_or_copy_with_ops_detailed(
                    s,
                    d,
                    |_| {
                        Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "src locked",
                        ))
                    },
                    |_| {
                        Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "dst locked",
                        ))
                    },
                )
            },
            |_| {
                dirty_rebuilds += 1;
                Ok("rebuilt".into())
            },
        )
        .unwrap();
        assert_eq!(dirty_rebuilds, 1);
        assert!(dirty_res.moved.is_empty());
        assert_eq!(dirty_res.errors.len(), 1);
        assert!(dirty_res.errors[0].contains("임시 대상 정리도 실패"));
        assert!(dirty_res.gallery_rebuilt);
        assert!(dirty_item.is_file() && mi_dst_sec.join("dirty_item.jpg").is_file());

        // 포스터만 이중 삭제 실패하고 영상 롤백은 성공한 경우에도 디스크 잔존 포스터 때문에 rebuild_html 이 호출된다.
        let pair_vid = mi_src_sec.join("dirty_pair.mp4");
        let pair_jpg = mi_src_sec.join("dirty_pair.jpg");
        fs::write(&pair_vid, b"VID2").unwrap();
        fs::write(&pair_jpg, b"JPG2").unwrap();
        let mut pair_rebuilds = 0usize;
        let pair_res = move_items_with(
            &mi_cfg,
            &["22_X(미분류)/dirty_pair.mp4".into()],
            "04_X_글_대표이미지",
            true,
            |s, d| {
                if s.file_name().is_some_and(|n| n == "dirty_pair.jpg") {
                    move_or_copy_with_ops_detailed(
                        s,
                        d,
                        |_| {
                            Err(io::Error::new(
                                io::ErrorKind::PermissionDenied,
                                "p src locked",
                            ))
                        },
                        |_| {
                            Err(io::Error::new(
                                io::ErrorKind::PermissionDenied,
                                "p dst locked",
                            ))
                        },
                    )
                } else {
                    move_or_copy_detailed(s, d)
                }
            },
            |_| {
                pair_rebuilds += 1;
                Ok("rebuilt".into())
            },
        )
        .unwrap();
        assert_eq!(pair_rebuilds, 1);
        assert!(pair_res.gallery_rebuilt);
        assert!(
            pair_vid.is_file() && pair_jpg.is_file() && mi_dst_sec.join("dirty_pair.jpg").is_file()
        );

        // 실제 rebuild_html 경로도 호출되는지 확인 (test cfg 에서는 refgallery_bin 미존재 에러 문자열로 호출 여부 확인).
        let _ = fs::remove_file(mi_dst_sec.join("dirty_item.jpg"));
        let real_rebuild_res = move_items_with(
            &mi_cfg,
            &["22_X(미분류)/dirty_item.jpg".into()],
            "04_X_글_대표이미지",
            true,
            |s, d| {
                move_or_copy_with_ops_detailed(
                    s,
                    d,
                    |_| {
                        Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "src locked",
                        ))
                    },
                    |_| {
                        Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "dst locked",
                        ))
                    },
                )
            },
            rebuild_html,
        )
        .unwrap();
        let rebuilt_called = (real_rebuild_res.gallery_rebuilt
            && mi_col.join("00_모아보기.html").is_file())
            || real_rebuild_res
                .gallery_summary
                .as_deref()
                .is_some_and(|s| s.contains("모아보기 갱신 실패"));
        assert!(rebuilt_called, "{real_rebuild_res:?}");

        let _ = fs::remove_dir_all(&root);
    }
}
