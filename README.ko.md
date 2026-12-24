<div align="center">

# RefClip

**X(트위터) · 핀터레스트 원본 이미지·영상 원클릭 수집 + 오프라인 스튜디오 갤러리 (Chrome MV3 + Rust Native Host + Zero-Dep Rust Gallery)**

탭을 열고, 원본 주소를 찾고, HLS(`.m3u8`) 영상을 따로 받고, 폴더를 정리하는 반복 작업을 없애기 위해 만든 **100% 로컬 전용 래퍼런스 수집·관리 시스템**입니다. 피드 위에서 **120fps GPU 오버레이 피커**로 여러 장을 한 번에 고르면, 원본 파일과 메타데이터를 SSD에 원자적으로 보관하고, **5,000장 이상도 쾌적한 단일 HTML 스튜디오 갤러리**를 즉시 갱신합니다.

[![CI](https://github.com/wndi1130-dot/refclip/actions/workflows/ci.yml/badge.svg)](https://github.com/wndi1130-dot/refclip/actions/workflows/ci.yml)
![Rust](https://img.shields.io/badge/Rust-Native%20Host%20%2B%20Zero--Dep%20Gallery-orange?logo=rust)
![Chrome MV3](https://img.shields.io/badge/Chrome%20%2F%20Edge-Manifest%20V3-4285F4?logo=googlechrome&logoColor=white)
![Tests](https://img.shields.io/badge/Tests-194%2F194%20Passing-4ade80)
![Local-First](https://img.shields.io/badge/Cloud%20%2F%20Telemetry-Zero-ffd45e)
![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)

[English README](README.md) · [아키텍처](#아키텍처) · [빠른 시작](#빠른-시작) · [AI 자동 분류 흐름](#원클릭-ai-자동-분류-워크플로) · [설계 결정 (DECISIONS.md)](DECISIONS.md) · [보안 (SECURITY.md)](SECURITY.md)

</div>

---

## 화면 미리보기

### 1. 비차단 GPU 오버레이 피커 (X · 핀터레스트)
피드에서 **`Alt+S`** (또는 우측 미니 런처)를 누르면 모든 이미지·영상 위에 선택 박스가 뜹니다. 대용량 영상이 백그라운드에서 저장되는 중에도 기다리지 않고 다음 항목을 계속 골라 저장할 수 있습니다.

<p align="center">
  <img src="docs/demo-picker.png" alt="RefClip 비차단 GPU 오버레이 피커" width="100%">
</p>

### 2. Zero-Dependency 스튜디오 갤러리 (`00_모아보기.html`)
외부 크레이트 0개의 순수 Rust `refgallery.exe`(**414 KiB**)가 단일 HTML을 생성하고 `refserve.exe`(**344 KiB**)가 로컬 `127.0.0.1:5191`에서 HTTP `206` Range 스트리밍으로 서빙합니다. 접힘형 폴더 사이드바, 실시간 검색(`/`), 4/5/6열 밀도 전환, 전체화면 라이트박스(`←`/`→`/`C`/`Space`), 1클릭 디스크 경로 복사, **드래그-드롭 실제 폴더 이동 및 실행 취소**를 지원합니다.

<p align="center">
  <img src="docs/demo-gallery.png" alt="RefClip 스튜디오 갤러리" width="100%">
</p>

### 3. 확장 팝업 & `✦ 미분류 분류하기`
<p align="center">
  <img src="docs/demo-popup.png" alt="RefClip 확장 팝업" width="560">
</p>

---

## 실측 성능 및 품질 지표

| 구성 요소 | 실측 크기 / 수치 | 기술 세부 사항 |
|---|---:|---|
| **Native Host (`refclip-host.exe`)** | **2.40 MiB** (`2,514,944 B`) | Rust (`ureq` + `rustls`, LTO, strip), 6워커 동시 stdio 멀티플렉싱 |
| **스튜디오 갤러리 (`refgallery.exe`)** | **414 KiB** (`423,936 B`) | **외부 Cargo 의존성 0개** (순수 Rust `std`), PID 고유 임시파일 원자적 교체 |
| **로컬 Range 서버 (`refserve.exe`)** | **344 KiB** (`352,256 B`) | **외부 Cargo 의존성 0개**, `127.0.0.1:5191` 전용, HTTP `206` 영상 구간 탐색 |
| **자동화 테스트 스위트** | **194 / 194 통과** | `gallery` **116개**(실제 헤드리스 Chrome 31항목 포함) · `native` **68개**(10스레드 NTFS 스트레스·`ffmpeg` HLS 리먹싱 포함) · 확장 JS **10개** |
| **동시성·NTFS 안전성** | **오류 0건 · 잔여 `.tmp` 0건** | `INDEX_RWLOCK` + `REBUILD_MUTEX` + Windows 공유 위반 rename 재시도 |
| **실사용 검증 규모** | **5,446장 · 영상 329개** | 단일 HTML 원자적 재생성 < 0.4초 |
| **클라우드 / 계정 / 텔레메트리** | **없음 (Zero)** | 100% 로컬 SSD 저장 + 엄격한 HTTPS CDN 호스트 화이트리스트 |

---

## 아키텍처

<p align="center">
  <img src="docs/architecture.svg" alt="RefClip 시스템 아키텍처" width="100%">
</p>

### 핵심 설계 포인트

1. **원본 화질 우선 확보**:
   - `MAIN` 월드 `page-hook.js`가 X GraphQL/Relay 응답(`media_entities2`, `extended_entities`, 인용·아티클 미디어)과 핀터레스트 핀 JSON을 포착하고, React Fiber 탐색 및 `webRequest` 스트림 스니핑을 폴백으로 결합합니다.
   - 이미지는 `?name=orig`(X), `/originals/`(핀터레스트)로 승격하며, CMAF 초기화 조각(`/0/0/`, `.m4s`, 4 KiB 미만)은 자동 차단합니다.
   - HLS(`.m3u8`) 영상은 `ffmpeg`로 무손실 `.mp4` 리먹싱하고, 포스터 이미지가 없으면 첫 프레임을 자동 추출해 갤러리에서 영상+포스터 1:1 짝을 맞춥니다.
2. **이중 로컬 보관 + 3중 실파일 중복 검사**:
   - **원본 영구 보관 (`originals/refclip/<platform>/<YYYY-MM>/<key>/`)**: 원본 미디어, `meta.json`, `ids.tsv`, `hashes.tsv` 보존.
   - **모음 폴더 (`collection/<section>/`)**: 신규 저장은 `22_X(미분류)` / `23_핀터레스트(미분류)`에 `create_new(true)`(덮어쓰기 금지)로 배치하고 매직 바이트로 실제 확장자를 검증·교정합니다.
   - **실파일 검증 중복 방지**: 글/핀 ID + 파일명 스캔 + SHA-256을 검사할 때 `Path::is_file()`로 디스크 실재 여부를 확인해, 사용자가 지운 파일이 "유령 중복"으로 남지 않습니다.
3. **가상 상태 머신 기반 동시성·복구 하드닝**:
   - Rust `refclip-host`는 6개 워커 스레드로 병렬 다운로드하며, `INDEX_RWLOCK`·`REBUILD_MUTEX`·PID 고유 `.tmp` 파일·Windows NTFS rename 재시도로 동시 저장과 리빌드 경합을 제거했습니다.
   - 비정상 종료 시 남은 `.staging/*` 잔여물은 시작 시 자동 청소하고, 연속 저장 디바운스 대기 중 **모아보기 열기**를 누르면 열기 직전 즉시 HTML을 플러시합니다.

---

## 원클릭 AI 자동 분류 워크플로

탐색 중에는 분류 고민 없이 미분류 폴더(`22_X(미분류)`, `23_핀터레스트(미분류)`)에 빠르게 모아 두고, 쌓였을 때 한 번에 정리할 수 있습니다.

1. 확장 팝업의 **`✦ 미분류 분류하기`** (또는 스튜디오 갤러리 상단의 **`✦ AI 분류`**) 버튼을 클릭합니다.
2. 현재 미분류 파일 경로·영상 포스터 정보·메타데이터·기존 폴더 설명을 묶은 프롬프트가 클립보드에 자동 복사됩니다.
3. 시각 인식이 가능한 AI 에이전트(Claude Code, Codex, Antigravity, Gemini CLI 등)에 `Ctrl+V` 하면, AI가 각 이미지·포스터를 직접 보고 알맞은 폴더로 이동(중복 방지 ID 유지 + 영상·포스터 동반 이동)하고 `ids.tsv`·`hashes.tsv`·`00_모아보기.html`까지 갱신해 줍니다.

---

## 빠른 시작

### 준비물
- **Windows 10/11** + Chrome 또는 Edge
- **Rust 툴체인** ([rustup.rs](https://rustup.rs))
- **`ffmpeg`** (`winget install Gyan.FFmpeg` — HLS 영상 리먹싱 및 자동 포스터 추출용)

### 1. 클론 및 올인원 설치

```powershell
git clone https://github.com/wndi1130-dot/refclip.git
cd refclip

# gallery(refgallery/refserve) + native(refclip-host) 빌드,
# 로컬 refclip.config.json 생성, Chrome/Edge Native Messaging 등록(관리자 권한 불필요), --check 자가 점검:
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

원하는 SSD 경로를 직접 지정할 수도 있습니다:

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 `
  -CollectionRoot "D:\References\Collection" `
  -OriginalsRoot "D:\References\Originals"
```

### 2. 크롬 / 엣지 확장 로드

1. 주소창에 `chrome://extensions` (또는 `edge://extensions`) 입력
2. 오른쪽 위 **개발자 모드** 켜기
3. **압축해제된 확장 프로그램을 로드합니다** 클릭 → 저장소 안의 `extension/` 폴더 선택
4. 고정 확장 ID(`daldnechcmdcfdblgjdifhpiiepofeaa`)로 Native Host에 즉시 연결됩니다.

---

## 라이선스

[MIT License](LICENSE)로 배포됩니다.
