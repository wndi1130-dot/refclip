<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/brand/hero-dark.svg">
  <img src=".github/brand/hero-light.svg" alt="RefClip. X와 핀터레스트 원본을 내 디스크로 모으는 도구. 높이가 들쭉날쭉한 타일 피드에서 고른 타일만 빠져나와 한 줄로 가지런히 늘어선 그림." width="100%">
</picture>

# RefClip

[![CI](https://github.com/wndi1130-dot/refclip/actions/workflows/ci.yml/badge.svg)](https://github.com/wndi1130-dot/refclip/actions/workflows/ci.yml)

X(트위터)나 핀터레스트에서 레퍼런스를 모으려면 글을 하나씩 열어 원본 이미지 주소를 찾아야 하고, 영상은 스트림이라 받기도 번거로웠음. 그래서 피드 위에서 이미지와 영상을 여러 개 골라 원본 그대로 내 드라이브에 저장하게 만들었음. 모은 파일은 내 컴퓨터에 있는 갤러리 페이지에서 찾고 정리함. 클라우드 서비스나 계정은 필요 없고, 텔레메트리도 보내지 않음.

[내려받기](https://github.com/wndi1130-dot/refclip/releases/tag/v1.0.0) · [구조 문서](docs/architecture.md) · [설계 결정](DECISIONS.md) · [보안](SECURITY.md) · [English](README.md)

![피드 위의 RefClip 선택기. 고른 카드에 테두리와 번호가 붙고, 막대에서 원본을 저장하는 모습](docs/demo-picker.png)

## 할 수 있는 것

| | |
|---|---|
| 선택기 | X나 핀터레스트에서 `Alt+S`를 누르고 카드를 눌러 고른 다음 저장함. 큰 영상을 받는 동안에도 계속 고를 수 있음. |
| 원본 | 이미지는 원본 크기로 받음(X는 `?name=orig`, 핀터레스트는 `/originals/`). HLS(`.m3u8`) 영상은 `ffmpeg`로 `.mp4`에 옮겨 담음. |
| 보관 | 원본 보관함에 `meta.json`(작성자, 출처 주소, SHA-256)과 같이 한 벌, 모음 폴더에 한 벌을 둠. 있던 파일은 덮어쓰지 않고, 같은 걸 또 저장하면 ID와 해시로 알아챔. |
| 갤러리 | `127.0.0.1:5191`에서 여는 `00_모아보기.html`. 폴더 사이드바, `/` 검색, 라이트박스가 있고, 끌어다 놓아 옮긴 것도 되돌릴 수 있음. |
| Rust 부분 | `refclip-host`는 Native Messaging 호스트이고 한 번에 6개까지 나눠 받음. `refgallery`와 `refserve`는 외부 크레이트를 안 씀. |
| 시험 | Windows CI에서 194개 통과(gallery 116, native 호스트 68, 확장 JS 10) |

![폴더 사이드바와 저장한 레퍼런스가 격자로 보이는 RefClip 스튜디오 갤러리](docs/demo-gallery.png)

## 시작하기

Windows 10이나 11, Chrome이나 Edge, [Rust 툴체인](https://rustup.rs)이 있어야 하고, `ffmpeg`가 `PATH`에 잡혀 있어야 함(예: `winget install Gyan.FFmpeg`).

```powershell
git clone https://github.com/wndi1130-dot/refclip.git
cd refclip
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

설치 스크립트가 `refgallery`, `refserve`, `refclip-host`를 빌드해 `bin\`에 넣고 `bin\refclip.config.json`을 만듦. 그다음 Chrome과 Edge에 Native Messaging 호스트를 내 사용자 계정으로 등록하고(관리자 권한 필요 없음) `refclip-host --check`로 한 번 점검함. 파일을 다른 드라이브에 두고 싶으면 이렇게 돌리면 됨.

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 `
  -CollectionRoot "D:\References\Collection" `
  -OriginalsRoot "D:\References\Originals"
```

Rust 빌드를 건너뛰고 싶으면 [v1.0.0 릴리스](https://github.com/wndi1130-dot/refclip/releases/tag/v1.0.0)에 올려 둔 Windows x86_64 압축 파일을 풀고 `install.ps1 -SkipBuild`를 실행하면 됨. 다만 이 릴리스는 2026-11-28에 만든 거라 2026-12-24에 합친 수정이 빠져 있음. 최신판을 쓰려면 `main`에서 빌드해야 함.

그다음 확장을 불러옴.

1. `chrome://extensions`(또는 `edge://extensions`)를 열고 **개발자 모드**를 켬.
2. **압축해제된 확장 프로그램을 로드합니다**를 눌러 `extension/` 폴더를 고름.
3. 확장 ID가 `daldnechcmdcfdblgjdifhpiiepofeaa`로 고정돼 있어서 `com.refclip.host`를 알아서 찾아 붙음.

옵션 없이 설치하면 `~/RefClip/collection`과 `~/RefClip/originals`에 저장함. 위치는 환경 변수나 설정 파일로 바꿀 수 있음([docs/development.md](docs/development.md#configuration)). 등록을 지우려면 `uninstall.ps1`을 돌리면 됨.

## 돌아가는 방식

```mermaid
flowchart LR
  F[X 또는 핀터레스트 피드] --> E[확장 선택기]
  E -- Native Messaging --> H[refclip-host]
  H --> A[원본 보관: 원본 + meta.json]
  H --> C[모음 폴더]
  C --> G[refgallery: 00_모아보기.html]
  G --> S[refserve, 127.0.0.1:5191]
```

1. X와 핀터레스트가 이미 불러온 미디어 정보를 페이지 스크립트가 읽고, 확장이 주소마다 원본 크기로 바꿈.
2. `refclip-host`는 허용 목록에 든 X·핀터레스트 미디어 호스트에서만 HTTPS로 받음. 파일 앞머리 바이트를 보고 진짜 형식인지 확인한 다음 두 벌을 씀.
3. 새로 저장한 파일은 미분류 폴더인 `22_X(미분류)`나 `23_핀터레스트(미분류)`로 들어가고, 갤러리 페이지도 새로 만듦.

미분류 폴더가 차면 팝업의 **미분류 분류하기** 버튼을 누름. 미분류 파일 목록과 지금 있는 폴더를 담은 프롬프트가 클립보드에 복사되는데, 이걸 이미지를 볼 수 있는 AI 코딩 에이전트에 붙여 넣으면 에이전트가 파일을 옮겨 줌. RefClip이 직접 AI 서비스를 부르는 일은 없음. 자세한 흐름은 [docs/architecture.md](docs/architecture.md)에 적어 두었음.

## 못 하는 것

- Windows에서만 돌아감. `install.ps1`이 호스트 등록을 Windows 레지스트리(HKCU)에 쓰고, CI도 Windows에서만 돌림.
- X와 핀터레스트만 되고, 두 사이트가 지금 미디어를 내주는 방식에 기대고 있음. 사이트가 페이지 데이터를 바꾸면 코드를 고칠 때까지 못 받을 수 있음.
- 확장은 이 저장소에서 압축 해제한 채로 불러와야 함. Chrome 웹 스토어에는 안 올렸음.
- 갤러리 서버는 루프백 주소에서만 듣고 있음. 네트워크로 여럿이 같이 쓰라고 만든 게 아님.
- 화면 문구는 거의 한국어임.

## 더 보기

- [docs/architecture.md](docs/architecture.md): 처음부터 끝까지의 흐름, 직접 잰 실행 파일 크기와 규모, 저장소 구성(영어)
- [docs/development.md](docs/development.md): CI 검사를 내 컴퓨터에서 돌리는 법, 설정을 읽는 순서(영어)
- [DECISIONS.md](DECISIONS.md): 네이티브 호스트를 고른 이유, 오버레이 설계, 동시 저장 문제를 막은 방법
- [SECURITY.md](SECURITY.md): 위협 모델, SSRF 허용 목록, 취약점 알리는 법

## 라이선스

MIT. Copyright (c) 2026 wndi1130-dot. 전문은 [LICENSE](LICENSE)에 있음.

<sub>[귀제비](https://wndi1130-dot.github.io/)가 만들었음</sub>
