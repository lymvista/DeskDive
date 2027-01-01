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
<summary>v0.6.0-rc1 직접 다운로드, 소스 빌드, SHA256SUMS 및 OS 안내</summary>

| Platform | Archive (`SHA256SUMS`) | Target triple |
| --- | --- | --- |
| Windows x64 | [`deskdive-x86_64-pc-windows-msvc.zip`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/deskdive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`deskdive-aarch64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/deskdive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`deskdive-x86_64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/deskdive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`deskdive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/deskdive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`deskdive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/deskdive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Windows**: GitHub Actions build; verify checksums against [`SHA256SUMS`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/SHA256SUMS)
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

## 구조

![DeskDive architecture](../../assets/deskdive-how-it-works.png)

See [docs/architecture.md](../../docs/architecture.md) and [docs/benchmarks.md](../../docs/benchmarks.md).

![DeskDive binary footprint](../../assets/deskdive-benchmarks.png)

---

## DeskDive vs OpenAI Skydive

| Dimension | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| 라이선스 | `MIT OR Apache-2.0` | 비공개 상용 |
| 모델 및 과금 | 에이전트 구독 재사용, 로컬 모델, 호환 엔드포인트 | OpenAI 모델 전용 |
| 플랫폼 | Linux (X11 및 Wayland), macOS, Windows | macOS 및 Windows (Linux 미지원) |
| 인터페이스 | CLI, 7개 호스트 MCP, CLI 실행기, 화면 녹화 | 데스크톱 앱 UI |
| 배포 크기 | 단일 Rust 바이너리 (`<= 25 MiB`) | 비공개 데스크톱 앱 |

---

## FAQ

- **새 API 키가 필요한가요?** 지원되는 7개 코딩 에이전트를 쓰고 있다면 필요 없습니다.
- **GPU가 필요한가요?** 아니요. `self-check`, `doctor`, 클라우드 및 에이전트 연동은 CPU로 동작합니다.
- **어떻게 바로 멈추나요?** 마우스를 움직이거나 키를 누르거나 `deskdive stop`을 실행하세요.
- **공식 다운로드 경로는?** GitHub Releases와 `deskdive.dev`뿐이며 `SHA256SUMS`로 검증하세요.

---

- [docs/getting-started.md](../../docs/getting-started.md) · [docs/cli.md](../../docs/cli.md) · [docs/configuration.md](../../docs/configuration.md) · [docs/benchmarks.md](../../docs/benchmarks.md) · [SECURITY.md](../../SECURITY.md) · [CONTRIBUTING.md](../../CONTRIBUTING.md)
- 공식 사이트: [deskdive.dev](https://deskdive.dev/ko/) · [github.com/lymvista/DeskDive](https://github.com/lymvista/DeskDive)
