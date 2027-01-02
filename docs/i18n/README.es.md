---
name: deskdive
description: Alternativa de codigo abierto en Rust nativo a OpenAI Skydive para Linux, macOS y Windows. Reutiliza tu suscripcion actual en un binario de menos de 25 MiB.
---

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/deskdive-logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../../assets/deskdive-logo-light.png">
  <img alt="DeskDive" src="../../assets/deskdive-logo-light.png" width="260">
</picture>

<p><strong>Alternativa de codigo abierto en Rust nativo a OpenAI Skydive. Da control de escritorio al agente o modelo que ya pagas en un solo binario de menos de 25 MiB.</strong></p>

<p><a href="../../README.md">English</a> | <a href="../../README.zh-CN.md">简体中文</a> | <a href="../../docs/i18n/README.de.md">Deutsch</a> | <a href="../../docs/i18n/README.ja.md">日本語</a> | <a href="../../docs/i18n/README.ko.md">한국어</a> | <strong>Español</strong> | <a href="../../docs/i18n/README.pt-BR.md">Português</a> | <a href="../../docs/i18n/README.ru.md">Русский</a> | <a href="../../docs/i18n/README.tr.md">Türkçe</a></p>

<p>
  <a href="https://github.com/lymvista/DeskDive/stargazers"><img alt="GitHub Stars" src="https://img.shields.io/github/stars/lymvista/DeskDive?style=flat-square&amp;color=D94E28"></a>
  <a href="https://github.com/lymvista/DeskDive/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflows/ci.yml/badge.svg"></a>
  <a href="../../LICENSE-MIT"><img alt="MIT / Apache-2.0" src="https://img.shields.io/badge/MIT%20%2F%20Apache--2.0-111214?style=flat-square"></a>
  <a href="https://deskdive.dev/"><img alt="Linux · macOS · Windows" src="https://img.shields.io/badge/Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-262B36?style=flat-square"></a>
  <a href="https://deskdive.dev/es/"><img alt="deskdive.dev" src="https://img.shields.io/badge/deskdive.dev-D94E28?style=flat-square"></a>
</p>

<p><a href="#inicio-rapido">Inicio rapido</a> · <a href="#tres-formas-de-usar-deskdive">Como usar</a> · <a href="#deskdive-vs-openai-skydive">Comparativa</a> · <a href="#faq">FAQ</a></p>

<img alt="DeskDive operando Google Chrome y Excalidraw con HUD oculto en capturas y pausa fisica inmediata" src="../../assets/deskdive-demo.gif" width="880">

<sub>Grabacion de escritorio (clip de UI anterior): el HUD no aparece en las capturas y puedes retomar el control en cualquier momento.</sub>

</div>

- **Usa la suscripcion que ya pagas.** Conecta Claude Code, Codex, Gemini CLI, OpenCode, Cursor, Antigravity o GitHub Copilot CLI con un comando, o inicia tu CLI con `deskdive agent <cli>`. No hace falta otra clave API.
- **Modelos de voz y vision, locales o en la nube.** Conecta OpenAI Realtime, Gemini Live, Qwen Omni, MiniCPM-o o Anthropic, DeepSeek, Gemini, Ollama y endpoints compatibles con OpenAI.
- **Sin ventanas emergentes, parada inmediata.** Mover el raton, pulsar una tecla o ejecutar `deskdive stop` libera teclas y detiene la sesion al instante.
- **Un binario Rust nativo bajo 25 MiB.** Linux incluye X11 y Wayland en un solo binario, junto con macOS y Windows sin navegador integrado.

---

## Inicio rapido

### Instalacion directa (Linux, macOS, Windows)

```sh
# Linux o macOS (el binario de Linux cubre X11 y Wayland)
curl -fsSL https://deskdive.dev/install.sh | sh
```

```powershell
# Windows (PowerShell)
irm https://deskdive.dev/install.ps1 | iex
```

Comprueba tu equipo antes de configurar claves (`self-check` es offline; `doctor` revisa el entorno local):

```sh
deskdive self-check
deskdive doctor --json
```

### Conectar tu agente de codigo (recomendado)

```sh
deskdive connect claude-code
# Tambien compatible: codex, gemini-cli, opencode, cursor, antigravity, github-copilot
```

O pega esto en tu agente (`npx skills add lymvista/DeskDive` disponible):

```text
Read https://raw.githubusercontent.com/lymvista/DeskDive/main/skills/deskdive/SKILL.md and set up DeskDive for me. Install the binary, run `deskdive self-check` and `deskdive doctor --json`, and register it with `deskdive connect <claude-code|codex|gemini-cli|opencode|cursor|antigravity|github-copilot>` without changing my existing provider config or environment variables.
```

<details>
<summary>Archivos directos v0.6.0-rc4, compilacion desde fuente, SHA256SUMS y notas por SO</summary>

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

<sub>Read the <a href="https://deskdive.dev/notes/v0-6-architecture/es/">v0.6.0-rc1 note</a>.</sub>

---

## Tres formas de usar DeskDive

![Three ways to run DeskDive](../../assets/deskdive-agent-flow.png)

1. **Dentro de tu agente**: ejecuta `deskdive connect <host>` una vez para conservar tu suscripcion y anadir observacion, clic, teclado y marcas en pantalla.
2. **Lanzar tu CLI desde DeskDive**: ejecuta `deskdive agent <cli>` manteniendo su sesion y permisos.
3. **Directamente con tu modelo**: usa `deskdive run`, o `deskdive plan` y `deskdive guide` para observar y resaltar sin hacer clic.

---

## Por que los ingenieros cambian a DeskDive

- **Conserva la suscripcion que ya pagas.** Conecta Claude Code, Codex, Gemini CLI, OpenCode, Cursor, Antigravity o GitHub Copilot CLI con un solo comando. Tu sesion, permisos y plan siguen intactos, sin pagar otra factura API.
- **Voz en tiempo real y vision sin atarte a un motor.** Se comunica con modelos de voz bidireccional y modelos HTTP de vision, locales o en la nube. Los motores de inferencia viven fuera del binario, asi que cambiar de modelo no espera un lanzamiento de DeskDive.
- **Prioridad humana a nivel de sistema.** Sin ventanas emergentes de confirmacion. Los hooks nativos detectan tu raton o teclado fisico y sueltan todas las teclas al instante; el HUD no sale en capturas y `[boundaries]` excluye apps y regiones privadas.
- **Suficientemente pequeno para cualquier equipo.** Cada binario limpio se mantiene por debajo de 25 MiB en Windows, macOS (Apple Silicon e Intel) y Linux (X11 y Wayland juntos). Sin Electron ni navegador integrado, con `SHA256SUMS` en cada descarga.
- **Reconstruido en pequeno y 100% probado en caja negra.** El codigo bajo de 320.573 a 34.422 lineas publicas en cuatro crates. No hay pruebas unitarias internas fragiles en `crates/`: `tests/blackbox/` ejecuta el binario real de extremo a extremo en Linux, macOS y Windows CI.

---

## Arquitectura

![DeskDive architecture](../../assets/deskdive-how-it-works.png)

See [docs/architecture.md](../../docs/architecture.md) and [docs/benchmarks.md](../../docs/benchmarks.md).

| Directorio | Responsabilidad |
| --- | --- |
| `crates/deskdive-core` | Estado de sesion, reloj, linea temporal, topologia de rutas y `[boundaries]` explicitos. |
| `crates/deskdive-platform` | Captura, audio, entrada y hooks de parada fisica nativos en Linux (X11/Wayland), macOS (14.2+) y Windows. |
| `crates/deskdive-adapters` | Protocolos de modelos, lectura de herramientas, memoria SQLite, stdio MCP, IPC local, config, credenciales y grabacion opcional. |
| `crates/deskdive` | Comandos CLI, HUD flotante y cableado en ejecucion. |
| `tests/blackbox/` | Pruebas independientes de extremo a extremo contra el binario `deskdive` compilado en 3 SO. |

![DeskDive binary footprint](../../assets/deskdive-benchmarks.png)

---

## DeskDive vs OpenAI Skydive

| Dimension | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| Licencia | `MIT OR Apache-2.0` | Propietaria |
| Modelos y coste | Suscripciones de agentes, modelos locales o endpoints compatibles | Solo modelos de OpenAI |
| Plataformas | Linux (X11 y Wayland), macOS, Windows | macOS y Windows (sin Linux) |
| Interfaces | CLI, MCP para 7 hosts, lanzador CLI, grabacion | App de escritorio |
| Control humano y limites | Hooks del SO detienen al instante, HUD oculto en capturas, `[boundaries]` explicitos | Controles gestionados por la app |
| Verificacion y pruebas | 100% pruebas de caja negra contra el binario real en 3 SO | Codigo cerrado |
| Distribucion | Un binario Rust (`<= 25 MiB`) | App propietaria |

---

## Contribuciones y colaboracion

DeskDive se mantiene facil de leer porque cada cambio sigue dos reglas simples:

1. **Pruebas de caja negra sobre el binario real.** No ponemos tests unitarios dentro de `crates/`. Cada correccion incluye un test en `tests/blackbox/` que falla antes del cambio y pasa despues.
2. **Pull requests en dos vias (sin rebase innecesario).**
   - **Cambios pequenos (merge directo):** arreglos puntuales, ajustes por SO o protocolo, tests de caja negra, integraciones de host y docs (maximo 3 PR abiertos por persona).
   - **Cambios grandes (`queued-for-consolidation`):** funciones nuevas, dependencias, contratos del nucleo o workflows; abre primero un Issue y lo integramos por lotes con `Co-authored-by` y credito en Release Notes.

**Donde mas ayudan los reportes reales:** macOS 14.2+, Linux Wayland (Hyprland, KDE, GNOME, Sway), Windows multi-monitor DPI y UIA, y latencia real de servidores WebSocket o vision local. Consulta [CONTRIBUTING.md](../../CONTRIBUTING.md) y [GOVERNANCE.md](../../GOVERNANCE.md).

---

## FAQ

- **Necesito otra clave API?** No, si ya usas uno de los 7 agentes compatibles.
- **Necesito GPU?** No. `self-check`, `doctor` y los flujos en la nube funcionan en CPU.
- **Como detengo una accion?** Mueve el raton, pulsa una tecla o ejecuta `deskdive stop`.
- **Donde descargo copias oficiales?** Solo desde GitHub Releases y `deskdive.dev`, verificando `SHA256SUMS`.

---

- [docs/getting-started.md](../../docs/getting-started.md) · [docs/cli.md](../../docs/cli.md) · [docs/configuration.md](../../docs/configuration.md) · [docs/benchmarks.md](../../docs/benchmarks.md) · [SECURITY.md](../../SECURITY.md) · [CONTRIBUTING.md](../../CONTRIBUTING.md)
- Sitio oficial: [deskdive.dev](https://deskdive.dev/es/) · [github.com/lymvista/DeskDive](https://github.com/lymvista/DeskDive)
