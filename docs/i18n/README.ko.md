---
name: deskdive
description: Linux, macOS, Windows용 네이티브 Rust 오픈소스 OpenAI Skydive 대안. 기존 코딩 에이전트 구독을 그대로 재사용하며 25 MiB 이하 단일 바이너리.
---

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/deskdive-logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../../assets/deskdive-logo-light.png">
  <img alt="DeskDive" src="../../assets/deskdive-logo-light.png" width="260">
</picture>

<p><strong>OpenAI Skydive의 네이티브 Rust 오픈소스 대안. 25 MiB 이하 단일 바이너리로 사용 중인 코딩 에이전트나 모델에 데스크톱 제어 기능을 더합니다.</strong></p>

<p><a href="../../README.md">English</a> | <a href="../../README.zh-CN.md">简体中文</a> | <a href="../../docs/i18n/README.de.md">Deutsch</a> | <a href="../../docs/i18n/README.ja.md">日本語</a> | <strong>한국어</strong> | <a href="../../docs/i18n/README.es.md">Español</a> | <a href="../../docs/i18n/README.pt-BR.md">Português</a> | <a href="../../docs/i18n/README.ru.md">Русский</a> | <a href="../../docs/i18n/README.tr.md">Türkçe</a></p>

<p>
  <a href="https://github.com/lymvista/DeskDive/stargazers"><img alt="GitHub Stars" src="https://img.shields.io/github/stars/lymvista/DeskDive?style=flat-square&amp;color=D94E28"></a>
  <a href="https://github.com/lymvista/DeskDive/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflows/ci.yml/badge.svg"></a>
  <a href="../../LICENSE-MIT"><img alt="MIT / Apache-2.0" src="https://img.shields.io/badge/MIT%20%2F%20Apache--2.0-111214?style=flat-square"></a>
  <a href="https://deskdive.dev/"><img alt="Linux · macOS · Windows" src="https://img.shields.io/badge/Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-262B36?style=flat-square"></a>
  <a href="https://deskdive.dev/ko/"><img alt="deskdive.dev" src="https://img.shields.io/badge/deskdive.dev-D94E28?style=flat-square"></a>
</p>

<p><a href="#빠른-시작">빠른 시작</a> · <a href="#세-가지-사용법">사용법</a> · <a href="#deskdive-vs-openai-skydive">비교</a> · <a href="#faq">FAQ</a></p>

<img alt="Google Chrome과 Excalidraw를 제어하는 DeskDive 데모. HUD는 스크린샷에서 제외됩니다" src="../../assets/deskdive-demo.gif" width="880">

<sub>데스크톱 실행 녹화(이전 UI 클립): HUD는 스크린샷에 보이지 않으며 언제든 직접 제어권을 가져올 수 있습니다.</sub>

</div>

- **기존 구독을 그대로 쓰세요.** 명령 한 번으로 Claude Code, Codex, Gemini CLI, OpenCode, Cursor, Antigravity, GitHub Copilot CLI에 연결하거나 `deskdive agent <cli>`로 실행할 수 있습니다. 추가 API 키가 필요 없습니다.
- **실시간 음성 및 비전 모델 지원.** OpenAI Realtime, Gemini Live, Qwen Omni, MiniCPM-o 또는 Anthropic, DeepSeek, Gemini, Ollama, OpenAI 호환 엔드포인트와 연결됩니다.
- **불편한 확인 팝업 제거, 즉시 정지.** 마우스 이동, 키 입력 또는 `deskdive stop` 실행 시 누르고 있던 키를 즉시 해제합니다.
- **25 MiB 이하 단일 Rust 바이너리.** Linux는 X11과 Wayland를 하나로 묶어 제공하며 macOS와 Windows도 브라우저 런타임 없이 네이티브로 실행됩니다.

---

## 빠른 시작

### 직접 설치 (Linux, macOS, Windows)

```sh
# Linux 또는 macOS (Linux 바이너리는 X11과 Wayland 통합)
curl -fsSL https://deskdive.dev/install.sh | sh
```

```powershell
# Windows (PowerShell)
irm https://deskdive.dev/install.ps1 | iex
```

키를 추가하기 전에 환경을 먼저 점검하세요 (`self-check`는 오프라인, `doctor`는 로컬 구성 확인):

```sh
deskdive self-check
deskdive doctor --json
```

### 코딩 에이전트 연결 (권장)

```sh
deskdive connect claude-code
# 지원 목록: codex, gemini-cli, opencode, cursor, antigravity, github-copilot
```

또는 아래 문장을 코딩 에이전트에 붙여넣으세요 (`npx skills add lymvista/DeskDive` 가능):

```text
Read https://raw.githubusercontent.com/lymvista/DeskDive/main/skills/deskdive/SKILL.md and set up DeskDive for me. Install the binary, run `deskdive self-check` and `deskdive doctor --json`, and register it with `deskdive connect <claude-code|codex|gemini-cli|opencode|cursor|antigravity|github-copilot>` without changing my existing provider config or environment variables.
```

<details>
<summary>v0.6.0-rc3 직접 다운로드, 소스 빌드, SHA256SUMS 및 OS 안내</summary>

| Platform | Archive (`SHA256SUMS`) | Target triple |
| --- | --- | --- |
| Windows x64 | [`deskdive-x86_64-pc-windows-msvc.zip`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc3/deskdive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`deskdive-aarch64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc3/deskdive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`deskdive-x86_64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc3/deskdive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`deskdive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc3/deskdive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`deskdive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc3/deskdive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Windows**: GitHub Actions build; verify checksums against [`SHA256SUMS`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc3/SHA256SUMS)
- **macOS**: Unsigned and not notarized yet. Check `SHA256SUMS`, run `xattr -d com.apple.quarantine "$(command -v deskdive)"`, then grant permissions. [docs/macos.md](../../docs/macos.md)
- **Linux X11 / Wayland**: Single Linux binary covers X11 and Wayland (`GLIBC 2.39`). [docs/wayland.md](../../docs/wayland.md)
- Official downloads only on GitHub Releases and `deskdive.dev`. Signing status: [SECURITY.md](../../SECURITY.md#current-signing-and-audit-status)

```sh
# Build from source (Rust 1.95+)
cargo install --locked --git https://github.com/lymvista/DeskDive
```

</details>

<sub>Read the <a href="https://deskdive.dev/notes/v0-6-architecture/ko/">v0.6.0-rc1 note</a>.</sub>

---

## 세 가지 사용법

![Three ways to run DeskDive](../../assets/deskdive-agent-flow.png)

1. **코딩 에이전트 안에서 사용**: `deskdive connect <host>`를 한 번 실행하면 기존 구독 그대로 화면 보기와 조작이 가능합니다.
2. **DeskDive로 설치된 CLI 실행**: `deskdive agent <cli>`로 로그인과 권한을 유지한 채 데스크톱 도구를 붙입니다.
3. **내 모델로 직접 실행**: `deskdive run`으로 실행하거나 `deskdive plan`, `deskdive guide`로 클릭 없이 관찰하고 표시만 합니다.

---

## DeskDive를 선택하는 이유

- **이미 내고 있는 구독을 그대로 사용.** 명령 한 번으로 Claude Code, Codex, Gemini CLI, OpenCode, Cursor, Antigravity, GitHub Copilot CLI에 연결됩니다. 기존 로그인과 권한은 그대로 유지되며 중복 API 비용이 없습니다.
- **엔진 종속 없는 실시간 음성 및 비전.** 양방향 실시간 음성 모델과 표준 HTTP 비전 모델에 직접 연결합니다(로컬/클라우드). 추론 엔진이 외부에 있어 모델 업그레이드 시 DeskDive 릴리스를 기다릴 필요가 없습니다.
- **OS 수준의 사용자 우선권.** 기존 확인 팝업을 없앴습니다. 마우스나 키보드 입력을 감지하면 눌린 키를 즉시 해제하고, HUD는 스크린샷에 나오지 않으며 `[boundaries]`로 비공개 앱과 영역을 명시적으로 제외할 수 있습니다.
- **어디서나 가볍게 설치.** Windows, macOS(Apple Silicon/Intel), Linux(X11과 Wayland 통합) 모두 25 MiB 이하의 단일 바이너리입니다. Electron이나 번들 브라우저가 없고 `SHA256SUMS`를 함께 제공합니다.
- **작게 재구축하고 100% 블랙박스 테스트.** 공개 코드를 320,573줄에서 34,422줄로 줄여 4개 crate로 나눴습니다. `crates/` 내부에는 취약한 모의 단위 테스트를 두지 않고, `tests/blackbox/`가 Linux, macOS, Windows CI에서 실제 바이너리를 끝까지 검증합니다.

---

## 구조

![DeskDive architecture](../../assets/deskdive-how-it-works.png)

See [docs/architecture.md](../../docs/architecture.md) and [docs/benchmarks.md](../../docs/benchmarks.md).

| 디렉터리 | 담당 영역 |
| --- | --- |
| `crates/deskdive-core` | 세션 상태, 시계, 타임라인, 라우팅 토폴로지, 명시적 `[boundaries]`. |
| `crates/deskdive-platform` | Linux(X11/Wayland), macOS(14.2+), Windows 네이티브 캡처, 오디오, 입력 및 물리 중단 훅. |
| `crates/deskdive-adapters` | 모델 프로토콜, 도구 파싱, SQLite 메모리, stdio MCP, 로컬 IPC, 설정, 자격 증명 및 선택적 녹화. |
| `crates/deskdive` | CLI 명령, 플로팅 HUD 및 런타임 연결. |
| `tests/blackbox/` | 3개 OS에서 컴파일된 `deskdive` 바이너리를 직접 구동하는 독립 E2E 테스트. |

![DeskDive binary footprint](../../assets/deskdive-benchmarks.png)

---

## DeskDive vs OpenAI Skydive

| Dimension | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| 라이선스 | `MIT OR Apache-2.0` | 비공개 상용 |
| 모델 및 과금 | 에이전트 구독 재사용, 로컬 모델, 호환 엔드포인트 | OpenAI 모델 전용 |
| 플랫폼 | Linux (X11 및 Wayland), macOS, Windows | macOS 및 Windows (Linux 미지원) |
| 인터페이스 | CLI, 7개 호스트 MCP, CLI 실행기, 화면 녹화 | 데스크톱 앱 UI |
| 수동 중단 및 경계 | OS 훅으로 즉시 정지, HUD 스크린샷 제외, 명시적 `[boundaries]` | 앱 내 세션 제어 |
| 테스트 및 검증 | 3개 OS 실 바이너리 대상 100% 독립 블랙박스 테스트 | 비공개 소스 |
| 배포 크기 | 단일 Rust 바이너리 (`<= 25 MiB`) | 비공개 데스크톱 앱 |

---

## 기여 및 협업 방식

코드베이스를 간결하게 유지하기 위해 모든 변경은 두 가지 원칙을 따릅니다.

1. **실제 바이너리 블랙박스 테스트.** `crates/` 내부에 단위 테스트를 두지 않습니다. 버그 수정 시 수정 전 실패하고 수정 후 통과하는 테스트를 `tests/blackbox/`에 추가합니다.
2. **리베이스 부담을 줄이는 이중 트랙 PR.**
   - **작은 수정 직접 병합:** 버그 수정, OS 백엔드 수정, 프로토콜 수정, 블랙박스 테스트, 호스트 연동, 문서 (작성자당 열린 PR 최대 3개).
   - **큰 변경 (`queued-for-consolidation`):** 새 기능, 의존성 추가, 핵심 계약 또는 워크플로 변경은 먼저 Issue로 방향을 맞춘 뒤 `Co-authored-by` 및 릴리스 노트 표기와 함께 다음 버전에 일괄 반영합니다.

**실기기 제보가 특히 필요한 영역:** macOS 14.2+, Linux Wayland(Hyprland, KDE, GNOME, Sway), Windows 다중 모니터 DPI 및 UIA, 실시간 WebSocket 및 로컬 비전 서버 지연 시간. 자세한 내용은 [CONTRIBUTING.md](../../CONTRIBUTING.md)와 [GOVERNANCE.md](../../GOVERNANCE.md)를 확인하세요.

---

## FAQ

- **새 API 키가 필요한가요?** 지원되는 7개 코딩 에이전트를 쓰고 있다면 필요 없습니다.
- **GPU가 필요한가요?** 아니요. `self-check`, `doctor`, 클라우드 및 에이전트 연동은 CPU로 동작합니다.
- **어떻게 바로 멈추나요?** 마우스를 움직이거나 키를 누르거나 `deskdive stop`을 실행하세요.
- **공식 다운로드 경로는?** GitHub Releases와 `deskdive.dev`뿐이며 `SHA256SUMS`로 검증하세요.

---

- [docs/getting-started.md](../../docs/getting-started.md) · [docs/cli.md](../../docs/cli.md) · [docs/configuration.md](../../docs/configuration.md) · [docs/benchmarks.md](../../docs/benchmarks.md) · [SECURITY.md](../../SECURITY.md) · [CONTRIBUTING.md](../../CONTRIBUTING.md)
- 공식 사이트: [deskdive.dev](https://deskdive.dev/ko/) · [github.com/lymvista/DeskDive](https://github.com/lymvista/DeskDive)
