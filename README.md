---
name: deskdive
description: Native Rust open-source alternative to OpenAI Skydive for Linux, macOS, and Windows. Reuse your existing coding agent subscription, connect real-time voice or vision models, and stop instantly with one binary under 25 MiB.
---

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/deskdive-logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="assets/deskdive-logo-light.png">
  <img alt="DeskDive" src="assets/deskdive-logo-light.png" width="260">
</picture>

<p><strong>Native Rust open-source alternative to OpenAI Skydive. Give the coding agent or model you already pay for desktop eyes and hands in one binary under 25 MiB.</strong></p>

<p><strong>English</strong> | <a href="README.zh-CN.md">简体中文</a> | <a href="docs/i18n/README.de.md">Deutsch</a> | <a href="docs/i18n/README.ja.md">日本語</a> | <a href="docs/i18n/README.ko.md">한국어</a> | <a href="docs/i18n/README.es.md">Español</a> | <a href="docs/i18n/README.pt-BR.md">Português</a> | <a href="docs/i18n/README.ru.md">Русский</a> | <a href="docs/i18n/README.tr.md">Türkçe</a></p>

<p>
  <a href="https://github.com/lymvista/DeskDive/stargazers"><img alt="GitHub Stars" src="https://img.shields.io/github/stars/lymvista/DeskDive?style=flat-square&amp;color=D94E28"></a>
  <a href="https://github.com/lymvista/DeskDive/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE-MIT"><img alt="MIT / Apache-2.0" src="https://img.shields.io/badge/MIT%20%2F%20Apache--2.0-111214?style=flat-square"></a>
  <a href="https://deskdive.dev/"><img alt="Linux · macOS · Windows" src="https://img.shields.io/badge/Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-262B36?style=flat-square"></a>
  <a href="https://deskdive.dev/"><img alt="deskdive.dev" src="https://img.shields.io/badge/deskdive.dev-D94E28?style=flat-square"></a>
</p>

<p><a href="#quick-start">Quick start</a> · <a href="#three-ways-to-use-deskdive">How to use</a> · <a href="#deskdive-vs-openai-skydive">DeskDive vs Skydive</a> · <a href="#faq">FAQ</a></p>

<img alt="DeskDive driving Google Chrome and Excalidraw with a floating HUD excluded from screenshots and instant physical takeover" src="assets/deskdive-demo.gif" width="880">

<sub>Recorded desktop run (earlier UI clip): the floating HUD stays hidden from screenshots and you can take back control at any moment.</sub>

</div>

- **Use the subscription you already pay for.** Connect DeskDive to Claude Code, Codex, Gemini CLI, OpenCode, Cursor, Antigravity, or GitHub Copilot CLI in one command, or launch your installed CLI from DeskDive. No extra API key needed, and your existing login stays untouched.
- **Works with live voice and vision models, local or cloud.** Connect to real-time voice models (OpenAI Realtime, Gemini Live, Qwen Omni, MiniCPM-o) or standard chat models (Anthropic, DeepSeek, Gemini, Ollama, or any OpenAI-compatible endpoint).
- **No popup nagging, instant takeover.** Moving your mouse, pressing a key, or running `deskdive stop` releases held keys and stops automation right away.
- **One native Rust binary under 25 MiB.** Native builds for Linux (X11 and Wayland in one binary), macOS (Apple Silicon and Intel), and Windows, with no bundled browser runtime.

---

## Quick start

### Install (Linux, macOS, Windows)

```sh
# Linux or macOS (Linux binary covers X11 and Wayland)
curl -fsSL https://deskdive.dev/install.sh | sh
```

```powershell
# Windows (PowerShell)
irm https://deskdive.dev/install.ps1 | iex
```

Check your machine before adding any key (`self-check` runs offline; `doctor` checks local setup):

```sh
deskdive self-check
deskdive doctor --json
```

### Connect your coding agent (recommended)

```sh
deskdive connect claude-code
# Also supports: codex, gemini-cli, opencode, cursor, antigravity, github-copilot
```

Or paste this into your coding agent (also available via `npx skills add lymvista/DeskDive`):

```text
Read https://raw.githubusercontent.com/lymvista/DeskDive/main/skills/deskdive/SKILL.md and set up DeskDive for me. Install the binary, run `deskdive self-check` and `deskdive doctor --json`, and register it with `deskdive connect <claude-code|codex|gemini-cli|opencode|cursor|antigravity|github-copilot>` without changing my existing provider config or environment variables.
```

<details>
<summary>Direct v0.6.0-rc1 archives, source build, SHA256SUMS, and OS notes</summary>

| Platform | Archive (with `SHA256SUMS`) | Target triple |
| --- | --- | --- |
| Windows x64 | [`deskdive-x86_64-pc-windows-msvc.zip`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/deskdive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`deskdive-aarch64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/deskdive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`deskdive-x86_64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/deskdive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`deskdive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/deskdive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`deskdive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/deskdive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Windows**: Release builds ship via GitHub Actions while signing finishes setup; verify checksums against [`SHA256SUMS`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/SHA256SUMS)
- **macOS**: Unsigned and not notarized yet. Verify checksums, run `xattr -d com.apple.quarantine "$(command -v deskdive)"`, then grant Screen Recording and Accessibility. [docs/macos.md](docs/macos.md)
- **Linux X11 / Wayland**: Single Linux binary supports both X11 and Wayland on Ubuntu 24.04 (`GLIBC 2.39`). [docs/wayland.md](docs/wayland.md)
- Official downloads live only on GitHub Releases and `deskdive.dev`. Signing status: [SECURITY.md](SECURITY.md#current-signing-and-audit-status)

```sh
# Build from source (Rust 1.95+)
cargo install --locked --git https://github.com/lymvista/DeskDive
```

</details>

<sub>Upgrading from v0.5? Read the <a href="https://deskdive.dev/notes/v0-6-architecture/">v0.6.0-rc1 upgrade note</a>.</sub>

---

## Three ways to use DeskDive

![Three ways to run DeskDive: inbound stdio MCP, deskdive agent CLI launcher, and direct model modes](assets/deskdive-agent-flow.png)

1. **Inside your coding agent**: run `deskdive connect <host>` once. Your agent keeps its own subscription and gains the ability to see your screen, click and type, highlight targets, and stop cleanly.
2. **Launch your coding CLI from DeskDive**: run `deskdive agent <cli>` to start an installed CLI with desktop tools attached while keeping its own login and permissions.
3. **Run directly with your own model**: run `deskdive run` with any local or cloud voice/vision model, or use `deskdive plan` and `deskdive guide` to inspect your screen and highlight steps without clicking.

---

## How it fits together

![DeskDive four-crate architecture diagram](assets/deskdive-how-it-works.png)

Four Rust crates compile into one binary with direct OS APIs, explicit boundaries for private apps and screen regions, and instant physical takeover. See [docs/architecture.md](docs/architecture.md) and [docs/benchmarks.md](docs/benchmarks.md).

![DeskDive stripped binary sizes against the 25 MiB ceiling and real-environment verification summary](assets/deskdive-benchmarks.png)

---

## DeskDive vs OpenAI Skydive

| Dimension | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| License | `MIT OR Apache-2.0` | Proprietary |
| Models and billing | Reuse coding-agent subscriptions, local models, or any compatible cloud/local endpoint | OpenAI models only |
| Platforms | Linux (X11 and Wayland), macOS, Windows | macOS and Windows app (no Linux) |
| Interfaces | CLI, MCP for 7 coding agents, local CLI launcher, screen recording | Desktop app UI |
| Distribution | Single Rust binary (`<= 25 MiB`) | Proprietary desktop app |

More comparisons: [deskdive.dev/openai-skydive-alternative/](https://deskdive.dev/openai-skydive-alternative/) · [cost calculator](https://deskdive.dev/skydive-cost-math/).

---

## FAQ

- **Do I need a new API key?** Not if you already use Claude Code, Codex, Gemini CLI, OpenCode, Cursor, Antigravity, or GitHub Copilot CLI. Run `deskdive connect <host>` or `deskdive agent <cli>` and keep your existing subscription.
- **Do I need a GPU?** No. `self-check`, `doctor`, and cloud or coding-agent setups run on CPU with no CUDA required.
- **How do I stop an action?** Move your physical mouse, press a key, or run `deskdive stop`. Held keys and buttons are released immediately.
- **What leaves my computer?** `self-check` stays offline. Loopback models (`127.0.0.1` / `localhost`) stay on device. Cloud endpoints receive only what you route to them. See [SECURITY.md](SECURITY.md).
- **Where should I download binaries?** Only from GitHub Releases and `deskdive.dev`, verified against `SHA256SUMS`.

---

## Documentation and community

- **Guides**: [Getting started](docs/getting-started.md) · [Troubleshooting](docs/troubleshooting.md) · [CLI](docs/cli.md) · [Configuration](docs/configuration.md) · [Architecture](docs/architecture.md) · [Host protocol](docs/host-protocol.md) · [Realtime](docs/realtime.md) · [Session events](docs/session-events.md) · [Benchmarks](docs/benchmarks.md) · [macOS](docs/macos.md) · [Windows](docs/windows.md) · [Wayland & X11](docs/wayland.md)
- **Web & AI**: [deskdive.dev](https://deskdive.dev/) · [v0.6.0-rc1 note](https://deskdive.dev/notes/v0-6-architecture/) · [Privacy](https://deskdive.dev/what-leaves-your-computer/) · [`latest.json`](https://deskdive.dev/latest.json) · [`llms.txt`](https://deskdive.dev/llms.txt) · [`SKILL.md`](skills/deskdive/SKILL.md)
- **Community**: [Discussions](https://github.com/lymvista/DeskDive/discussions) · [CONTRIBUTING.md](CONTRIBUTING.md) · [GOVERNANCE.md](GOVERNANCE.md) · [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) · [ACCESSIBILITY.md](ACCESSIBILITY.md) · [SECURITY.md](SECURITY.md) · [NOTICE](NOTICE) · [`MIT`](LICENSE-MIT) OR [`Apache-2.0`](LICENSE-APACHE)

<sub><strong>Official site &amp; downloads ONLY:</strong> <a href="https://deskdive.dev/">deskdive.dev</a> and <a href="https://github.com/lymvista/DeskDive/releases">GitHub Releases</a>. <code>deskdive.org</code> is an unofficial third-party site not affiliated with DeskDive.</sub>

---

## Star History

If DeskDive helps your coding agent work across the desktop, consider starring the repository.

<a href="https://www.star-history.com/#lymvista/DeskDive&amp;Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=lymvista/DeskDive&amp;type=Date&amp;theme=dark">
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=lymvista/DeskDive&amp;type=Date">
    <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=lymvista/DeskDive&amp;type=Date">
  </picture>
</a>
