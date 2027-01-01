---
name: deskdive
description: Открытая нативная Rust-альтернатива OpenAI Skydive для Linux, macOS и Windows. Используйте существующую подписку в одном бинарнике меньше 25 MiB.
---

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/deskdive-logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../../assets/deskdive-logo-light.png">
  <img alt="DeskDive" src="../../assets/deskdive-logo-light.png" width="260">
</picture>

<p><strong>Открытая нативная Rust-альтернатива OpenAI Skydive. Управление рабочим столом для вашего coding-агента или модели в одном файле меньше 25 MiB.</strong></p>

<p><a href="../../README.md">English</a> | <a href="../../README.zh-CN.md">简体中文</a> | <a href="../../docs/i18n/README.de.md">Deutsch</a> | <a href="../../docs/i18n/README.ja.md">日本語</a> | <a href="../../docs/i18n/README.ko.md">한국어</a> | <a href="../../docs/i18n/README.es.md">Español</a> | <a href="../../docs/i18n/README.pt-BR.md">Português</a> | <strong>Русский</strong> | <a href="../../docs/i18n/README.tr.md">Türkçe</a></p>

<p>
  <a href="https://github.com/lymvista/DeskDive/stargazers"><img alt="GitHub Stars" src="https://img.shields.io/github/stars/lymvista/DeskDive?style=flat-square&amp;color=D94E28"></a>
  <a href="https://github.com/lymvista/DeskDive/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflows/ci.yml/badge.svg"></a>
  <a href="../../LICENSE-MIT"><img alt="MIT / Apache-2.0" src="https://img.shields.io/badge/MIT%20%2F%20Apache--2.0-111214?style=flat-square"></a>
  <a href="https://deskdive.dev/"><img alt="Linux · macOS · Windows" src="https://img.shields.io/badge/Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-262B36?style=flat-square"></a>
  <a href="https://deskdive.dev/ru/"><img alt="deskdive.dev" src="https://img.shields.io/badge/deskdive.dev-D94E28?style=flat-square"></a>
</p>

<p><a href="#быстрый-старт">Быстрый старт</a> · <a href="#три-способа-использования">Как использовать</a> · <a href="#deskdive-vs-openai-skydive">Сравнение</a> · <a href="#faq">FAQ</a></p>

<img alt="DeskDive работает с Google Chrome и Excalidraw; HUD скрыт на скриншотах и мгновенно отдает управление пользователю" src="../../assets/deskdive-demo.gif" width="880">

<sub>Запись рабочего стола (фрагмент прежнего UI): HUD не попадает на скриншоты, а управление можно вернуть в любой момент.</sub>

</div>

- **Используйте уже оплаченную подписку.** Подключите Claude Code, Codex, Gemini CLI, OpenCode, Cursor, Antigravity или GitHub Copilot CLI одной командой или запустите CLI через `deskdive agent <cli>`. Отдельный API-ключ не нужен.
- **Голосовые и визуальные модели, локально или в облаке.** Подключайте OpenAI Realtime, Gemini Live, Qwen Omni, MiniCPM-o или Anthropic, DeepSeek, Gemini, Ollama и OpenAI-совместимые эндпоинты.
- **Без навязчивых окон подтверждения.** Движение мыши, нажатие клавиши или `deskdive stop` мгновенно отпускают зажатые клавиши и останавливают сессию.
- **Один нативный Rust-бинарник до 25 MiB.** Linux объединяет X11 и Wayland в одном файле; есть сборки для macOS и Windows без встроенного браузера.

---

## Быстрый старт

### Прямая установка (Linux, macOS, Windows)

```sh
# Linux или macOS (бинарник Linux включает X11 и Wayland)
curl -fsSL https://deskdive.dev/install.sh | sh
```

```powershell
# Windows (PowerShell)
irm https://deskdive.dev/install.ps1 | iex
```

Проверьте систему до ввода ключей (`self-check` работает офлайн; `doctor` проверяет локальное окружение):

```sh
deskdive self-check
deskdive doctor --json
```

### Подключение coding-агента (рекомендуется)

```sh
deskdive connect claude-code
# Также поддерживаются: codex, gemini-cli, opencode, cursor, antigravity, github-copilot
```

Или отправьте этот текст своему агенту (также есть `npx skills add lymvista/DeskDive`):

```text
Read https://raw.githubusercontent.com/lymvista/DeskDive/main/skills/deskdive/SKILL.md and set up DeskDive for me. Install the binary, run `deskdive self-check` and `deskdive doctor --json`, and register it with `deskdive connect <claude-code|codex|gemini-cli|opencode|cursor|antigravity|github-copilot>` without changing my existing provider config or environment variables.
```

<details>
<summary>Архивы v0.6.0-rc1, сборка из исходников, SHA256SUMS и заметки по ОС</summary>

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

<sub>Read the <a href="https://deskdive.dev/notes/v0-6-architecture/ru/">v0.6.0-rc1 note</a>.</sub>

---

## Три способа использования

![Three ways to run DeskDive](../../assets/deskdive-agent-flow.png)

1. **Внутри вашего coding-агента**: один раз выполните `deskdive connect <host>`, сохраните текущую подписку и получите наблюдение за экраном, клики, ввод текста и подсветку.
2. **Запуск CLI через DeskDive**: `deskdive agent <cli>` сохраняет вход и права CLI, подключая инструменты рабочего стола.
3. **Напрямую со своей моделью**: `deskdive run`, а также `deskdive plan` и `deskdive guide` для просмотра и подсказок без кликов.

---

## Архитектура

![DeskDive architecture](../../assets/deskdive-how-it-works.png)

See [docs/architecture.md](../../docs/architecture.md) and [docs/benchmarks.md](../../docs/benchmarks.md).

![DeskDive binary footprint](../../assets/deskdive-benchmarks.png)

---

## DeskDive vs OpenAI Skydive

| Dimension | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| Лицензия | `MIT OR Apache-2.0` | Проприетарная |
| Модели и оплата | Подписки агентов, локальные модели или совместимые эндпоинты | Только модели OpenAI |
| Платформы | Linux (X11 и Wayland), macOS, Windows | macOS и Windows (без Linux) |
| Интерфейсы | CLI, MCP для 7 хостов, запуск CLI, запись экрана | UI десктоп-приложения |
| Размер | Один Rust-бинарник (`<= 25 MiB`) | Проприетарное приложение |

---

## FAQ

- **Нужен ли отдельный API-ключ?** Нет, если вы уже пользуетесь одним из 7 поддерживаемых агентов.
- **Нужен ли GPU?** Нет. `self-check`, `doctor` и облачные или агентские сценарии работают на CPU.
- **Как остановить мгновенно?** Сдвиньте мышь, нажмите клавишу или выполните `deskdive stop`.
- **Откуда скачивать официально?** Только с GitHub Releases и `deskdive.dev`, с проверкой `SHA256SUMS`.

---

- [docs/getting-started.md](../../docs/getting-started.md) · [docs/cli.md](../../docs/cli.md) · [docs/configuration.md](../../docs/configuration.md) · [docs/benchmarks.md](../../docs/benchmarks.md) · [SECURITY.md](../../SECURITY.md) · [CONTRIBUTING.md](../../CONTRIBUTING.md)
- Официальный сайт: [deskdive.dev](https://deskdive.dev/ru/) · [github.com/lymvista/DeskDive](https://github.com/lymvista/DeskDive)
