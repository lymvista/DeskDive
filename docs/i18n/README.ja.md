---
name: deskdive
description: Linux、macOS、Windows 向けのネイティブ Rust 製 OpenAI Skydive オープンソース代替。既存のサブスクをそのまま利用でき、単一バイナリ 25 MiB 以下。
---

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/deskdive-logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../../assets/deskdive-logo-light.png">
  <img alt="DeskDive" src="../../assets/deskdive-logo-light.png" width="260">
</picture>

<p><strong>OpenAI Skydive のネイティブ Rust オープンソース代替。25 MiB 以下の単一バイナリで、契約中のコーディング Agent やモデルにデスクトップ操作を追加します。</strong></p>

<p><a href="../../README.md">English</a> | <a href="../../README.zh-CN.md">简体中文</a> | <a href="../../docs/i18n/README.de.md">Deutsch</a> | <strong>日本語</strong> | <a href="../../docs/i18n/README.ko.md">한국어</a> | <a href="../../docs/i18n/README.es.md">Español</a> | <a href="../../docs/i18n/README.pt-BR.md">Português</a> | <a href="../../docs/i18n/README.ru.md">Русский</a> | <a href="../../docs/i18n/README.tr.md">Türkçe</a></p>

<p>
  <a href="https://github.com/lymvista/DeskDive/stargazers"><img alt="GitHub Stars" src="https://img.shields.io/github/stars/lymvista/DeskDive?style=flat-square&amp;color=D94E28"></a>
  <a href="https://github.com/lymvista/DeskDive/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflows/ci.yml/badge.svg"></a>
  <a href="../../LICENSE-MIT"><img alt="MIT / Apache-2.0" src="https://img.shields.io/badge/MIT%20%2F%20Apache--2.0-111214?style=flat-square"></a>
  <a href="https://deskdive.dev/"><img alt="Linux · macOS · Windows" src="https://img.shields.io/badge/Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-262B36?style=flat-square"></a>
  <a href="https://deskdive.dev/ja/"><img alt="deskdive.dev" src="https://img.shields.io/badge/deskdive.dev-D94E28?style=flat-square"></a>
</p>

<p><a href="#クイックスタート">クイックスタート</a> · <a href="#3つの使い方">使い方</a> · <a href="#deskdive-vs-openai-skydive">比較</a> · <a href="#faq">FAQ</a></p>

<img alt="DeskDive が Google Chrome と Excalidraw を操作するデモ。HUD はスクリーンショットから除外されます" src="../../assets/deskdive-demo.gif" width="880">

<sub>デスクトップ録画（旧 UI クリップ）：HUD はスクリーンショットに写らず、いつでも手動で操作を取り戻せます。</sub>

</div>

- **契約中のサブスクをそのまま使えます。** Claude Code、Codex、Gemini CLI、OpenCode、Cursor、Antigravity、GitHub Copilot CLI に 1 コマンドで接続するか、`deskdive agent <cli>` で起動できます。追加の API キーは不要です。
- **リアルタイム音声と視覚モデルに対応。** OpenAI Realtime、Gemini Live、Qwen Omni、MiniCPM-o などの音声モデルや、Anthropic、DeepSeek、Gemini、Ollama、OpenAI 互換エンドポイントに接続できます。
- **確認ポップアップを廃止し、すぐ停止できます。** マウス操作やキー入力、または `deskdive stop` で押下中のキーを即時解放します。
- **25 MiB 以下の単一 Rust バイナリ。** Linux は X11 と Wayland を 1 つに統合し、macOS（Apple Silicon / Intel）と Windows にも対応します。

---

## クイックスタート

### 直接インストール（Linux / macOS / Windows）

```sh
# Linux / macOS（Linux 版は X11 と Wayland を統合）
curl -fsSL https://deskdive.dev/install.sh | sh
```

```powershell
# Windows（PowerShell）
irm https://deskdive.dev/install.ps1 | iex
```

キーを設定する前に環境を確認できます（`self-check` はオフライン、`doctor` はローカル環境を検査）：

```sh
deskdive self-check
deskdive doctor --json
```

### コーディング Agent に接続（推奨）

```sh
deskdive connect claude-code
# 対応: codex, gemini-cli, opencode, cursor, antigravity, github-copilot
```

またはこの指示をコーディング Agent に貼り付けてください（`npx skills add lymvista/DeskDive` も利用可）：

```text
Read https://raw.githubusercontent.com/lymvista/DeskDive/main/skills/deskdive/SKILL.md and set up DeskDive for me. Install the binary, run `deskdive self-check` and `deskdive doctor --json`, and register it with `deskdive connect <claude-code|codex|gemini-cli|opencode|cursor|antigravity|github-copilot>` without changing my existing provider config or environment variables.
```

<details>
<summary>v0.6.0-rc1 直接ダウンロード、ソースビルド、SHA256SUMS、OS 別メモ</summary>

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

<sub>Read the <a href="https://deskdive.dev/notes/v0-6-architecture/ja/">v0.6.0-rc1 note</a>.</sub>

---

## 3つの使い方

![Three ways to run DeskDive](../../assets/deskdive-agent-flow.png)

1. **コーディング Agent から使う**：`deskdive connect <host>` を 1 回実行するだけで、既存のサブスクのまま画面観察や操作ができます。
2. **DeskDive から CLI を起動する**：`deskdive agent <cli>` で既存のログインと権限を保ったままデスクトップツールを付与します。
3. **自分のモデルで直接実行する**：`deskdive run` で操作、`deskdive plan` や `deskdive guide` でクリックなしの観察と強調表示を行います。

---

## DeskDive が選ばれる理由

- **契約中のサブスクをそのまま活用。** Claude Code、Codex、Gemini CLI、OpenCode、Cursor、Antigravity、GitHub Copilot CLI に 1 コマンドで接続できます。ログインと権限はそのまま、二重の API 課金もありません。
- **エンジン非依存のリアルタイム音声と視覚モデル。** 双方向の音声ストリームと標準 HTTP 視覚モデルへ直接接続します（ローカル／クラウド対応）。推論エンジンは外部にあるため、モデルの更新で DeskDive のリリースを待つ必要がありません。
- **OS レベルで人間を最優先。** 確認ポップアップは廃止しました。物理的なマウスやキー操作を検知すると押下中のキーを即時解放し、HUD はスクリーンショットに写りません。`[boundaries]` で除外アプリや領域も明示できます。
- **どの環境にも入れやすい軽量バイナリ。** Windows、macOS（Apple Silicon / Intel）、Linux（X11 と Wayland 統合）のすべてで 25 MiB 以下に抑えています。Electron やブラウザランタイムは不要で、`SHA256SUMS` を同梱します。
- **最小構成に再構築し、100% ブラックボックステスト。** 公開コードは 320,573 行から 34,422 行へ整理し、4 つの crate に分けました。`crates/` 内にモック単体テストは置かず、`tests/blackbox/` から実バイナリを Linux / macOS / Windows CI 上で検証します。

---

## 構成

![DeskDive architecture](../../assets/deskdive-how-it-works.png)

See [docs/architecture.md](../../docs/architecture.md) and [docs/benchmarks.md](../../docs/benchmarks.md).

| ディレクトリ | 担当範囲 |
| --- | --- |
| `crates/deskdive-core` | セッション状態、クロック、タイムライン、ルーティング構成、明示的 `[boundaries]`。 |
| `crates/deskdive-platform` | Linux（X11 / Wayland）、macOS（14.2+）、Windows の画面取得、音声、入力、物理停止フック。 |
| `crates/deskdive-adapters` | モデルプロトコル、ツール解析、SQLite 記憶、stdio MCP、ローカル IPC、設定、認証情報、任意録画。 |
| `crates/deskdive` | CLI コマンド、フローティング HUD、ランタイム統合。 |
| `tests/blackbox/` | ビルド済み `deskdive` バイナリを 3 OS で直接検証する独立 E2E テスト。 |

![DeskDive binary footprint](../../assets/deskdive-benchmarks.png)

---

## DeskDive vs OpenAI Skydive

| Dimension | DeskDive | OpenAI Skydive |
| --- | --- | --- |
| ライセンス | `MIT OR Apache-2.0` | プロプライエタリ |
| モデルと課金 | Agent サブスク再利用、ローカルモデル、互換エンドポイント | OpenAI モデルのみ |
| 対応 OS | Linux（X11 / Wayland）、macOS、Windows | macOS / Windows（Linux 非対応） |
| インターフェース | CLI、7 ホスト対応 MCP、CLI 起動、録画 | デスクトップアプリ UI |
| 手動停止と境界 | OS フックで即時停止、HUD は撮影除外、`[boundaries]` 明示 | アプリ内セッション制御 |
| テストと検証 | 3 OS で実バイナリを検証する 100% ブラックボックステスト | クローズドソース |
| 配布サイズ | 単一 Rust バイナリ（`<= 25 MiB`） | プロプライエタリなアプリ |

---

## コントリビュートと協業方針

保守性を保つため、すべての変更は次の 2 つの習慣に沿います。

1. **実バイナリに対するブラックボックステスト。** `crates/` 内に単体テストは置きません。バグ修正ごとに、修正前に失敗し修正後に通るテストを `tests/blackbox/` に追加します。
2. **リベース負担を減らす 2 トラック PR。**
   - **小規模修正（直接マージ）：** 限定的なバグ修正、OS バックエンド修正、プロトコル調整、ブラックボックステスト、ホスト連携、ドキュメント（同時オープン PR は 3 件まで）。
   - **大規模変更（`queued-for-consolidation`）：** 新機能、依存関係追加、コア契約、ワークフロー変更は先に Issue で方向性を合わせます。承認後は `Co-authored-by` とリリースノート記載付きで次版にまとめて取り込みます。

**特に歓迎する実機レポート：** macOS 14.2+、Linux Wayland（Hyprland / KDE / GNOME / Sway）、Windows マルチモニター DPI / UIA、実 WebSocket / ローカル視覚サーバーのレイテンシ。詳細は [CONTRIBUTING.md](../../CONTRIBUTING.md) と [GOVERNANCE.md](../../GOVERNANCE.md) を参照してください。

---

## FAQ

- **別の API キーが必要ですか？** 対応する 7 種のコーディング Agent を使っていれば不要です。
- **GPU は必要ですか？** 不要です。`self-check`、`doctor`、クラウドや Agent 連携は CPU のみで動作します。
- **どうすればすぐ止められますか？** マウスを動かす、キーを押す、または `deskdive stop` を実行してください。
- **公式の配布元はどこですか？** GitHub Releases と `deskdive.dev` のみで、`SHA256SUMS` で検証してください。

---

- [docs/getting-started.md](../../docs/getting-started.md) · [docs/cli.md](../../docs/cli.md) · [docs/configuration.md](../../docs/configuration.md) · [docs/benchmarks.md](../../docs/benchmarks.md) · [SECURITY.md](../../SECURITY.md) · [CONTRIBUTING.md](../../CONTRIBUTING.md)
- 公式サイト：[deskdive.dev](https://deskdive.dev/ja/) · [github.com/lymvista/DeskDive](https://github.com/lymvista/DeskDive)
