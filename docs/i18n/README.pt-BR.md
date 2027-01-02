---
name: deskdive
description: Alternativa open source em Rust nativo ao OpenAI Skydive para Linux, macOS e Windows. Reaproveite sua assinatura atual em um binario abaixo de 25 MiB.
---

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/deskdive-logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../../assets/deskdive-logo-light.png">
  <img alt="DeskDive" src="../../assets/deskdive-logo-light.png" width="260">
</picture>

<p><strong>Alternativa open source em Rust nativo ao OpenAI Skydive. Controle o desktop com o agente ou modelo que voce ja paga em um binario menor que 25 MiB.</strong></p>

<p><a href="../../README.md">English</a> | <a href="../../README.zh-CN.md">简体中文</a> | <a href="../../docs/i18n/README.de.md">Deutsch</a> | <a href="../../docs/i18n/README.ja.md">日本語</a> | <a href="../../docs/i18n/README.ko.md">한국어</a> | <a href="../../docs/i18n/README.es.md">Español</a> | <strong>Português</strong> | <a href="../../docs/i18n/README.ru.md">Русский</a> | <a href="../../docs/i18n/README.tr.md">Türkçe</a></p>

<p>
  <a href="https://github.com/lymvista/DeskDive/stargazers"><img alt="GitHub Stars" src="https://img.shields.io/github/stars/lymvista/DeskDive?style=flat-square&amp;color=D94E28"></a>
  <a href="https://github.com/lymvista/DeskDive/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflows/ci.yml/badge.svg"></a>
  <a href="../../LICENSE-MIT"><img alt="MIT / Apache-2.0" src="https://img.shields.io/badge/MIT%20%2F%20Apache--2.0-111214?style=flat-square"></a>
  <a href="https://deskdive.dev/"><img alt="Linux · macOS · Windows" src="https://img.shields.io/badge/Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-262B36?style=flat-square"></a>
  <a href="https://deskdive.dev/pt-br/"><img alt="deskdive.dev" src="https://img.shields.io/badge/deskdive.dev-D94E28?style=flat-square"></a>
</p>

<p><a href="#inicio-rapido">Inicio rapido</a> · <a href="#tres-formas-de-usar-o-deskdive">Como usar</a> · <a href="#deskdive-vs-openai-skydive">Comparacao</a> · <a href="#faq">FAQ</a></p>

<img alt="DeskDive operando Google Chrome e Excalidraw com HUD oculto nas capturas e pausa fisica imediata" src="../../assets/deskdive-demo.gif" width="880">

<sub>Gravacao de desktop (clipe de UI anterior): o HUD nao aparece nas capturas e voce pode assumir o controle a qualquer momento.</sub>

</div>

- **Use a assinatura que voce ja paga.** Conecte Claude Code, Codex, Gemini CLI, OpenCode, Cursor, Antigravity ou GitHub Copilot CLI em um comando, ou inicie sua CLI com `deskdive agent <cli>`. Sem chave API extra.
- **Modelos de voz e visao, locais ou na nuvem.** Conecte OpenAI Realtime, Gemini Live, Qwen Omni, MiniCPM-o ou Anthropic, DeepSeek, Gemini, Ollama e endpoints compativeis com OpenAI.
- **Sem popups repetitivos, parada imediata.** Mover o mouse, pressionar uma tecla ou rodar `deskdive stop` solta as teclas e encerra a automacao na hora.
- **Um binario Rust nativo abaixo de 25 MiB.** Linux reune X11 e Wayland em um unico binario, junto com macOS e Windows sem navegador embutido.

---

## Inicio rapido

### Instalacao direta (Linux, macOS, Windows)

```sh
# Linux ou macOS (o binario Linux cobre X11 e Wayland)
curl -fsSL https://deskdive.dev/install.sh | sh
```

```powershell
# Windows (PowerShell)
irm https://deskdive.dev/install.ps1 | iex
```

Verifique sua maquina antes de adicionar chaves (`self-check` roda offline; `doctor` checa o ambiente local):

```sh
deskdive self-check
deskdive doctor --json
```

### Conectar seu agente de codigo (recomendado)

```sh
deskdive connect claude-code
# Tambem suporta: codex, gemini-cli, opencode, cursor, antigravity, github-copilot
```

Ou cole isto no seu agente (`npx skills add lymvista/DeskDive` disponivel):

```text
Read https://raw.githubusercontent.com/lymvista/DeskDive/main/skills/deskdive/SKILL.md and set up DeskDive for me. Install the binary, run `deskdive self-check` and `deskdive doctor --json`, and register it with `deskdive connect <claude-code|codex|gemini-cli|opencode|cursor|antigravity|github-copilot>` without changing my existing provider config or environment variables.
```

<details>
<summary>Arquivos diretos v0.6.0-rc4, build pelo codigo-fonte, SHA256SUMS e notas por SO</summary>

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

<sub>Read the <a href="https://deskdive.dev/notes/v0-6-architecture/pt-br/">v0.6.0-rc1 note</a>.</sub>

---

## Tres formas de usar o DeskDive

![Three ways to run DeskDive](../../assets/deskdive-agent-flow.png)

1. **Dentro do seu agente**: rode `deskdive connect <host>` uma vez para manter sua assinatura e ganhar visao de tela, clique, digitacao e destaques.
2. **Abrir sua CLI pelo DeskDive**: rode `deskdive agent <cli>` preservando login e permissoes.
3. **Direto com seu modelo**: use `deskdive run`, ou `deskdive plan` e `deskdive guide` para observar e destacar sem clicar.

---

## Por que engenheiros migram para o DeskDive

- **Mantenha a assinatura que voce ja paga.** Conecte Claude Code, Codex, Gemini CLI, OpenCode, Cursor, Antigravity ou GitHub Copilot CLI com um comando. Login, permissoes e plano ficam intactos, sem segunda conta de API.
- **Voz em tempo real e visao sem ficar preso a um motor.** Conversa direto com modelos de voz bidirecionais e modelos HTTP de visao, locais ou na nuvem. Motores de inferencia ficam fora do binario, entao atualizar modelo nao espera release do DeskDive.
- **Prioridade humana no nivel do sistema.** Sem popups antigos de confirmacao. Hooks nativos detectam mouse ou teclado fisico e soltam todas as teclas na hora, o HUD nao aparece em capturas e `[boundaries]` isola apps e regioes privadas.
- **Pequeno o bastante para qualquer maquina.** Todo binario final fica abaixo de 25 MiB em Windows, macOS (Apple Silicon e Intel) e Linux (X11 e Wayland juntos). Sem Electron nem navegador embutido, com `SHA256SUMS`.
- **Reescrito pequeno e 100% testado em caixa-preta.** O codigo caiu de 320.573 para 34.422 linhas publicas em quatro crates. Nao ha testes unitarios frageis dentro de `crates/`: `tests/blackbox/` dirige o binario real de ponta a ponta no CI de Linux, macOS e Windows.

---

## Arquitetura

![DeskDive architecture](../../assets/deskdive-how-it-works.png)

See [docs/architecture.md](../../docs/architecture.md) and [docs/benchmarks.md](../../docs/benchmarks.md).

| Diretorio | Responsabilidade |
| --- | --- |
| `crates/deskdive-core` | Estado de sessao, relogio, linha do tempo, topologia de rotas e `[boundaries]` explicitos. |
| `crates/deskdive-platform` | Captura, audio, entrada e hooks nativos de parada fisica em Linux (X11/Wayland), macOS (14.2+) e Windows. |
| `crates/deskdive-adapters` | Protocolos de modelos, parsing de ferramentas, memoria SQLite, stdio MCP, IPC local, config, credenciais e gravacao opcional. |
| `crates/deskdive` | Comandos CLI, HUD flutuante e montagem do runtime. |
| `tests/blackbox/` | Testes independentes ponta a ponta contra o binario `deskdive` compilado nos 3 sistemas. |

![DeskDive binary footprint](../../assets/deskdive-benchmarks.png)

---

## DeskDive vs OpenAI Skydive

| Dimension | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| Licenca | `MIT OR Apache-2.0` | Proprietaria |
| Modelos e cobranca | Assinaturas de agentes, modelos locais ou endpoints compativeis | Apenas modelos OpenAI |
| Plataformas | Linux (X11 e Wayland), macOS, Windows | macOS e Windows (sem Linux) |
| Interfaces | CLI, MCP para 7 hosts, lancador CLI, gravacao | App desktop |
| Retomada e limites | Hooks nativos param na hora, HUD oculto nas capturas, `[boundaries]` explicitos | Controles geridos pelo app |
| Verificacao e testes | 100% testes de caixa-preta contra o binario real em 3 SO | Codigo fechado |
| Distribuicao | Unico binario Rust (`<= 25 MiB`) | App proprietario |

---

## Contribuicao e colaboracao

O DeskDive continua facil de manter porque toda mudanca segue dois habitos claros:

1. **Testes de caixa-preta no binario real.** Nao colocamos testes unitarios em `crates/`. Cada correcao traz um teste em `tests/blackbox/` que falha antes da mudanca e passa depois.
2. **PRs em duas vias (sem rebase repetitivo).**
   - **Mudancas pequenas (merge direto):** correcoes pontuais, ajustes de SO ou protocolo, testes caixa-preta, integracoes de host e docs (ate 3 PRs abertos por pessoa).
   - **Mudancas grandes (`queued-for-consolidation`):** recursos novos, dependencias, contratos do core ou workflows; abra uma Issue antes e integramos em lote com `Co-authored-by` e credito nas Release Notes.

**Onde relatos reais mais ajudam:** macOS 14.2+, Linux Wayland (Hyprland, KDE, GNOME, Sway), Windows multi-monitor DPI e UIA, e latencia de servidores WebSocket ou visao local. Veja [CONTRIBUTING.md](../../CONTRIBUTING.md) e [GOVERNANCE.md](../../GOVERNANCE.md).

---

## FAQ

- **Preciso de outra chave API?** Nao, se voce ja usa um dos 7 agentes suportados.
- **Preciso de GPU?** Nao. `self-check`, `doctor` e fluxos em nuvem rodam em CPU.
- **Como paro imediatamente?** Mova o mouse, aperte uma tecla ou rode `deskdive stop`.
- **Onde baixar oficialmente?** Somente em GitHub Releases e `deskdive.dev`, conferindo `SHA256SUMS`.

---

- [docs/getting-started.md](../../docs/getting-started.md) · [docs/cli.md](../../docs/cli.md) · [docs/configuration.md](../../docs/configuration.md) · [docs/benchmarks.md](../../docs/benchmarks.md) · [SECURITY.md](../../SECURITY.md) · [CONTRIBUTING.md](../../CONTRIBUTING.md)
- Site oficial: [deskdive.dev](https://deskdive.dev/pt-br/) · [github.com/lymvista/DeskDive](https://github.com/lymvista/DeskDive)
