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
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::config::{now_kst_date_and_iso, Config};
use crate::gallery::{list_sections, rebuild_html, resolve_section_dir};
use crate::media::{extract_video_poster, remux_hls_to_mp4, sniff_file, FileFormat};
use crate::naming::{build_ko_en, choose_unique_stem, clean_segment};
use crate::net::{fetch_with_retry, url_allowed, FetchKind, HttpFetcher};
use crate::pin_resolver::{extract_pin_id, resolve_pinterest_post};
use crate::protocol::{IncomingMedia, RecentEntry};
use crate::x_resolver::{extract_tweet_id, resolve_x_post};

const LOCK_TIMEOUT_MS: u64 = 15_000;
const STALE_LOCK_SECS: u64 = 120;
const STALE_STAGING_SECS: u64 = 3_600;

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

    for (idx, item) in resolved.media.iter().enumerate() {
        match stage_one_media(cfg, client, &stage_dir, idx + 1, item) {
            Ok(asset) => staged.push(asset),
            Err(e) => errors.push(format!("미디어 #{}: {e}", idx + 1)),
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
                choose_unique_stem(&section_dir, &ko, &en, &idx_suffix, &reserve_exts);
            let dest_primary = &dest_paths[0];
            copy_new_atomic(&orig_primary, dest_primary)?;
            created_collection_paths.push(dest_primary.clone());
            let dest_primary_str = dest_primary.to_string_lossy().into_owned();
            collection_files.push(dest_primary_str.clone());
            sha256_entries.push((asset.sha256.clone(), dest_primary_str));
            media_urls.push(asset.source_media_url.clone());

            if let Some((orig_p, _)) = orig_poster {
                let dest_poster = &dest_paths[1];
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

fn stage_one_media(
    cfg: &Config,
    client: &dyn HttpFetcher,
    stage_dir: &Path,
    idx: usize,
    item: &IncomingMedia,
) -> Result<StagedAsset, String> {
    if item.kind.is_video_like() {
        let mut urls = Vec::new();
        if !item.url.is_empty() {
            urls.push(item.url.as_str());
        }
        for u in &item.fallback_urls {
            if !u.is_empty() {
                urls.push(u.as_str());
            }
        }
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
                }
            }
        }

        if downloaded_fmt.is_none() {
            if let Some(hls) = item.hls_url.as_deref().filter(|s| !s.is_empty()) {
                if !url_allowed(hls, cfg.allow_loopback_http) {
                    return Err(format!("허용되지 않은 HLS 호스트: {hls}"));
                }
                let hls_out = stage_dir.join(format!("item_{idx:02}.mp4"));
                remux_hls_to_mp4(&cfg.ffmpeg_bin, hls, &hls_out)?;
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
        let mut urls = Vec::new();
        if !item.url.is_empty() {
            urls.push(item.url.as_str());
        }
        for u in &item.fallback_urls {
            if !u.is_empty() {
                urls.push(u.as_str());
            }
        }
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
    let (status, file) = fetch_with_retry(client, url, FetchKind::Media, &mut || {
        File::create(&part_clone).map_err(|e| format!("임시 파일 생성 실패: {e}"))
    })?;
    drop(file);
    if status != 200 {
        let _ = fs::remove_file(&part);
        return Err(format!("HTTP {status}"));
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
    let fallback = parent.join(format!("{base}_{}", std::process::id()));
    fs::create_dir_all(&fallback).map_err(|e| format!("원본 폴더 생성 실패: {e}"))?;
    Ok(fallback)
}

fn move_or_copy(src: &Path, dst: &Path) -> Result<(), String> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            copy_new_atomic(src, dst)?;
            let _ = fs::remove_file(src);
            Ok(())
        }
    }
}

fn copy_new_atomic(src: &Path, dst: &Path) -> Result<(), String> {
    let want = fs::metadata(src)
        .map_err(|e| format!("원본 크기 확인 실패: {e}"))?
        .len();
    let mut inp = File::open(src).map_err(|e| format!("원본 열기 실패: {e}"))?;
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|e| format!("대상 파일 생성 실패 {}: {e}", dst.display()))?;
    let res = io::copy(&mut inp, &mut out).and_then(|n| out.sync_all().map(|_| n));
    drop(out);
    match res {
        Ok(n) if n == want => Ok(()),
        Ok(n) => {
            let _ = fs::remove_file(dst);
            Err(format!("복사 크기 불일치 ({n} != {want})"))
        }
        Err(e) => {
            let _ = fs::remove_file(dst);
            Err(format!("복사 실패: {e}"))
        }
    }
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
    if rel_items.is_empty() {
        return Err("이동할 항목이 없습니다".into());
    }
    let (target_rel, target_dir) = resolve_section_dir(cfg, target_section)?;
    let _lock = LockGuard::acquire(&cfg.archive_dir)?;

    let mut moved = Vec::new();
    let mut skipped = 0usize;
    let mut errors = Vec::new();
    let mut path_rewrites: Vec<(String, String)> = Vec::new();

    for raw_rel in rel_items {
        let norm = raw_rel.trim().replace('\\', "/");
        let norm = norm.trim_start_matches('/');
        if norm.is_empty() {
            continue;
        }
        let segs: Vec<&str> = norm.split('/').collect();
        if segs.len() < 2
            || segs.iter().any(|s| {
                s.is_empty()
                    || *s == "."
                    || *s == ".."
                    || s.starts_with('_')
                    || s.contains([':', '\\', '\0'])
            })
        {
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
        let Some(file_name_os) = src_path.file_name() else {
            continue;
        };
        let file_name = file_name_os.to_string_lossy().into_owned();
        if src_path.parent() == Some(target_dir.as_path()) {
            skipped += 1;
            continue;
        }

        // 영상이면 같은 폴더의 짝 포스터 이미지도 찾아 함께 이동
        let poster_src = if is_vid_ext(&file_name) {
            let stem = stem_of(&file_name);
            let parent = src_path.parent().unwrap_or(&cfg.collection_root);
            ["jpg", "jpeg", "png", "webp", "avif"]
                .iter()
                .map(|ext| parent.join(format!("{stem}.{ext}")))
                .find(|p| p.is_file())
        } else {
            None
        };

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
        if let Err(e) = move_or_copy(&src_path, &dest_main) {
            errors.push(format!("{file_name}: {e}"));
            continue;
        }
        let mut moved_poster = false;
        if let (Some(psrc), Some(pext)) = (poster_src, poster_ext) {
            let pdst = target_dir.join(format!("{dest_stem}.{pext}"));
            if move_or_copy(&psrc, &pdst).is_ok() {
                moved_poster = true;
            }
        }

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
        rewrite_index_paths(cfg, &target_rel, &path_rewrites);
    }

    drop(_lock);

    let (gallery_rebuilt, gallery_summary) = if rebuild && !moved.is_empty() {
        match rebuild_html(cfg) {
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

fn paths_match(a: &str, b: &str) -> bool {
    let na = a.trim().replace('/', "\\");
    let nb = b.trim().replace('/', "\\");
    if cfg!(windows) {
        na.eq_ignore_ascii_case(&nb)
    } else {
        na == nb
    }
}

fn rewrite_index_paths(cfg: &Config, target_section: &str, rewrites: &[(String, String)]) {
    let _write_guard = index_lock().write().unwrap_or_else(|e| e.into_inner());
    let ids_path = cfg.archive_dir.join("ids.tsv");
    if let Ok(text) = fs::read_to_string(&ids_path) {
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
            let _ = write_atomic(&ids_path, body.as_bytes());
        }
    }

    let hashes_path = cfg.archive_dir.join("hashes.tsv");
    if let Ok(text) = fs::read_to_string(&hashes_path) {
        let mut changed = false;
        let mut out_lines = Vec::new();
        for line in text.lines() {
            if let Some((h, p)) = line.split_once('\t') {
                if let Some((_, new_p)) = rewrites.iter().find(|(old_p, _)| paths_match(old_p, p)) {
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
            let _ = write_atomic(&hashes_path, body.as_bytes());
        }
    }
}
