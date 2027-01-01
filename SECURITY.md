# Security and Privacy Policy

DeskDive observes desktop screens, optionally listens to microphone input, and dispatches mouse and keyboard actions on your computer under user supervision. Because desktop control carries real local consequences, a bug that lets DeskDive act outside explicit user boundaries or disclose private content is a security issue even when no attacker is involved.

## Official website and downloads

Official website and downloads are published ONLY at `https://deskdive.dev/` and `https://github.com/lymvista/DeskDive/releases`. `deskdive.org` is an unofficial, unaffiliated third-party website and is not affiliated with DeskDive. Verify release archives against the published `SHA256SUMS` file before running them.

## Reporting a vulnerability

Report suspected vulnerabilities privately through GitHub Security Advisories:

https://github.com/lymvista/DeskDive/security/advisories/new

Please do not open public issues, pull requests, or discussions for undisclosed security bugs. Include:

- the DeskDive version or commit SHA and your operating system, display server, and architecture,
- what you configured and ran, what DeskDive did, and what it should have done,
- the smallest reproducible setup using synthetic data rather than personal keys, screenshots, or recordings.

What counts as a security report:

- an action executes when it should be blocked by explicit `[boundaries]` (`private_apps`, `blocked_apps`, `blocked_regions`), or continues after physical takeover, HUD `Stop`, or `deskdive stop`,
- an API key, auth header, or redacted secret enters operational logs, error strings, or unintended outbound endpoints,
- `deskdive connect` follows a symlink or overwrites an unexpected host configuration file outside the target host path,
- another process displaces an active local IPC listener or sends unauthorized commands outside the user scope,
- an installer or checksum verification runs an unverified executable.

If a model simply chooses a poor step inside allowed boundaries, file a normal bug report instead. If you believe an API key was exposed, revoke it directly at your model provider and never paste live keys into an issue or advisory.

## Stopping immediately

- **Physical takeover**: Move the physical mouse or press a physical key where native input monitoring is active (`xinput` on X11, `evdev` on Wayland, `CGEventTap` on macOS, or raw input monitoring on Windows). Takeover notifies the owner lock-independently, cancels pending work, and releases held inputs.
- **HUD `Stop`**: Click `Stop` on the floating HUD when running with `--hud`.
- **CLI / IPC**: Run `deskdive stop` from the same user environment.
- **MCP**: Call `session_stop` over stdio MCP.

Stopping cancels pending actions and releases held input. It cannot undo an earlier click, recall data already sent to a remote model, or cancel a command already running inside another app.

## Architecture and boundaries (`version = 3`)

DeskDive is split into four crates:

- `crates/deskdive-core`: pure domain logic (`Owner`, `SessionClock`, `OmniTimeline`, `Topology`, `UserBoundaries`, and port traits). Zero OS windowing, HTTP, WebSocket, or subprocess dependencies.
- `crates/deskdive-platform`: native OS audio (`cpal`, `wasapi`, `pipewire-sys`/`libspa-sys`), capture and input (`x11rb`, `ashpd`, `evdev`, `atspi`, `cidre`, `windows-capture`, `uiautomation`, Win32 `SendInput`), DSP (`aec3`, `ringbuf`, `rubato`, `earshot`), and HUD rasterization (`tiny-skia`, `fast_image_resize`, `jpeg-encoder`).
- `crates/deskdive-adapters`: model wire adapters (`tokio-tungstenite`, `reqwest`, `eventsource-stream`, `genai`), `ToolCodec`, SQLite cold-tier memory (`rusqlite`), stdio MCP (`rmcp`), local IPC (`interprocess`), config (`figment`, `directories`), credentials (`keyring`), logging (`tracing-appender`), and opt-in MP4 recording (`ffmpeg-sidecar`).
- `crates/deskdive`: CLI (`clap`), HUD (`winit`, `tray-icon`, `cosmic-text`), and runtime orchestration.

### Explicit `[boundaries]`

In `version = 3`, DeskDive replaced implicit legacy heuristics and built-in confirmation popups with explicit user configuration in `deskdive.toml`:

| Field | Behavior | Limit to keep in mind |
| --- | --- | --- |
| `private_apps` | Lists exact app identifiers treated as private by the user. | Only apps you list are covered; automatic password-manager lockouts were retired in `version = 3`. |
| `blocked_apps` | Lists exact app identifiers refused for actions. | Unlisted apps or embedded terminals remain reachable. |
| `blocked_regions` | Normalized screen rectangles blocked from pointer actions. | Display topology changes or unlocated background apps should be checked with `deskdive doctor --json`. |

`task_kind` (`run`, `plan`, or `guide`) further scopes execution: `plan` returns a plan without injecting input, and `guide` draws guidance overlays without injecting input.

## What leaves your computer

1. **No built-in background analytics.** DeskDive has no built-in analytics or crash-report uploader.
2. **Connected coding agents (`deskdive connect` / `deskdive agent`).** When you connect Claude Code, Codex, Gemini CLI, OpenCode, Cursor, Antigravity, or GitHub Copilot CLI via stdio MCP (`deskdive mcp`), screenshots and desktop metadata returned by `desktop_observe` are sent to that coding agent using your existing subscription. `deskdive connect` writes only the MCP server entry for the chosen host and refuses symlinks (`crates/deskdive-adapters/src/connect.rs`).
3. **Model routes (`[routing]` and `[providers.<name>]`).** Four topologies are supported (`full_duplex`, `brain_only`, `split`, `hybrid`) across nine provider kinds (`minicpm-o-realtime`, `openai-realtime`, `gemini-live`, `qwen-omni-realtime`, `local-duplex`, `openai-compat`, `anthropic`, `gemini`, `openai-responses`). Each role sends prompts, tool schemas/results, eligible screen frames, and (when voice is active) microphone audio strictly to the endpoint you configure. Loopback endpoints (`127.0.0.1`, `::1`, `localhost`) stay on device; private LAN and cloud endpoints receive data outside this computer.
4. **Operational logs and stderr.** Structured logs (`crates/deskdive-adapters/src/telemetry.rs`) are opt-in to rolling files via `--log-file` or stderr via `--log` / `--log-format`, never stdout (so stdio MCP JSON-RPC stays clean). `ResolvedSecret` redacts values in `Debug`/`Display` and redacts credential and custom header values from transport error messages (`crates/deskdive-adapters/src/secrets.rs`, `turn_client.rs`, `duplex_session.rs`).
5. **Local disk storage.**
   - Config: `deskdive.toml` (via `--config` or standard XDG / platform config directories from `directories`).
   - Credentials: resolved in order from process environment variables, env file (`$DESKDIVE_ENV_FILE` or `~/.config/deskdive/env`), and optional OS keyring (`keyring`).
   - Memory: durable SQLite cold-tier database (`memory.db`) plus local `media/` attachments under your DeskDive data directory (`crates/deskdive-adapters/src/memory.rs`).
   - IPC: local Unix socket (`$XDG_RUNTIME_DIR/deskdive/control.sock` or `$DESKDIVE_IPC_SOCKET`) or Windows named pipe (`deskdive-control-<USERNAME>`), created via `interprocess` with `try_overwrite` disabled so live listeners are never displaced (`crates/deskdive-adapters/src/ipc.rs`).
   - Recordings: opt-in only via `deskdive record`, invoking system `ffmpeg` via `ffmpeg-sidecar` (never bundled).

## Threat model and OWASP Agentic (`ASI01-ASI10`) safeguards

No LLM-based desktop agent can guarantee immunity to indirect prompt steering from web pages, documents, or app UI text. DeskDive limits blast radius in OS and execution-layer code.

| OWASP Agentic Category | Implemented controls and honest limits | Primary anchors and tests |
| --- | --- | --- |
| **ASI01 Agent Goal Hijack** | Screen text is treated as untrusted data; `Owner` checks task mode and `[boundaries]` before dispatching actions. Indirect steering remains possible. | `crates/deskdive-core/src/owner.rs`, `boundaries.rs` |
| **ASI02 Tool Misuse & Exploitation** | Typed `ToolCodec` (`json`/`xml`) and six-tool stdio MCP server (`desktop_observe`, `desktop_act`, `overlay_annotate`, `session_status`, `session_resume`, `session_stop`). | `crates/deskdive-adapters/src/tool_codec.rs`, `mcp.rs` · `tests/blackbox/tests/mcp_and_hosts.rs` |
| **ASI03 Identity & Privilege Abuse** | Same-user local IPC with `try_overwrite` disabled; symlink rejection and `0600` file creation in `connect`. | `crates/deskdive-adapters/src/ipc.rs`, `connect.rs` · `tests/blackbox/tests/mcp_and_hosts.rs` |
| **ASI04 Agentic Supply Chain** | Installer verifies `SHA256SUMS`, release workflow checks `<= 25 MiB` ceiling and Windows PE metadata, and GitHub Actions pins dependencies to commit SHAs. | `scripts/install.sh`, `.github/workflows/release.yml` · `tests/blackbox/tests/repo_hygiene.rs` |
| **ASI05 Unexpected Code Execution** | Typed desktop actions and explicit argv arrays for `deskdive agent` and `ffmpeg-sidecar`; no shell string interpolation. | `crates/deskdive/src/runtime.rs`, `crates/deskdive-adapters/src/recorder.rs` |
| **ASI06 Memory & Context Poisoning** | Structured SQLite cold tier (`memory.db`) separated from `Owner` authority state; memory never grants permission to bypass `[boundaries]`. | `crates/deskdive-adapters/src/memory.rs`, `crates/deskdive-core/src/memory_types.rs` |
| **ASI07 Insecure Inter-Agent Comm** | Closed IPC command enum (`Stop`, `Ping`) and strict stdio MCP framing (`rmcp`, diagnostics never written to stdout). | `crates/deskdive-adapters/src/ipc.rs`, `mcp.rs` · `tests/blackbox/tests/mcp_and_hosts.rs` |
| **ASI08 Cascading Failures** | Request timeouts (`model_timeout_secs`), typed adapter errors, and explicit session stop without silent provider fallback. | `crates/deskdive-adapters/src/turn_client.rs`, `duplex_session.rs` · `tests/blackbox/tests/duplex_protocols.rs` |
| **ASI09 Human-Agent Trust Exploitation** | Explicit `task_kind` (`run`/`plan`/`guide`) and `[boundaries]`, plus instant local stop via takeover, HUD `Stop`, or `deskdive stop`. | `crates/deskdive-core/src/owner.rs`, `crates/deskdive/src/hud.rs` |
| **ASI10 Rogue Agents** | Lock-independent physical takeover monitors on Linux (X11/Wayland), macOS, and Windows release held inputs and cancel queued work. | `crates/deskdive-platform/src/{linux,macos,windows}/` · `tests/blackbox/tests/platform_backends.rs` |

## Verify it yourself

Reproduce the build and public black-box verification suite from source:

```bash
cargo fmt --all --check
cargo fmt --manifest-path tests/blackbox/Cargo.toml --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked --manifest-path tests/blackbox/Cargo.toml --all-targets -- -D warnings
cargo build --locked --bin deskdive
# On Linux headless CI/shells, prefix with xvfb-run -a
xvfb-run -a cargo test --manifest-path tests/blackbox/Cargo.toml
```

Key black-box suites under `tests/blackbox/tests/`:
- `smoke.rs`: CLI surface, help, version, and config checks
- `cli_secrets_codec.rs`: credential resolution, redaction, and `ToolCodec` parsing
- `platform_backends.rs`: display, capture, overlay, and takeover backend checks
- `duplex_protocols.rs`: WebSocket duplex and HTTP turn wire adapters
- `mcp_and_hosts.rs`: six-tool stdio MCP server and 7-host `connect`/`disconnect` behavior
- `repo_hygiene.rs`: workspace and public tree hygiene checks

## Reviewing contributions and CI posture

Every pull request diff (including tests, build scripts, workflows, and agent instructions) is reviewed before merge:

- Fork PR CI runs in `.github/workflows/ci.yml` with `contents: read` and `persist-credentials: false`, with zero signing or release credentials.
- No `pull_request_target` workflow exists. Scheduled triage (`pr-gate.yml`, `stale.yml`) performs API-only operations without checking out PR code.
- Windows release signing runs in the dedicated `build-windows` job inside `.github/workflows/release.yml` (gated by `vars.SIGNPATH_RELEASE_ENABLED == 'true'` or manual `workflow_dispatch`), separate from Linux/macOS builds and the `publish` job.
- Workflow supply-chain hardening: 27 of 29 GitHub Action references across the five workflow files are pinned to immutable 40-character commit SHAs (the two `dtolnay/rust-toolchain@stable` references in `release.yml` track upstream Rust stable patches), and `pages.yml` scopes `pages: write` and `id-token: write` strictly to its `deploy` job.

## Official distribution channels, code signing, and audit status

Official DeskDive binaries, install scripts, and `SHA256SUMS` are published only from `https://github.com/lymvista/DeskDive` and indexed at `https://deskdive.dev/`. Always verify downloaded archives against the GitHub Release `SHA256SUMS`.

### Current signing and audit status

- **Windows code signing**: Free code signing infrastructure is integrated via [SignPath.io](https://signpath.io/) with certificate issuance by [SignPath Foundation](https://signpath.org/) for Windows release artifacts built from public source via GitHub Actions (`.github/workflows/release.yml`). **While the production certificate completes issuance, Windows release archives ship unsigned and are verified via `SHA256SUMS` (signing steps remain intact behind `vars.SIGNPATH_RELEASE_ENABLED`); signed Windows releases resume once `release-signing` is active.**
- **macOS code signing**: macOS binaries are currently unsigned and not notarized. Clear quarantine with `xattr -d com.apple.quarantine` after verifying `SHA256SUMS`, or build from source.
- **Third-party security audit**: DeskDive has not yet completed a paid independent third-party penetration test. All source code, dependency lockfiles, threat-model documentation, and black-box suites are open for public audit.

### SignPath roles and privacy statement

- **Committers and Reviewers**: `@lymvista` (all external pull requests are reviewed before merge).
- **Approvers**: `@lymvista` (every release signing request requires manual approval).
- All signing and source repository accounts require multi-factor authentication (MFA). Only release artifacts built directly from public source in this repository via `.github/workflows/release.yml` are submitted for signing.
- This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it.
