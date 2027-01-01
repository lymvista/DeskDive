---
name: deskdive
description: OpenAI Skydive 的原生 Rust 开源替代方案，支持 Linux、macOS 和 Windows。直接复用你已有的编程 Agent 订阅，支持实时语音与视觉模型，单个二进制小于 25 MiB。
---

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/deskdive-logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="assets/deskdive-logo-light.png">
  <img alt="DeskDive" src="assets/deskdive-logo-light.png" width="260">
</picture>

<p><strong>OpenAI Skydive 的原生 Rust 开源替代方案。单个不到 25 MiB 的二进制，给你已经在付钱的编程 Agent 或模型装上桌面眼睛和双手。</strong></p>

<p><a href="README.md">English</a> | <strong>简体中文</strong> | <a href="docs/i18n/README.de.md">Deutsch</a> | <a href="docs/i18n/README.ja.md">日本語</a> | <a href="docs/i18n/README.ko.md">한국어</a> | <a href="docs/i18n/README.es.md">Español</a> | <a href="docs/i18n/README.pt-BR.md">Português</a> | <a href="docs/i18n/README.ru.md">Русский</a> | <a href="docs/i18n/README.tr.md">Türkçe</a></p>

<p>
  <a href="https://github.com/lymvista/DeskDive/stargazers"><img alt="GitHub Stars" src="https://img.shields.io/github/stars/lymvista/DeskDive?style=flat-square&amp;color=D94E28"></a>
  <a href="https://github.com/lymvista/DeskDive/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE-MIT"><img alt="MIT / Apache-2.0" src="https://img.shields.io/badge/MIT%20%2F%20Apache--2.0-111214?style=flat-square"></a>
  <a href="https://deskdive.dev/"><img alt="Linux · macOS · Windows" src="https://img.shields.io/badge/Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-262B36?style=flat-square"></a>
  <a href="https://deskdive.dev/zh/"><img alt="deskdive.dev" src="https://img.shields.io/badge/deskdive.dev-D94E28?style=flat-square"></a>
</p>

<p><a href="#快速开始">快速开始</a> · <a href="#三种用法">三种用法</a> · <a href="#deskdive-与-openai-skydive-对比">对比 Skydive</a> · <a href="#参与共建与协作方式">参与共建</a> · <a href="#常见问题">常见问题</a></p>

<img alt="DeskDive 操控 Google Chrome 与 Excalidraw 的桌面演示：悬浮 HUD 自动排除截屏，随时可物理接管" src="assets/deskdive-demo.gif" width="880">

<sub>历史桌面实拍片段：悬浮 HUD 不进入模型截图，移动鼠标或按键可随时接管。</sub>

</div>

- **直接用你现有的订阅，不用再配一份 API Key。** 一条命令接入 Claude Code、Codex、Gemini CLI、OpenCode、Cursor、Antigravity 或 GitHub Copilot CLI，也可以直接从 DeskDive 拉起你装好的 CLI。原来的登录和额度完全不动。
- **支持实时语音全双工与常规视觉模型，本地云端都能接。** 可直连 OpenAI Realtime、Gemini Live、Qwen Omni、MiniCPM-o 等实时语音模型，也能接 Anthropic、DeepSeek、Gemini、Ollama 或任意 OpenAI 兼容端点。
- **取消烦人弹窗，随时一秒停手。** 删掉了旧版确认框。动鼠标、敲键盘或者执行 `deskdive stop`，按住的键位会立刻释放并停下来。
- **单个不到 25 MiB 的原生 Rust 二进制。** Linux 发行包合一支持 X11 与 Wayland，另有 macOS（Apple Silicon / Intel）和 Windows 版本，不捆绑浏览器内核。

---

## 快速开始

### 直接安装（Linux / macOS / Windows）

```sh
# Linux 或 macOS（Linux 包合一支持 X11 与 Wayland）
curl -fsSL https://deskdive.dev/install.sh | sh
```

```powershell
# Windows（PowerShell）
irm https://deskdive.dev/install.ps1 | iex
```

填入任何密钥前先检查环境（`self-check` 纯离线；`doctor` 检查本机环境）：

```sh
deskdive self-check
deskdive doctor --json
```

### 接入你现有的编程 Agent（推荐）

```sh
deskdive connect claude-code
# 同样支持：codex、gemini-cli、opencode、cursor、antigravity、github-copilot
```

也可以把下面这段话直接发给你的编程 Agent（或运行 `npx skills add lymvista/DeskDive`）：

```text
请阅读 https://raw.githubusercontent.com/lymvista/DeskDive/main/skills/deskdive/SKILL.md 并帮我配置 DeskDive。安装二进制文件，依次运行 `deskdive self-check` 和 `deskdive doctor --json`，再通过 `deskdive connect <claude-code|codex|gemini-cli|opencode|cursor|antigravity|github-copilot>` 完成注册，不要修改我现有的服务商配置或环境变量。
```

<details>
<summary>v0.6.0-rc1 直链归档、源码编译、SHA256SUMS 校验与各系统说明</summary>

| 平台 | 归档包（附 `SHA256SUMS`） | 目标三元组 |
| --- | --- | --- |
| Windows x64 | [`deskdive-x86_64-pc-windows-msvc.zip`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/deskdive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`deskdive-aarch64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/deskdive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`deskdive-x86_64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/deskdive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`deskdive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/deskdive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`deskdive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/deskdive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Windows**: 正式签名恢复前由 GitHub Actions 构建并通过校验和分发，请核对 [`SHA256SUMS`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc1/SHA256SUMS)
- **macOS**: 暂未签名和公证。核对校验和后执行 `xattr -d com.apple.quarantine "$(command -v deskdive)"`，再授予屏幕录制与辅助功能权限。 [docs/macos.md](docs/macos.md)
- **Linux X11 / Wayland**: 单个 Linux 包同时支持 X11 与 Wayland，基线为 Ubuntu 24.04（`GLIBC 2.39`）。 [docs/wayland.md](docs/wayland.md)
- 官方下载仅限 GitHub Releases 与 `deskdive.dev`。签名现状： [SECURITY.md](SECURITY.md#current-signing-and-audit-status)

```sh
# 从源码编译（Rust 1.95+）
cargo install --locked --git https://github.com/lymvista/DeskDive
```

</details>

<sub>从 v0.5 升级？请阅读 <a href="https://deskdive.dev/notes/v0-6-architecture/zh-cn/">v0.6.0-rc1 升级说明</a>。</sub>

---

## 三种用法

![DeskDive 三种用法示意图：stdio MCP 接入、deskdive agent 拉起本机 CLI、直连模型](assets/deskdive-agent-flow.png)

1. **接到你现有的编程 Agent 里**：运行一次 `deskdive connect <host>`。Agent 继续用原来的订阅，直接获得看屏幕、键鼠操作、屏幕高亮提示和随时停手的能力。
2. **用 DeskDive 拉起本机已装好的 CLI**：执行 `deskdive agent <cli>`，保留 CLI 原本的登录状态和权限，顺手把桌面工具挂上去。
3. **直连你自己的模型独立跑**：用 `deskdive run` 接本地或云端语音/视觉模型，或用 `deskdive plan` 和 `deskdive guide` 只看屏幕、在画面上标出步骤但不代点。

---

## 为什么用起来完全不一样

- **继续用你已经在付钱的订阅。** 一条命令接入 Claude Code、Codex、Gemini CLI、OpenCode、Cursor、Antigravity 或 GitHub Copilot CLI，原来的登录、权限和额度完全不动，也不用再额外买一份 API Key。
- **实时语音与常规视觉都能接，不被单一引擎绑死。** 直接走双向实时语音流和标准 HTTP 视觉协议，本地云端都行。推理引擎留在外部进程，换模型不用等 DeskDive 发版。
- **人永远比 Agent 优先。** 取消了烦人的确认弹窗，系统原生输入钩子一旦检测到你动鼠标或敲键盘，立刻松开所有按住的键。悬浮 HUD 不进截图，还能通过 `[boundaries]` 显式划出禁止触碰的应用和屏幕区域。
- **足够小，跨三端都敢装。** 五个平台剥离后的二进制全部小于 25 MiB，Linux X11 和 Wayland 合在同一个包里。不带 Electron，不捆绑浏览器内核，每个包都附 `SHA256SUMS` 校验。
- **重写到极简，且 100% 走黑盒测试。** 公开代码从 320,573 行压到 34,422 行，拆成四个职责清晰的 crate。`crates/` 里不塞脆弱的内部模拟单元测试，`tests/blackbox/` 直接驱动编译出来的真实可执行文件，在 Linux、macOS 和 Windows CI 上跑完端到端验证。

---

## 整体结构

![DeskDive 四 crate 架构示意图](assets/deskdive-how-it-works.png)

四个 Rust crate 编译为单个二进制，直接调用系统原生接口，提供显式应用与区域边界配置，物理输入可随时接管。详见 [docs/architecture.md](docs/architecture.md) 与 [docs/benchmarks.md](docs/benchmarks.md)。

| 目录 | 负责什么 |
| --- | --- |
| `crates/deskdive-core` | 会话状态、时钟、时间线、路由拓扑与显式 `[boundaries]`。 |
| `crates/deskdive-platform` | Linux（X11 与 Wayland）、macOS（14.2+）、Windows 原生截屏、音频、输入与物理接管钩子。 |
| `crates/deskdive-adapters` | 模型协议适配、工具解析、SQLite 记忆、stdio MCP、本地 IPC、配置、凭据与可选录屏。 |
| `crates/deskdive` | 命令行入口、悬浮 HUD 与运行时装配。 |
| `tests/blackbox/` | 面向真实编译产物的独立端到端黑盒测试，覆盖三大系统 CI。 |

![DeskDive 剥离后二进制体积对比 25 MiB 上限及真机验证摘要](assets/deskdive-benchmarks.png)

---

## DeskDive 与 OpenAI Skydive 对比

| 维度 | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| 开源协议 | `MIT OR Apache-2.0` | 闭源 |
| 模型与计费 | 复用编程 Agent 订阅、本地模型或任意兼容的云端/本地端点 | 仅限 OpenAI 模型 |
| 支持平台 | Linux（X11 与 Wayland）、macOS、Windows | macOS 与 Windows 应用（无 Linux） |
| 使用入口 | 命令行、7 款编程 Agent 的 MCP、本机 CLI 启动、录屏 | 桌面应用界面 |
| 人工接管与边界 | 系统原生钩子立刻停手，HUD 不进截图，支持显式 `[boundaries]` | 应用内会话控制 |
| 测试与验证 | 100% 独立黑盒测试，直接驱动三端真实可执行文件 | 闭源 |
| 分发体积 | 单个 Rust 二进制（`<= 25 MiB`） | 闭源桌面客户端 |

更多对比：[deskdive.dev/zh/openai-skydive-alternative/](https://deskdive.dev/zh/openai-skydive-alternative/) · [成本估算](https://deskdive.dev/skydive-cost-math/)。

---

## 参与共建与协作方式

为了让代码库长期好读好改，所有改动遵循两条约定：

1. **只写面向真实二进制的黑盒测试。** `crates/` 目录内不放单元测试。修 bug 时只需在 `tests/blackbox/` 补一条针对真实 `deskdive` 可执行文件的用例，保证修前必挂、修后必过。
2. **双轨 PR，免得大家反复 rebase。**
   - **窄改动直合：** 单点 bug 修复、单一平台修复、协议适配修复、黑盒测试、宿主接入和文档（每人同时最多 3 个 open PR）。
   - **大改动入整合队列（`queued-for-consolidation`）：** 新功能、新增依赖、核心状态契约或 CI 改动请先开 Issue 讨论方向。定下来后会在下一版统一整合，合并时完整保留 `Co-authored-by` 与 Release Notes 署名。

**目前最缺真机验证的方向：** macOS 14.2+（ScreenCaptureKit、辅助功能、`CGEventTap`）、Linux Wayland（Hyprland / KDE / GNOME / Sway）、Windows 多屏 DPI 与 UIA，以及各类 WebSocket 实时语音/本地视觉服务的实测延迟。提 PR 前先看 [CONTRIBUTING.md](CONTRIBUTING.md) 和 [GOVERNANCE.md](GOVERNANCE.md)。

---

## 常见问题

- **一定要单独买 API Key 吗？** 不用。如果你已经在使用 Claude Code、Codex、Gemini CLI、OpenCode、Cursor、Antigravity 或 GitHub Copilot CLI，直接运行 `deskdive connect <host>` 或 `deskdive agent <cli>` 复用现有订阅即可。
- **需要显卡吗？** 不需要。`self-check`、`doctor` 以及接入编程 Agent 或云端模型都不依赖 CUDA。
- **怎么立刻停下来？** 动一下鼠标、按一下键盘，或者运行 `deskdive stop`，按住的键位会立即释放。
- **哪些数据会离开本机？** `self-check` 纯离线；`127.0.0.1` 和 `localhost` 上的本地模型不会离开设备；云端端点只收到你主动路由过去的请求。详见 [SECURITY.md](SECURITY.md)。
- **去哪里下载？** 只从 GitHub Releases 和 `deskdive.dev` 下载，并核对 `SHA256SUMS`。

---

## 文档与社区

- **文档**：[快速上手](docs/getting-started.md) · [常见问题排查](docs/troubleshooting.md) · [CLI](docs/cli.md) · [配置参考](docs/configuration.md) · [架构](docs/architecture.md) · [宿主协议](docs/host-protocol.md) · [实时语音](docs/realtime.md) · [会话事件](docs/session-events.md) · [基准与体积](docs/benchmarks.md) · [macOS](docs/macos.md) · [Windows](docs/windows.md) · [Wayland 与 X11](docs/wayland.md)
- **网站与 Agent**：[deskdive.dev](https://deskdive.dev/zh/) · [v0.6.0-rc1 说明](https://deskdive.dev/notes/v0-6-architecture/zh-cn/) · [隐私边界](https://deskdive.dev/what-leaves-your-computer/) · [`latest.json`](https://deskdive.dev/latest.json) · [`llms.txt`](https://deskdive.dev/llms.txt) · [`SKILL.md`](skills/deskdive/SKILL.md)
- **社区**：[Discussions](https://github.com/lymvista/DeskDive/discussions) · [CONTRIBUTING.md](CONTRIBUTING.md) · [GOVERNANCE.md](GOVERNANCE.md) · [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) · [ACCESSIBILITY.md](ACCESSIBILITY.md) · [SECURITY.md](SECURITY.md) · [NOTICE](NOTICE) · [`MIT`](LICENSE-MIT) OR [`Apache-2.0`](LICENSE-APACHE)

<sub><strong>唯一官方站点与下载渠道：</strong><a href="https://deskdive.dev/">deskdive.dev</a> 与 <a href="https://github.com/lymvista/DeskDive/releases">GitHub Releases</a>。<code>deskdive.org</code> 为非官方第三方站点，与 DeskDive 无关。</sub>

---

## Star History

如果 DeskDive 帮你的编程 Agent 顺利操控桌面，欢迎点个 Star。

<a href="https://www.star-history.com/#lymvista/DeskDive&amp;Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=lymvista/DeskDive&amp;type=Date&amp;theme=dark">
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=lymvista/DeskDive&amp;type=Date">
    <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=lymvista/DeskDive&amp;type=Date">
  </picture>
</a>
