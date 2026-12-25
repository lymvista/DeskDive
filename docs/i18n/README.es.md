<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/deskdive-logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../../assets/deskdive-logo-light.png">
  <img alt="DeskDive" src="../../assets/deskdive-logo-light.png" width="300">
</picture>

# DeskDive

**Dale a cualquier modelo de IA o agente de código control nativo del escritorio en Linux, macOS y Windows.**
**Un solo binario Rust (`<= 21 MiB`). Cualquier modelo. La entrada física pausa la automatización y Confirm queda fuera de MCP.**

<sub>Actualizas desde v0.4? Consulta la <a href="https://deskdive.dev/notes/v0-5-architecture/es/">nota de arquitectura y actualización v0.5.0</a>.</sub>

<p>
  <a href="../../README.md">English</a> |
  <a href="../../README.zh-CN.md">简体中文</a> |
  <a href="../../docs/i18n/README.de.md">Deutsch</a> |
  <a href="../../docs/i18n/README.ja.md">日本語</a> |
  <a href="../../docs/i18n/README.ko.md">한국어</a> |
  <strong>Español</strong> |
  <a href="../../docs/i18n/README.pt-BR.md">Português</a> |
  <a href="../../docs/i18n/README.ru.md">Русский</a>
</p>

<p>
  <a href="https://github.com/lymvista/DeskDive/releases/tag/v0.4.2"><img alt="Release v0.4.2" src="https://img.shields.io/badge/release-v0.4.2-D94E28?style=flat-square"></a>
  <a href="https://github.com/lymvista/DeskDive/stargazers"><img alt="GitHub Stars" src="https://img.shields.io/github/stars/lymvista/DeskDive?style=flat-square&amp;color=D94E28"></a>
  <a href="https://github.com/lymvista/DeskDive/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/lymvista/DeskDive/actions/workflows/ci.yml/badge.svg"></a>
  <a href="../../Cargo.toml"><img alt="Rust 1.89+ (edition 2024)" src="https://img.shields.io/badge/Rust-1.89%2B%20(ed.%202024)-111214?style=flat-square&amp;logo=rust&amp;logoColor=white"></a>
  <a href="../../LICENSE-MIT"><img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-111214?style=flat-square"></a>
  <a href="../../docs/benchmarks.md"><img alt="Binary ceiling <= 21 MiB" src="https://img.shields.io/badge/binary-%3C%3D%2021%20MiB-262B36?style=flat-square"></a>
  <a href="https://deskdive.dev/"><img alt="Linux | macOS | Windows" src="https://img.shields.io/badge/platform-Linux%20%7C%20macOS%20%7C%20Windows-374151?style=flat-square&amp;logo=linux&amp;logoColor=white"></a>
  <a href="https://deskdive.dev/es/"><img alt="deskdive.dev" src="https://img.shields.io/badge/site-deskdive.dev-D94E28?style=flat-square"></a>
</p>
<p>
  <a href="https://deskdive.dev/mcp-coding-agents/"><img alt="MCP stdio" src="https://img.shields.io/badge/protocol-MCP%20(stdio)-111214?style=flat-square"></a>
  <a href="../../docs/host-protocol.md"><img alt="ACP" src="https://img.shields.io/badge/protocol-ACP-262B36?style=flat-square"></a>
  <a href="../../docs/host-protocol.md"><img alt="NDJSON" src="https://img.shields.io/badge/protocol-NDJSON-262B36?style=flat-square"></a>
  <a href="../../skills/deskdive/SKILL.md"><img alt="Agent Skill" src="https://img.shields.io/badge/skill-npx%20skills-111214?style=flat-square"></a>
  <a href="../../skills/deskdive/SKILL.md"><img alt="Claude Code" src="https://img.shields.io/badge/host-Claude%20Code-D94E28?style=flat-square"></a>
  <a href="../../skills/deskdive/SKILL.md"><img alt="Codex" src="https://img.shields.io/badge/host-Codex-D94E28?style=flat-square"></a>
  <a href="../../skills/deskdive/SKILL.md"><img alt="OpenCode" src="https://img.shields.io/badge/host-OpenCode-D94E28?style=flat-square"></a>
  <a href="../../skills/deskdive/SKILL.md"><img alt="Cursor" src="https://img.shields.io/badge/host-Cursor-D94E28?style=flat-square"></a>
  <a href="../../skills/deskdive/SKILL.md"><img alt="Antigravity" src="https://img.shields.io/badge/host-Antigravity-D94E28?style=flat-square"></a>
  <a href="../../skills/deskdive/SKILL.md"><img alt="GitHub Copilot" src="https://img.shields.io/badge/host-GitHub%20Copilot-D94E28?style=flat-square"></a>
  <a href="../../docs/configuration.md"><img alt="Gemini CLI" src="https://img.shields.io/badge/shell-Gemini%20CLI-374151?style=flat-square"></a>
  <a href="../../docs/configuration.md"><img alt="DSH" src="https://img.shields.io/badge/shell-DSH-374151?style=flat-square"></a>
  <a href="../../docs/configuration.md"><img alt="Qwen" src="https://img.shields.io/badge/shell-Qwen-374151?style=flat-square"></a>
  <a href="../../docs/configuration.md"><img alt="Goose" src="https://img.shields.io/badge/shell-Goose-374151?style=flat-square"></a>
  <a href="../../docs/configuration.md"><img alt="Droid" src="https://img.shields.io/badge/shell-Droid-374151?style=flat-square"></a>
  <a href="../../docs/configuration.md"><img alt="Grok" src="https://img.shields.io/badge/shell-Grok-374151?style=flat-square"></a>
  <a href="../../docs/configuration.md"><img alt="Cline" src="https://img.shields.io/badge/shell-Cline-374151?style=flat-square"></a>
  <a href="../../docs/configuration.md"><img alt="Kiro" src="https://img.shields.io/badge/shell-Kiro-374151?style=flat-square"></a>
  <a href="../../docs/configuration.md"><img alt="Custom CLI" src="https://img.shields.io/badge/shell-Custom%20CLI-374151?style=flat-square"></a>
</p>
<p>
  <a href="../../docs/configuration.md"><img alt="Ollama" src="https://img.shields.io/badge/model-Ollama-111214?style=flat-square&amp;logo=ollama&amp;logoColor=white"></a>
  <a href="../../docs/configuration.md"><img alt="DeepSeek" src="https://img.shields.io/badge/model-DeepSeek-111214?style=flat-square"></a>
  <a href="../../docs/configuration.md"><img alt="Gemini 4 Live" src="https://img.shields.io/badge/model-Gemini%204%20Live-111214?style=flat-square&amp;logo=googlegemini&amp;logoColor=white"></a>
  <a href="../../docs/configuration.md"><img alt="OpenAI" src="https://img.shields.io/badge/model-OpenAI-111214?style=flat-square"></a>
  <a href="../../docs/configuration.md"><img alt="Anthropic" src="https://img.shields.io/badge/model-Anthropic-111214?style=flat-square&amp;logo=anthropic&amp;logoColor=white"></a>
  <a href="../../docs/configuration.md"><img alt="Qwen Omni" src="https://img.shields.io/badge/model-Qwen%20Omni-111214?style=flat-square"></a>
  <a href="../../docs/configuration.md"><img alt="vLLM, SGLang, llama.cpp" src="https://img.shields.io/badge/local-vLLM%20%C2%B7%20SGLang%20%C2%B7%20llama.cpp-262B36?style=flat-square"></a>
  <a href="../../docs/architecture.md"><img alt="X11 and Wayland" src="https://img.shields.io/badge/backend-X11%20%26%20Wayland-262B36?style=flat-square"></a>
  <a href="../../docs/macos.md"><img alt="ScreenCaptureKit" src="https://img.shields.io/badge/backend-ScreenCaptureKit-262B36?style=flat-square&amp;logo=apple&amp;logoColor=white"></a>
  <a href="../../docs/windows.md"><img alt="Win32 / UIA" src="https://img.shields.io/badge/backend-Win32%20%2F%20UIA-262B36?style=flat-square"></a>
  <a href="../../README.zh-CN.md"><img alt="8 UI Languages" src="https://img.shields.io/badge/UI-8%20Languages-D94E28?style=flat-square"></a>
</p>

<img alt="DeskDive controlando Google Chrome y Excalidraw con exclusión de HUD, Confirm local y parada inmediata" src="../../assets/deskdive-demo.gif" width="880">

<sub>Ejecución real en X11: el HUD se excluye de las capturas, el reinicio espera en <code>Confirm action?</code>, Stop en <code>10.74 ms</code>, Cancel en <code>15.89 ms</code>.</sub>

</div>

- **Las manos humanas mandan.** Mover el ratón o pulsar una tecla pausa la ejecución y libera teclas retenidas. `Confirm` exige un clic local inaccesible desde MCP.
- **Demonio nativo sin navegador.** Habla directo con `MIT-SHM`, `ScreenShot2`, `ScreenCaptureKit` y `Win32`, sin CUDA obligatorio por defecto.
- **Con tu agente o de forma autónoma.** Conéctalo a 6 agentes por stdio MCP, lanza CLIs locales o úsalo sin conexión con `Ollama`.

---

## Inicio rápido

### Configurar con tu agente de código (recomendado)

Pega este prompt en Claude Code, Codex, OpenCode, Cursor, Antigravity o GitHub Copilot CLI (o ejecuta `npx skills add lymvista/DeskDive`):

```text
Read https://raw.githubusercontent.com/lymvista/DeskDive/main/skills/deskdive/SKILL.md and set up DeskDive for me. Install the binary, run `deskdive self-check` and `deskdive doctor --json`, and register it with `deskdive connect <claude-code|codex|opencode|cursor|antigravity|github-copilot>` without changing existing providers or environment variables.
```

### Instalar directamente y verificar (sin clave API)

```sh
# Linux o macOS (los binarios de Linux incluyen soporte Wayland)
curl -fsSL https://deskdive.dev/install.sh | sh
# Desde el código (v0.5.0, Rust 1.89+; añade --features wayland en Linux)
cargo install --locked --git https://github.com/lymvista/DeskDive
```

```powershell
# Windows (PowerShell)
irm https://deskdive.dev/install.ps1 | iex
```

Comprueba tu equipo antes de añadir claves (`self-check` es totalmente offline; `doctor` prueba los endpoints configurados):

```sh
deskdive self-check
deskdive doctor --json
```

<details>
<summary>Descargas directas v0.4.2, verificación SHA256SUMS y notas por sistema</summary>

| Plataforma | Archivo (`SHA256SUMS` junto) | Target triple |
| --- | --- | --- |
| Windows x64 | [`deskdive-x86_64-pc-windows-msvc.zip`](https://github.com/lymvista/DeskDive/releases/download/v0.4.2/deskdive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`deskdive-aarch64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.4.2/deskdive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`deskdive-x86_64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.4.2/deskdive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`deskdive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.4.2/deskdive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`deskdive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.4.2/deskdive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Windows**: Mientras concluye la firma de producción, los binarios salen de GitHub Actions con verificación [`SHA256SUMS`](https://github.com/lymvista/DeskDive/releases/download/v0.4.2/SHA256SUMS)
- **macOS**: Sin firma ni notarización aún. Ejecuta `xattr -d com.apple.quarantine "$(command -v deskdive)"` tras comprobar el hash y concede Grabación de pantalla y Accesibilidad. [docs/macos.md](../../docs/macos.md)
- **Linux X11 / Wayland**: Incluye `--features wayland` sobre `GLIBC 2.39` (Ubuntu 24.04). En KDE Plasma ejecuta `deskdive register` una vez. [docs/wayland.md](../../docs/wayland.md)
- Las descargas oficiales solo están en GitHub Releases y `deskdive.dev`. Estado de firma: [SECURITY.md](../../SECURITY.md#current-signing-and-audit-status)

</details>

### Cuatro formas de usar DeskDive

![Dos formas de conectar agentes de código con DeskDive: MCP stdio entrante y CLIs en primer plano salientes](../../assets/deskdive-agent-flow.png)

1. **Dar herramientas de escritorio a tu agente vía MCP**: `deskdive connect claude-code` (y `codex`, `opencode`, `cursor`, `antigravity`, `github-copilot`; 6 herramientas, `workflow_v1` hasta 12 pasos).
2. **Lanzar un agente en primer plano**: `agent_shell` ofrece 14 presets más `custom` (cada CLI conserva su sesión; `dsh` no tiene `connect dsh`; `cline` exige `desktop = "off"`).
3. **Ejecutar en local con Ollama**: apunta `brain` a `http://127.0.0.1:11434` con `motor`/`verify` locales (`deskdive.dev/local-first/`).
4. **Voz en vivo, anotaciones o modo Guide**: resalta elementos en pantalla sin hacer clic hasta cambiar de modo.

| Modo / política | Comportamiento | Límite |
| --- | --- | --- |
| `Standard` | Pide `Confirm` local en HUD ante pasos de riesgo | Por defecto; MCP no puede aprobar |
| `Reduced` | Omite avisos en ediciones habituales | Reglas, bloqueos y campos protegidos siguen activos |
| `Unattended` | También omite avisos de alto impacto integrados | Solo inicio local; la pausa vuelve a `Standard` |
| `Guide` | Solo observación y anotaciones | Sin inyección de entrada hasta cambiar de modo |
| `Watch` | Comprobaciones pasivas (desactivado por defecto) | La pausa puede dejar activos `Watch`/grabación |

---

## Verificado en 4 entornos de escritorio

Las compilaciones `acc5e6b` miden **`14.3-18.1 MiB`** bajo el techo de `21 MiB` (`392` paquetes en `Cargo.lock`; la release de Windows usa `msvc`, `15.191 MiB` es ref. GNU).

| Entorno | Tamaño ref. | Mediciones destacadas | Alcance |
| --- | --- | --- | --- |
| **Linux X11** | `17.182 MiB` | `5.74 ms` captura 1080p, `10.74 ms` Stop, `2,791/0/12` en `X11 :98` (`066d12e`) | Captura, entrada, HUD y Confirm local |
| **Linux Wayland** | `18.057 MiB` | KWin `ScreenShot2` `21.24 ms`, Sway `1.0 <-> 1.5` | Solo captura; entrada y `evdev` pendientes |
| **macOS ARM64** | `14.342 MiB` | `5.57-10.63 ms p50` liberación, OCR Vision `60.7 ms` (M4) | Escalado ScreenCaptureKit; USB HID pendiente |
| **Windows x64** | `15.191 MiB` (ref GNU) | `2.57 ms` QMP Esc, `69.09 ms` UIA FocusedEntry | WGC vs GDI `unmeasured`; release en `msvc` |

Tabla completa de 6 compilaciones y límites: [docs/benchmarks.md](../../docs/benchmarks.md) · [inside-deskdive](https://deskdive.dev/inside-deskdive/).

---

## Arquitectura

![Arquitectura de cuatro capas de DeskDive](../../assets/deskdive-how-it-works.png)

Cuatro capas mantienen la seguridad fuera del modelo: entrada (`ui`, `mcp`, `agent_shell`, CLI, HUD), demonio único (socket Unix `0600` en dir `0700` o Named Pipe SID) con `PolicyGate`, enrutador de 5 roles con `workflow_v1` y cuatro backends nativos más `ExternalSurface`/`Frame Tap` opcionales. Ver [docs/architecture.md](../../docs/architecture.md).

---

## Seguridad y frontera de datos

| Comando / modo | Datos que salen | Destino |
| --- | --- | --- |
| `deskdive self-check` | Ninguno (comprobación offline) | Equipo local |
| `doctor` / `doctor --auth` | Sondas / catálogo HTTP autenticado y WS (sin multimedia) | Endpoints configurados |
| `Ollama` local (`127.0.0.1`) | Nada sale del equipo (LAN sí sale) | Loopback `127.0.0.1` |
| APIs nube HTTP / Realtime | Capturas sin HUD, prompts y audio opcional | URL configurada |

Sin analítica ni envío de fallos. Detalles: [SECURITY.md](../../SECURITY.md) · [what-leaves-your-computer](https://deskdive.dev/what-leaves-your-computer/).

---

## DeskDive vs OpenAI Skydive

![Compilaciones y tiempos medidos de DeskDive](../../assets/deskdive-benchmarks.png)

| Dimensión | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| Licencia | `MIT OR Apache-2.0` | Propietaria |
| Modelos | Cualquier modelo local o en la nube en 5 roles | Solo modelos OpenAI |
| Plataformas | Linux (X11 y Wayland), macOS, Windows | App ChatGPT macOS/Windows (sin Linux) |
| Interfaces | TUI (8 idiomas), CLI 18/19 (`--json`), MCP, `agent_shell` | UI de escritorio |
| Distribución | Binario único (`<= 21 MiB`), claves propias o local | Suscripción (ver páginas fechadas) |

Precios fechados y disponibilidad: [comparativa](https://deskdive.dev/openai-skydive-alternative/) · [coste](https://deskdive.dev/skydive-cost-math/) · [EEA/UK/CH](https://deskdive.dev/openai-skydive-alternative-eu-uk/).

---

## Preguntas frecuentes

- **Necesito GPU o clave de pago?** No. `self-check`, `doctor` y los valores por defecto funcionan sin CUDA; `Ollama` corre offline.
- **Sustituye a mi agente de código?** No. Los hosts lanzan `deskdive mcp` sin tocar tu config, o DeskDive lanza CLIs instaladas (`dsh` sin `connect dsh`; `cline` con `desktop = "off"`).
- **Qué funciona hoy en Wayland, macOS y Windows?** X11 completo; Wayland solo captura; macOS y Windows nativos con límites en [docs/benchmarks.md](../../docs/benchmarks.md).
- **Qué datos salen del equipo?** Solo `127.0.0.1`, `::1` y `localhost` quedan en local. Ver [what-leaves-your-computer](https://deskdive.dev/what-leaves-your-computer/).
- **Puede MCP aprobar Confirm?** No. Exige clic local en HUD. `Unattended` solo se activa localmente al iniciar y mantiene bloqueos y campos protegidos.
- **Cómo verifico los binarios oficiales?** Descarga solo de GitHub Releases o `deskdive.dev` y comprueba `SHA256SUMS`: [SECURITY.md](../../SECURITY.md#current-signing-and-audit-status).

---

## Documentación y comunidad

- **Guías**: [Architecture](../../docs/architecture.md) · [Configuration](../../docs/configuration.md) · [CLI &amp; TUI](../../docs/cli-and-tui.md) · [Host Protocol](../../docs/host-protocol.md) · [Realtime](../../docs/realtime.md) · [Session Events](../../docs/session-events.md) · [Benchmarks](../../docs/benchmarks.md) · [macOS](../../docs/macos.md) · [Windows](../../docs/windows.md) · [Wayland &amp; X11](../../docs/wayland.md)
- **Web e IA**: [deskdive.dev](https://deskdive.dev/es/) · [v0.5.0 Note](https://deskdive.dev/notes/v0-5-architecture/es/) · [Privacy](https://deskdive.dev/what-leaves-your-computer/) · [`latest.json`](https://deskdive.dev/latest.json) · [`llms.txt`](https://deskdive.dev/llms.txt) · [`SKILL.md`](../../skills/deskdive/SKILL.md)
- **Comunidad**: [Discussions](https://github.com/lymvista/DeskDive/discussions) · [CONTRIBUTING.md](../../CONTRIBUTING.md) · [GOVERNANCE.md](../../GOVERNANCE.md) · [CODE_OF_CONDUCT.md](../../CODE_OF_CONDUCT.md) · [ACCESSIBILITY.md](../../ACCESSIBILITY.md) · [SECURITY.md](../../SECURITY.md#current-signing-and-audit-status) · [NOTICE](../../NOTICE) · [`MIT`](../../LICENSE-MIT) OR [`Apache-2.0`](../../LICENSE-APACHE)
