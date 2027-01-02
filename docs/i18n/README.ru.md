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
<summary>Архивы v0.6.0-rc4, сборка из исходников, SHA256SUMS и заметки по ОС</summary>

| Platform | Archive (`SHA256SUMS`) | Target triple |
| --- | --- | --- |
| Windows x64 | [`deskdive-x86_64-pc-windows-msvc.zip`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc4/deskdive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`deskdive-aarch64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc4/deskdive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`deskdive-x86_64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc4/deskdive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`deskdive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc4/deskdive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`deskdive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc4/deskdive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Windows**: GitHub Actions build; verify checksums against [`SHA256SUMS`](https://github.com/lymvista/DeskDive/releases/download/v0.6.0-rc4/SHA256SUMS)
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

## Почему выбирают DeskDive

- **Используйте уже оплаченную подписку.** Подключите Claude Code, Codex, Gemini CLI, OpenCode, Cursor, Antigravity или GitHub Copilot CLI одной командой. Вход, права и тариф остаются на месте, без второго счета за API.
- **Живой голос и зрение без привязки к движку.** Работает напрямую с двусторонними голосовыми моделями и стандартными HTTP-моделями зрения (локально и в облаке). Движки инференса вынесены наружу, поэтому обновление модели не ждет релиза DeskDive.
- **Приоритет человека на уровне ОС.** Старые всплывающие окна подтверждения убраны. Нативные хуки ввода сразу отпускают все клавиши при движении мыши или нажатии клавиш, HUD скрыт со скриншотов, а `[boundaries]` задает явные исключения.
- **Компактный файл для любой машины.** Каждый очищенный бинарник меньше 25 MiB на Windows, macOS (Apple Silicon и Intel) и Linux (X11 и Wayland вместе). Без Electron и встроенного браузера, с `SHA256SUMS`.
- **Пересобран компактно и на 100% покрыт black-box тестами.** Объем публичного кода сокращен с 320 573 до 34 422 строк в четырех крейтах. Внутри `crates/` нет хрупких модульных тестов с моками: `tests/blackbox/` запускает реальный бинарник в CI Linux, macOS и Windows.

---

## Архитектура

![DeskDive architecture](../../assets/deskdive-how-it-works.png)

See [docs/architecture.md](../../docs/architecture.md) and [docs/benchmarks.md](../../docs/benchmarks.md).

| Каталог | Зона ответственности |
| --- | --- |
| `crates/deskdive-core` | Состояние сессии, часы, таймлайн, топология маршрутизации и явные `[boundaries]`. |
| `crates/deskdive-platform` | Нативный захват экрана, аудио, ввод и хуки перехвата для Linux (X11/Wayland), macOS (14.2+) и Windows. |
| `crates/deskdive-adapters` | Протоколы моделей, разбор инструментов, память SQLite, stdio MCP, локальный IPC, конфиг, учетные данные и запись. |
| `crates/deskdive` | Команды CLI, плавающий HUD и сборка рантайма. |
| `tests/blackbox/` | Независимые сквозные тесты реального бинарника `deskdive` на трех ОС. |

![DeskDive binary footprint](../../assets/deskdive-benchmarks.png)

---

## DeskDive vs OpenAI Skydive

| Dimension | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| Лицензия | `MIT OR Apache-2.0` | Проприетарная |
| Модели и оплата | Подписки агентов, локальные модели или совместимые эндпоинты | Только модели OpenAI |
| Платформы | Linux (X11 и Wayland), macOS, Windows | macOS и Windows (без Linux) |
| Интерфейсы | CLI, MCP для 7 хостов, запуск CLI, запись экрана | UI десктоп-приложения |
| Перехват и границы | Нативные хуки ОС стопят сразу, HUD скрыт на скриншотах, явные `[boundaries]` | Управление внутри приложения |
| Проверки и тесты | 100% независимые black-box тесты реального бинарника на 3 ОС | Закрытый код |
| Размер | Один Rust-бинарник (`<= 25 MiB`) | Проприетарное приложение |

---

## Участие и сотрудничество

Проект остается простым в сопровождении благодаря двум правилам:

1. **Black-box тесты на реальном бинарнике.** Внутри `crates/` нет unit-тестов. К каждому исправлению добавляется тест в `tests/blackbox/`, который падает до правки и проходит после.
2. **Двухтрековые PR (без лишних rebase).**
   - **Небольшие правки напрямую:** точечные багфиксы, локальные правки ОС и протоколов, black-box тесты, интеграции хостов и документация (до 3 открытых PR от автора).
   - **Крупные изменения (`queued-for-consolidation`):** новые функции, зависимости, базовые контракты или CI сначала согласуются в Issue, затем пакетно входят в релиз с `Co-authored-by` и упоминанием в Release Notes.

**Где особенно нужны отчеты с реального железа:** macOS 14.2+, Linux Wayland (Hyprland, KDE, GNOME, Sway), Windows multi-monitor DPI и UIA, а также задержки живых WebSocket и локальных vision-серверов. Подробности: [CONTRIBUTING.md](../../CONTRIBUTING.md) и [GOVERNANCE.md](../../GOVERNANCE.md).

---

## FAQ

- **Нужен ли отдельный API-ключ?** Нет, если вы уже пользуетесь одним из 7 поддерживаемых агентов.
- **Нужен ли GPU?** Нет. `self-check`, `doctor` и облачные или агентские сценарии работают на CPU.
- **Как остановить мгновенно?** Сдвиньте мышь, нажмите клавишу или выполните `deskdive stop`.
- **Откуда скачивать официально?** Только с GitHub Releases и `deskdive.dev`, с проверкой `SHA256SUMS`.

---

- [docs/getting-started.md](../../docs/getting-started.md) · [docs/cli.md](../../docs/cli.md) · [docs/configuration.md](../../docs/configuration.md) · [docs/benchmarks.md](../../docs/benchmarks.md) · [SECURITY.md](../../SECURITY.md) · [CONTRIBUTING.md](../../CONTRIBUTING.md)
- Официальный сайт: [deskdive.dev](https://deskdive.dev/ru/) · [github.com/lymvista/DeskDive](https://github.com/lymvista/DeskDive)
