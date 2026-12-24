//! `refclip-host` 실행 진입점.
//!
//! - 기본(인자 없음 또는 Chrome 이 넘긴 `chrome-extension://…` 인자): Native Messaging stdio 루프
//! - `--check`: 설정·도구(ffmpeg, refgallery, refserve)·구역 상태를 JSON 으로 출력하고 종료

use std::env;
use std::io;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use refclip_host::config::Config;
use refclip_host::gallery::{
    ensure_serve_running, is_serve_running, list_sections, rebuild_html, verify_gallery_session,
};
use refclip_host::media::ffmpeg_available;
use refclip_host::net::{HttpFetcher, UreqClient};
use refclip_host::protocol::{read_frame, write_response, Request, Response};
use refclip_host::store::{
    cleanup_stale_staging, list_unclassified, move_items, recent_saves, save_item,
    save_result_to_json, SaveRequest, SavedIndex,
};

const MAX_CONCURRENT_WORKERS: usize = 6;

struct WorkerGate {
    active: Mutex<usize>,
    cv: Condvar,
}

struct WorkerPermit(Arc<WorkerGate>);

impl Drop for WorkerPermit {
    fn drop(&mut self) {
        let mut n = self.0.active.lock().unwrap_or_else(|e| e.into_inner());
        *n = n.saturating_sub(1);
        self.0.cv.notify_one();
    }
}

fn acquire_worker(gate: &Arc<WorkerGate>, write_failed: &AtomicBool) -> Option<WorkerPermit> {
    let mut n = gate.active.lock().unwrap_or_else(|e| e.into_inner());
    while *n >= MAX_CONCURRENT_WORKERS {
        if write_failed.load(Ordering::Acquire) {
            return None;
        }
        let (guard, _) = gate
            .cv
            .wait_timeout(n, Duration::from_millis(25))
            .unwrap_or_else(|e| e.into_inner());
        n = guard;
    }
    if write_failed.load(Ordering::Acquire) {
        return None;
    }
    *n += 1;
    Some(WorkerPermit(Arc::clone(gate)))
}

fn wait_handles_bounded(
    mut handles: Vec<thread::JoinHandle<()>>,
    write_failed: &AtomicBool,
    abort_grace: Duration,
) {
    // P2-R2-01: 진입 시점에 write_failed=false 여도 대기 중 true 로 전환되면 즉시 제한 대기로 전환한다.
    let mut fail_deadline: Option<Instant> = None;
    loop {
        let mut idx = 0;
        while idx < handles.len() {
            if handles[idx].is_finished() {
                let h = handles.swap_remove(idx);
                let _ = h.join();
            } else {
                idx += 1;
            }
        }
        if handles.is_empty() {
            break;
        }
        if write_failed.load(Ordering::Acquire) {
            let dl = fail_deadline.get_or_insert_with(|| Instant::now() + abort_grace);
            if Instant::now() >= *dl {
                break;
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn dispatch(cfg: &Config, client: &dyn HttpFetcher, req: Request) -> Response {
    let req_id = req.req_id().to_string();
    // 설정 파일이 깨진 상태에서는 기본값 폴더로 흘러가 저장·이동·색인 변경이 일어나지 않게 입구에서 막는다.
    if let Some(reason) = cfg.config_error.as_deref() {
        return Response::err(req_id, format!("설정 오류: {reason}"));
    }
    match req {
        Request::Ping { .. } => {
            let idx = SavedIndex::load(cfg);
            let sections = list_sections(cfg).unwrap_or_default();
            let uncl = list_unclassified(cfg).ok();
            let uncl_x_anchor = sections
                .iter()
                .find(|s| s.dir == cfg.default_x_section)
                .map(|s| s.anchor.as_str())
                .unwrap_or("");
            let uncl_pin_anchor = sections
                .iter()
                .find(|s| s.dir == cfg.default_pin_section)
                .map(|s| s.anchor.as_str())
                .unwrap_or("");
            Response::ok(
                req_id,
                "ready",
                "RefClip Host 연결됨",
                json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "collection_root": cfg.collection_root.to_string_lossy(),
                    "originals_root": cfg.originals_root.to_string_lossy(),
                    "archive_dir": cfg.archive_dir.to_string_lossy(),
                    "refgallery_bin": cfg.refgallery_bin.to_string_lossy(),
                    "default_x_section": cfg.default_x_section,
                    "default_pin_section": cfg.default_pin_section,
                    "unclassified_x_anchor": uncl_x_anchor,
                    "unclassified_pin_anchor": uncl_pin_anchor,
                    "ffmpeg_ok": ffmpeg_available(&cfg.ffmpeg_bin),
                    "refgallery_ok": cfg.refgallery_bin.is_file(),
                    "refserve_running": is_serve_running(cfg),
                    "serve_port": cfg.serve_port,
                    "saved_x_count": idx.x_ids.len(),
                    "saved_pin_count": idx.pin_ids.len(),
                    "unclassified_x_count": uncl.as_ref().map(|u| u.x_count).unwrap_or(0),
                    "unclassified_pin_count": uncl.as_ref().map(|u| u.pin_count).unwrap_or(0),
                    "unclassified_total": uncl.as_ref().map(|u| u.total_count).unwrap_or(0),
                    "sections_count": sections.len(),
                }),
            )
        }
        Request::ListSections { .. } => match list_sections(cfg) {
            Ok(sections) => Response::ok(
                req_id,
                "ok",
                format!("구역 {}개", sections.len()),
                json!({
                    "sections": sections,
                    "default_x_section": cfg.default_x_section,
                    "default_pin_section": cfg.default_pin_section,
                }),
            ),
            Err(e) => Response::err(req_id, e),
        },
        Request::CheckSaved { platform, ids, .. } => {
            let idx = SavedIndex::load(cfg);
            let p = platform.trim().to_ascii_lowercase();
            let saved_ids: Vec<String> = ids
                .into_iter()
                .filter(|id| idx.has_source_id(&p, id))
                .collect();
            Response::ok(
                req_id,
                "ok",
                format!("{}건 이미 저장됨", saved_ids.len()),
                json!({ "saved_ids": saved_ids }),
            )
        }
        Request::SaveItem {
            platform,
            source_url,
            source_id,
            author,
            title,
            ko_name,
            en_name,
            section,
            force,
            rebuild_html,
            media,
            ..
        } => {
            let save_req = SaveRequest {
                platform,
                source_url,
                source_id,
                author,
                title,
                ko_name,
                en_name,
                section,
                force,
                rebuild_html: rebuild_html.unwrap_or(true),
                media,
            };
            match save_item(cfg, client, save_req) {
                Ok(res) => Response::ok(
                    req_id,
                    res.status.clone(),
                    res.message.clone(),
                    save_result_to_json(&res),
                ),
                Err(e) => Response::err(req_id, e),
            }
        }
        Request::RecentSaves { limit, .. } => {
            let items = recent_saves(cfg, limit.unwrap_or(20).min(100));
            Response::ok(
                req_id,
                "ok",
                format!("최근 {}건", items.len()),
                json!({ "items": items }),
            )
        }
        Request::OpenGallery { section_anchor, .. } => match ensure_serve_running(cfg) {
            Ok((base_url, started)) => {
                let url = match section_anchor.as_deref().filter(|s| !s.is_empty()) {
                    Some(a) => format!("{base_url}#{a}"),
                    None => base_url,
                };
                Response::ok(
                    req_id,
                    "ok",
                    if started {
                        "모아보기 서버를 시작했습니다"
                    } else {
                        "모아보기 준비됨"
                    },
                    json!({ "url": url, "started_server": started }),
                )
            }
            Err(e) => Response::err(req_id, e),
        },
        Request::RebuildGallery { .. } => match rebuild_html(cfg) {
            Ok(summary) => Response::ok(
                req_id,
                "ok",
                "모아보기 HTML 을 갱신했습니다",
                json!({ "gallery_summary": summary }),
            ),
            Err(e) => Response::err(req_id, e),
        },
        Request::ListUnclassified { .. } => match list_unclassified(cfg) {
            Ok(report) => Response::ok(
                req_id,
                "ok",
                format!("미분류 {}건", report.total_count),
                serde_json::to_value(report).unwrap_or_else(|_| json!({})),
            ),
            Err(e) => Response::err(req_id, e),
        },
        Request::MoveItems {
            items,
            target_section,
            rebuild_html,
            ..
        } => match move_items(cfg, &items, &target_section, rebuild_html.unwrap_or(true)) {
            Ok(res) => {
                let (status, msg) = if !res.moved.is_empty() {
                    (
                        "moved",
                        format!("{}건 이동 완료 → {}", res.moved.len(), res.target_section),
                    )
                } else if res.errors.is_empty() && res.skipped > 0 {
                    (
                        "noop",
                        format!("이미 {} 폴더에 있습니다", res.target_section),
                    )
                } else {
                    (
                        "error",
                        res.errors
                            .first()
                            .cloned()
                            .unwrap_or_else(|| "이동할 수 있는 항목이 없습니다".into()),
                    )
                };
                Response::ok(
                    req_id,
                    status,
                    msg,
                    serde_json::to_value(res).unwrap_or_else(|_| json!({})),
                )
            }
            Err(e) => Response::err(req_id, e),
        },
        Request::VerifyGallerySession {
            session_token,
            port,
            ..
        } => match verify_gallery_session(cfg, &session_token, port) {
            Ok(()) => Response::ok(
                req_id,
                "ok",
                "갤러리 세션 검증됨",
                json!({ "verified": true }),
            ),
            Err(e) => Response::err(req_id, e),
        },
    }
}

/// 동시 멀티스레드 Native Messaging 루프:
/// 대용량 영상(100MB+)을 받는 동안에도 다른 항목 저장·중복 확인·상태 조회·파일 이동이 막히지 않는다!
fn run_stdio_loop(cfg: &Config) -> ExitCode {
    let _ = cleanup_stale_staging(cfg);
    let cfg = Arc::new(cfg.clone());
    let out_lock = Arc::new(Mutex::new(io::stdout()));
    let write_failed = Arc::new(AtomicBool::new(false));
    let gate = Arc::new(WorkerGate {
        active: Mutex::new(0),
        cv: Condvar::new(),
    });
    let (tx, rx) = std::sync::mpsc::sync_channel::<Option<Result<Vec<u8>, String>>>(32);
    let _stdin_thread = thread::spawn(move || {
        let stdin = io::stdin();
        let mut reader = stdin.lock();
        loop {
            match read_frame(&mut reader) {
                Ok(Some(buf)) => {
                    if tx.send(Some(Ok(buf))).is_err() {
                        break;
                    }
                }
                Ok(None) => {
                    let _ = tx.send(None);
                    break;
                }
                Err(e) => {
                    let _ = tx.send(Some(Err(e.to_string())));
                    break;
                }
            }
        }
    });
    let mut handles = Vec::new();

    loop {
        if write_failed.load(Ordering::Acquire) {
            break;
        }
        let raw = match rx.recv_timeout(std::time::Duration::from_millis(25)) {
            Ok(Some(Ok(buf))) => buf,
            Ok(None) => break,
            Ok(Some(Err(e))) => {
                let resp = Response::err("", format!("프레임 읽기 오류: {e}"));
                if let Ok(mut w) = out_lock.lock() {
                    let _ = write_response(&mut *w, &resp);
                }
                return ExitCode::from(1);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };

        let req = match serde_json::from_slice::<Request>(&raw) {
            Ok(r) => r,
            Err(e) => {
                let resp = Response::err("", format!("요청 JSON 해석 실패: {e}"));
                match out_lock.lock() {
                    Ok(mut w) => {
                        if write_response(&mut *w, &resp).is_err() {
                            write_failed.store(true, Ordering::Release);
                            gate.cv.notify_all();
                            break;
                        }
                    }
                    Err(_) => {
                        write_failed.store(true, Ordering::Release);
                        gate.cv.notify_all();
                        break;
                    }
                }
                continue;
            }
        };

        // 완료된 스레드 핸들 정리
        handles.retain(|h: &thread::JoinHandle<()>| !h.is_finished());

        let Some(permit) = acquire_worker(&gate, &write_failed) else {
            break;
        };
        let cfg_c = Arc::clone(&cfg);
        let out_c = Arc::clone(&out_lock);
        let wf_c = Arc::clone(&write_failed);
        let gate_c = Arc::clone(&gate);
        handles.push(thread::spawn(move || {
            let _permit = permit;
            if wf_c.load(Ordering::Acquire) {
                return;
            }
            let client = UreqClient::new(cfg_c.allow_loopback_http);
            let resp = dispatch(&cfg_c, &client, req);
            match out_c.lock() {
                Ok(mut w) => {
                    if write_response(&mut *w, &resp).is_err() {
                        wf_c.store(true, Ordering::Release);
                        gate_c.cv.notify_all();
                    }
                }
                Err(_) => {
                    wf_c.store(true, Ordering::Release);
                    gate_c.cv.notify_all();
                }
            }
        }));
    }

    wait_handles_bounded(handles, &write_failed, Duration::from_millis(200));
    if write_failed.load(Ordering::Acquire) {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn main() -> ExitCode {
    let cfg = Config::from_env();
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "--check") {
        let client = UreqClient::new(cfg.allow_loopback_http);
        let resp = dispatch(
            &cfg,
            &client,
            Request::Ping {
                req_id: "cli-check".into(),
            },
        );
        if let Ok(s) = serde_json::to_string_pretty(&resp) {
            println!("{s}");
        }
        return if resp.ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        };
    }
    if args.iter().any(|a| a == "--list-sections") {
        let client = UreqClient::new(cfg.allow_loopback_http);
        let resp = dispatch(
            &cfg,
            &client,
            Request::ListSections {
                req_id: "cli-sections".into(),
            },
        );
        if let Ok(s) = serde_json::to_string_pretty(&resp) {
            println!("{s}");
        }
        return if resp.ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        };
    }

    run_stdio_loop(&cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acquire_worker_aborts_promptly_on_write_failed() {
        let gate = Arc::new(WorkerGate {
            active: Mutex::new(0),
            cv: Condvar::new(),
        });
        let write_failed = Arc::new(AtomicBool::new(false));
        let mut held = Vec::new();
        for _ in 0..MAX_CONCURRENT_WORKERS {
            held.push(acquire_worker(&gate, &write_failed).expect("slot available"));
        }
        let gate_bg = Arc::clone(&gate);
        let wf_bg = Arc::clone(&write_failed);
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(35));
            wf_bg.store(true, Ordering::Release);
            gate_bg.cv.notify_all();
        });
        let start = Instant::now();
        let next = acquire_worker(&gate, &write_failed);
        assert!(next.is_none(), "must abort waiting when stdout broke");
        assert!(start.elapsed() < Duration::from_millis(400));
        let _ = trigger.join();
        drop(held);
    }

    #[test]
    fn wait_handles_bounded_skips_stalled_workers_when_write_failed() {
        let wf = AtomicBool::new(true);
        let stalled = thread::spawn(|| thread::sleep(Duration::from_secs(3)));
        let start = Instant::now();
        wait_handles_bounded(vec![stalled], &wf, Duration::from_millis(60));
        assert!(
            start.elapsed() < Duration::from_millis(400),
            "bounded wait must not block on stalled workers"
        );
    }

    #[test]
    fn wait_handles_bounded_switches_to_bounded_on_late_write_failed() {
        // P2-R2-01: 진입 시점 false -> 대기 중 true 전환 시 무제한 join 으로 빠지지 않아야 한다.
        let wf = Arc::new(AtomicBool::new(false));
        let wf_bg = Arc::clone(&wf);
        let stalled = thread::spawn(|| thread::sleep(Duration::from_secs(3)));
        let flipper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(35));
            wf_bg.store(true, Ordering::Release);
        });
        let start = Instant::now();
        wait_handles_bounded(vec![stalled], &wf, Duration::from_millis(60));
        assert!(
            start.elapsed() < Duration::from_millis(400),
            "false->true transition during shutdown must stay bounded"
        );
        let _ = flipper.join();
    }
}
