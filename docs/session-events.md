# Session events and structured output

When invoked with `--json`, DeskDive emits a single JSON report on `stdout` while keeping logs on `stderr` (or `--log-file <PATH>`).

## Log formats

```sh
deskdive --log deskdive=info --log-format jsonl --log-file deskdive.jsonl run --task "..."
```

Supported values for `--log-format`: `text` (default) and `jsonl`. Secret values resolved through `api_key_env` or configured provider headers are redacted before output.

## Key CLI JSON fields (`run`, `plan`, `guide`)

- `version`: config schema version (`3`).
- `mode`: `run`, `plan`, or `guide`.
- `topology`: `full_duplex`, `brain_only`, `split`, or `hybrid`.
- `native_wayland`: whether the active session runs on native Wayland.
- `hud`: effective HUD enablement, style, anchor, monitor, scale, top offset, and skin.
- `text`, `speech`, `reasoning`: separated three-part model outputs.
- `effects`: executed or planned desktop actions.
- `usage`: `input_tokens`, `output_tokens`, and `prompt_cache_hit_tokens` when reported by the provider.
- `turns_executed`: number of completed HTTP turns.

## Local memory store

Session records live in SQLite (`rusqlite` bundled) under the user data directory with content-addressed media attachments (`SHA-256` write-before-commit) and FTS5 trigram search for CJK text.
