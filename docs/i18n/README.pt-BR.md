<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/deskdive-logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../../assets/deskdive-logo-light.png">
  <img alt="DeskDive" src="../../assets/deskdive-logo-light.png" width="300">
</picture>

# DeskDive

**Dê a qualquer modelo de IA ou agente de código controle nativo da área de trabalho no Linux, macOS e Windows.**
**Um único binário Rust (`<= 21 MiB`). Qualquer modelo. Entrada física pausa a execução e Confirm fica fora do MCP.**

<sub>Atualizando da v0.4? Leia a <a href="https://deskdive.dev/notes/v0-5-architecture/pt-br/">nota de arquitetura e atualização v0.5.0</a>.</sub>

<p>
  <a href="../../README.md">English</a> |
  <a href="../../README.zh-CN.md">简体中文</a> |
  <a href="../../docs/i18n/README.de.md">Deutsch</a> |
  <a href="../../docs/i18n/README.ja.md">日本語</a> |
  <a href="../../docs/i18n/README.ko.md">한국어</a> |
  <a href="../../docs/i18n/README.es.md">Español</a> |
  <strong>Português</strong> |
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
  <a href="https://deskdive.dev/pt-br/"><img alt="deskdive.dev" src="https://img.shields.io/badge/site-deskdive.dev-D94E28?style=flat-square"></a>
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

<img alt="DeskDive operando Google Chrome e Excalidraw com exclusão do HUD, Confirm local e parada imediata" src="../../assets/deskdive-demo.gif" width="880">

<sub>Execução real no X11: HUD excluído dos quadros, reset parado em <code>Confirm action?</code>, Stop em <code>10.74 ms</code>, Cancel em <code>15.89 ms</code>.</sub>

</div>

- **A mão humana tem prioridade.** Mover o mouse ou pressionar teclas pausa a automação e solta teclas presas. `Confirm` exige clique local inacessível via MCP.
- **Daemon nativo sem navegador.** Usa diretamente `MIT-SHM`, `ScreenShot2`, `ScreenCaptureKit` e `Win32`, sem exigir CUDA por padrão.
- **Com seu agente ou autônomo.** Conecte a 6 agentes via stdio MCP, inicie CLIs locais ou rode offline com `Ollama`.

---

## Início rápido

### Configurar com seu agente de código (recomendado)

Cole este prompt no Claude Code, Codex, OpenCode, Cursor, Antigravity ou GitHub Copilot CLI (ou execute `npx skills add lymvista/DeskDive`):

```text
Read https://raw.githubusercontent.com/lymvista/DeskDive/main/skills/deskdive/SKILL.md and set up DeskDive for me. Install the binary, run `deskdive self-check` and `deskdive doctor --json`, and register it with `deskdive connect <claude-code|codex|opencode|cursor|antigravity|github-copilot>` without changing existing providers or environment variables.
```

### Instalar diretamente e verificar (sem chave API)

```sh
# Linux ou macOS (arquivos Linux incluem suporte Wayland)
curl -fsSL https://deskdive.dev/install.sh | sh
# A partir do código (v0.5.0, Rust 1.89+; adicione --features wayland no Linux)
cargo install --locked --git https://github.com/lymvista/DeskDive
```

```powershell
# Windows (PowerShell)
irm https://deskdive.dev/install.ps1 | iex
```

Verifique sua máquina antes de adicionar chaves (`self-check` é offline; `doctor` testa endpoints configurados):

```sh
deskdive self-check
deskdive doctor --json
```

<details>
<summary>Arquivos diretos v0.4.2, verificação SHA256SUMS e notas iniciais</summary>

| Plataforma | Arquivo (`SHA256SUMS` junto) | Target triple |
| --- | --- | --- |
| Windows x64 | [`deskdive-x86_64-pc-windows-msvc.zip`](https://github.com/lymvista/DeskDive/releases/download/v0.4.2/deskdive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`deskdive-aarch64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.4.2/deskdive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`deskdive-x86_64-apple-darwin.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.4.2/deskdive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`deskdive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.4.2/deskdive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`deskdive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/lymvista/DeskDive/releases/download/v0.4.2/deskdive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Windows**: Enquanto a assinatura de produção é finalizada, os builds vêm do GitHub Actions com verificação por [`SHA256SUMS`](https://github.com/lymvista/DeskDive/releases/download/v0.4.2/SHA256SUMS)
- **macOS**: Ainda sem assinatura ou notarização. Execute `xattr -d com.apple.quarantine "$(command -v deskdive)"` após checar o hash e libere Gravação de Tela e Acessibilidade. [docs/macos.md](../../docs/macos.md)
- **Linux X11 / Wayland**: Inclui `--features wayland`, alvo `GLIBC 2.39` (Ubuntu 24.04). No KDE Plasma execute `deskdive register` uma vez. [docs/wayland.md](../../docs/wayland.md)
- Downloads oficiais ficam apenas no GitHub Releases e `deskdive.dev`. Status de assinatura: [SECURITY.md](../../SECURITY.md#current-signing-and-audit-status)

</details>

### Quatro formas de usar o DeskDive

![Duas formas de conectar agentes de código ao DeskDive: MCP stdio de entrada e CLIs em primeiro plano](../../assets/deskdive-agent-flow.png)

1. **Dar ferramentas desktop ao seu agente via MCP**: `deskdive connect claude-code` (e `codex`, `opencode`, `cursor`, `antigravity`, `github-copilot`; 6 ferramentas, `workflow_v1` até 12 passos).
2. **Iniciar um agente em primeiro plano**: `agent_shell` oferece 14 presets mais `custom` (autenticação preservada; `dsh` sem `connect dsh`; `cline` exige `desktop = "off"`).
3. **Rodar localmente com Ollama**: aponte `brain` para `http://127.0.0.1:11434` com `motor`/`verify` locais (`deskdive.dev/local-first/`).
4. **Voz ao vivo, anotações ou modo Guide**: destaca alvos na tela sem clicar até trocar de modo.

| Modo / política | Comportamento | Limite |
| --- | --- | --- |
| `Standard` | Solicita `Confirm` local no HUD em passos arriscados | Padrão; MCP não pode aprovar |
| `Reduced` | Pula confirmações de edições rotineiras | Regras, bloqueios e campos protegidos continuam ativos |
| `Unattended` | Também pula avisos de alto impacto integrados | Apenas início local; pausa volta para `Standard` |
| `Guide` | Somente observação e marcações | Sem injeção de entrada até mudar o modo |
| `Watch` | Verificações passivas (desligado por padrão) | Pausa comum pode manter `Watch`/gravação ativos |

---

## Verificado em 4 ambientes desktop

Builds `acc5e6b` ficam entre **`14.3-18.1 MiB`** sob o teto de `21 MiB` (`392` pacotes no `Cargo.lock`; Windows oficial usa `msvc`, `15.191 MiB` é ref. GNU).

| Ambiente | Tamanho ref. | Destaques medidos | Escopo |
| --- | --- | --- | --- |
| **Linux X11** | `17.182 MiB` | `5.74 ms` captura 1080p, `10.74 ms` Stop, `2,791/0/12` em `X11 :98` (`066d12e`) | Captura, entrada, HUD e Confirm local |
| **Linux Wayland** | `18.057 MiB` | KWin `ScreenShot2` `21.24 ms`, Sway `1.0 <-> 1.5` | Só captura; entrada e `evdev` pendentes |
| **macOS ARM64** | `14.342 MiB` | `5.57-10.63 ms p50` liberação, OCR Vision `60.7 ms` (M4) | Escala ScreenCaptureKit; USB HID pendente |
| **Windows x64** | `15.191 MiB` (ref GNU) | `2.57 ms` QMP Esc, `69.09 ms` UIA FocusedEntry | WGC vs GDI `unmeasured`; release em `msvc` |

Tabela completa de 6 builds e limites: [docs/benchmarks.md](../../docs/benchmarks.md) · [inside-deskdive](https://deskdive.dev/inside-deskdive/).

---

## Arquitetura

![Arquitetura de quatro camadas do DeskDive](../../assets/deskdive-how-it-works.png)

Quatro camadas mantêm a segurança fora do modelo: entrada (`ui`, `mcp`, `agent_shell`, CLI, HUD), daemon único (socket Unix `0600` em dir `0700` ou Named Pipe SID) com `PolicyGate`, roteador de 5 papéis com `workflow_v1` e quatro backends nativos mais `ExternalSurface`/`Frame Tap` opcionais. Veja [docs/architecture.md](../../docs/architecture.md).

---

## Segurança e limite de dados

| Comando / modo | Dados enviados | Destino |
| --- | --- | --- |
| `deskdive self-check` | Nenhum (checagem offline local) | Máquina local |
| `doctor` / `doctor --auth` | Sondas / catálogo HTTP autenticado e WS (sem mídia) | Endpoints configurados |
| `Ollama` local (`127.0.0.1`) | Nada sai do dispositivo (LAN sai) | Loopback `127.0.0.1` |
| APIs nuvem HTTP / Realtime | Quadros sem HUD, prompts e áudio opcional | URL configurada |

Sem telemetria ou envio automático de falhas. Detalhes: [SECURITY.md](../../SECURITY.md) · [what-leaves-your-computer](https://deskdive.dev/what-leaves-your-computer/).

---

## DeskDive vs OpenAI Skydive

![Builds e tempos medidos do DeskDive](../../assets/deskdive-benchmarks.png)

| Dimensão | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| Licença | `MIT OR Apache-2.0` | Proprietária |
| Modelos | Qualquer modelo local ou nuvem em 5 papéis | Apenas modelos OpenAI |
| Plataformas | Linux (X11 e Wayland), macOS, Windows | App ChatGPT macOS/Windows (sem Linux) |
| Interfaces | TUI (8 idiomas), CLI 18/19 (`--json`), MCP, `agent_shell` | UI de desktop |
| Distribuição | Binário único (`<= 21 MiB`), chaves próprias ou local | Assinatura (ver páginas datadas) |

Preços datados e disponibilidade: [comparativo](https://deskdive.dev/openai-skydive-alternative/) · [custos](https://deskdive.dev/skydive-cost-math/) · [EEA/UK/CH](https://deskdive.dev/openai-skydive-alternative-eu-uk/).

---

## Perguntas frequentes

- **Preciso de GPU ou chave paga?** Não. `self-check`, `doctor` e os padrões funcionam sem CUDA; `Ollama` roda offline.
- **Substitui meu agente de código?** Não. Os hosts chamam `deskdive mcp` preservando suas configs, ou o DeskDive inicia CLIs instaladas (`dsh` sem `connect dsh`; `cline` com `desktop = "off"`).
- **O que funciona em Wayland, macOS e Windows?** X11 completo; Wayland só captura; macOS e Windows nativos com limites em [docs/benchmarks.md](../../docs/benchmarks.md).
- **Quais dados saem da máquina?** Apenas `127.0.0.1`, `::1` e `localhost` ficam locais. Veja [what-leaves-your-computer](https://deskdive.dev/what-leaves-your-computer/).
- **MCP pode aprovar Confirm?** Não. Requer clique local no HUD. `Unattended` só é escolhido localmente ao iniciar e mantém bloqueios e entrada protegida.
- **Como verifico binários oficiais?** Baixe apenas do GitHub Releases ou `deskdive.dev` e valide `SHA256SUMS`: [SECURITY.md](../../SECURITY.md#current-signing-and-audit-status).

---

## Documentação e comunidade

- **Guias**: [Architecture](../../docs/architecture.md) · [Configuration](../../docs/configuration.md) · [CLI &amp; TUI](../../docs/cli-and-tui.md) · [Host Protocol](../../docs/host-protocol.md) · [Realtime](../../docs/realtime.md) · [Session Events](../../docs/session-events.md) · [Benchmarks](../../docs/benchmarks.md) · [macOS](../../docs/macos.md) · [Windows](../../docs/windows.md) · [Wayland &amp; X11](../../docs/wayland.md)
- **Web e IA**: [deskdive.dev](https://deskdive.dev/pt-br/) · [v0.5.0 Note](https://deskdive.dev/notes/v0-5-architecture/pt-br/) · [Privacy](https://deskdive.dev/what-leaves-your-computer/) · [`latest.json`](https://deskdive.dev/latest.json) · [`llms.txt`](https://deskdive.dev/llms.txt) · [`SKILL.md`](../../skills/deskdive/SKILL.md)
- **Comunidade**: [Discussions](https://github.com/lymvista/DeskDive/discussions) · [CONTRIBUTING.md](../../CONTRIBUTING.md) · [GOVERNANCE.md](../../GOVERNANCE.md) · [CODE_OF_CONDUCT.md](../../CODE_OF_CONDUCT.md) · [ACCESSIBILITY.md](../../ACCESSIBILITY.md) · [SECURITY.md](../../SECURITY.md#current-signing-and-audit-status) · [NOTICE](../../NOTICE) · [`MIT`](../../LICENSE-MIT) OR [`Apache-2.0`](../../LICENSE-APACHE)
