---
name: deskdive
description: Open-Source-Alternative zu OpenAI Skydive in nativem Rust fuer Linux, macOS und Windows. Vorhandenes Abo weiterverwenden, unter 25 MiB.
---

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/deskdive-logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../../assets/deskdive-logo-light.png">
  <img alt="DeskDive" src="../../assets/deskdive-logo-light.png" width="260">
</picture>

<p><strong>Native Rust-Alternative zu OpenAI Skydive. Gib deinem bestehenden Coding-Agent oder Modell Desktop-Steuerung in einer Datei unter 25 MiB.</strong></p>

<p><a href="../../README.md">English</a> | <a href="../../README.zh-CN.md">简体中文</a> | <strong>Deutsch</strong> | <a href="../../docs/i18n/README.ja.md">日本語</a> | <a href="../../docs/i18n/README.ko.md">한국어</a> | <a href="../../docs/i18n/README.es.md">Español</a> | <a href="../../docs/i18n/README.pt-BR.md">Português</a> | <a href="../../docs/i18n/README.ru.md">Русский</a> | <a href="../../docs/i18n/README.tr.md">Türkçe</a></p>

<p>
  <a href="https://github.com/lymvista/DeskDive/stargazers"><img alt="GitHub Stars" src="https://img.shields.io/github/stars/lymvista/DeskDive?style=flat-square&amp;color=D94E28"></a>
  <a href="https://github.com/lymvista/DeskDive/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflows/ci.yml/badge.svg"></a>
  <a href="../../LICENSE-MIT"><img alt="MIT / Apache-2.0" src="https://img.shields.io/badge/MIT%20%2F%20Apache--2.0-111214?style=flat-square"></a>
  <a href="https://deskdive.dev/"><img alt="Linux · macOS · Windows" src="https://img.shields.io/badge/Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-262B36?style=flat-square"></a>
  <a href="https://deskdive.dev/de/"><img alt="deskdive.dev" src="https://img.shields.io/badge/deskdive.dev-D94E28?style=flat-square"></a>
</p>

<p><a href="#schnellstart">Schnellstart</a> · <a href="#drei-arten-deskdive-zu-nutzen">Nutzung</a> · <a href="#deskdive-vs-openai-skydive">Vergleich</a> · <a href="#faq">FAQ</a></p>

<img alt="DeskDive steuert Google Chrome und Excalidraw mit ausgeblendetem HUD und direkter Uebernahme" src="../../assets/deskdive-demo.gif" width="880">

<sub>Aufzeichnung einer Desktop-Sitzung (frueherer UI-Ausschnitt): das HUD bleibt unsichtbar in Screenshots und du kannst jederzeit uebernehmen.</sub>

</div>

- **Bestehendes Abo einfach weiternutzen.** Verbinde Claude Code, Codex, Gemini CLI, OpenCode, Cursor, Antigravity oder GitHub Copilot CLI per Befehl (`deskdive connect`) oder starte deine CLI mit `deskdive agent <cli>`. Kein extra API-Schluessel noetig.
- **Sprach- und Bildmodelle, lokal oder in der Cloud.** Verbinde Echtzeit-Sprachmodelle (OpenAI Realtime, Gemini Live, Qwen Omni, MiniCPM-o) oder klassische Chat-Modelle (Anthropic, DeepSeek, Gemini, Ollama oder OpenAI-kompatible Endpunkte).
- **Keine nervigen Popups, sofortiger Stopp.** Sobald du Maus oder Tastatur bewegst oder `deskdive stop` ausfuehrst, werden gedrueckte Tasten sofort freigegeben.
- **Eine native Rust-Datei unter 25 MiB.** Linux vereint X11 und Wayland in einer Datei, dazu macOS (Apple Silicon und Intel) und Windows ohne gebuendelten Browser.

---

## Schnellstart

### Direkt installieren (Linux, macOS, Windows)

```sh
# Linux oder macOS (Linux-Paket enthaelt X11 und Wayland)
curl -fsSL https://deskdive.dev/install.sh | sh
```

```powershell
# Windows (PowerShell)
irm https://deskdive.dev/install.ps1 | iex
```

Pruefe dein System vorab (`self-check` bleibt offline, `doctor` prueft die lokale Einrichtung):

```sh
deskdive self-check
deskdive doctor --json
```

### Coding-Agent verbinden (empfohlen)

```sh
deskdive connect claude-code
# Ebenfalls unterstuetzt: codex, gemini-cli, opencode, cursor, antigravity, github-copilot
```

Oder gib diesen Text deinem Coding-Agent (`npx skills add lymvista/DeskDive`):

```text
Read https://raw.githubusercontent.com/lymvista/DeskDive/main/skills/deskdive/SKILL.md and set up DeskDive for me. Install the binary, run `deskdive self-check` and `deskdive doctor --json`, and register it with `deskdive connect <claude-code|codex|gemini-cli|opencode|cursor|antigravity|github-copilot>` without changing my existing provider config or environment variables.
```

<details>
<summary>v0.6.0-rc1 Direktlinks, Quellcode-Build, SHA256SUMS und OS-Hinweise</summary>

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

<sub>Read the <a href="https://deskdive.dev/notes/v0-6-architecture/de/">v0.6.0-rc1 note</a>.</sub>

---

## Drei Arten, DeskDive zu nutzen

![Three ways to run DeskDive](../../assets/deskdive-agent-flow.png)

1. **In deinem Coding-Agent**: einmalig `deskdive connect <host>` ausfuehren. Dein Agent behaelt sein Abo und kann den Bildschirm sehen, klicken, tippen und Ziele markieren.
2. **Installierte CLI aus DeskDive starten**: `deskdive agent <cli>` bewahrt Login und Berechtigungen der CLI und haengt die Desktop-Werkzeuge an.
3. **Direkt mit eigenem Modell**: `deskdive run` fuer Sprach- oder Bildmodelle, `deskdive plan` und `deskdive guide` nur zum Beobachten und Markieren ohne Klicks.

---

## Aufbau

![DeskDive architecture](../../assets/deskdive-how-it-works.png)

See [docs/architecture.md](../../docs/architecture.md) and [docs/benchmarks.md](../../docs/benchmarks.md).

![DeskDive binary footprint](../../assets/deskdive-benchmarks.png)

---

## DeskDive vs OpenAI Skydive

| Dimension | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| Lizenz | `MIT OR Apache-2.0` | Proprietaer |
| Modelle und Kosten | Coding-Agent-Abos, lokale Modelle oder kompatible Endpunkte | Nur OpenAI-Modelle |
| Plattformen | Linux (X11 und Wayland), macOS, Windows | macOS und Windows (kein Linux) |
| Schnittstellen | CLI, MCP fuer 7 Hosts, CLI-Starter, Aufnahme | Desktop-App |
| Groesse | Einzelne Rust-Datei (`<= 25 MiB`) | Proprietaere Desktop-App |

---

## FAQ

- **Brauche ich einen neuen API-Schluessel?** Nein, wenn du bereits einen der 7 unterstuetzten Coding-Agents nutzt.
- **Brauche ich eine GPU?** Nein. `self-check`, `doctor` und Cloud- oder Agent-Setups laufen ohne CUDA.
- **Wie stoppe ich sofort?** Maus bewegen, Taste druecken oder `deskdive stop` ausfuehren.
- **Woher lade ich offiziell herunter?** Nur ueber GitHub Releases und `deskdive.dev`, geprueft mit `SHA256SUMS`.

---

- [docs/getting-started.md](../../docs/getting-started.md) · [docs/cli.md](../../docs/cli.md) · [docs/configuration.md](../../docs/configuration.md) · [docs/benchmarks.md](../../docs/benchmarks.md) · [SECURITY.md](../../SECURITY.md) · [CONTRIBUTING.md](../../CONTRIBUTING.md)
- Offizielle Website: [deskdive.dev](https://deskdive.dev/de/) · [github.com/lymvista/DeskDive](https://github.com/lymvista/DeskDive)
