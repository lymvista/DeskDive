# Configuration (`deskdive.toml`, `version = 3`)

DeskDive reads `<config_dir>/deskdive/deskdive.toml` by default (respecting `XDG_CONFIG_HOME` on Unix), or the file passed via `--config <PATH>`. Environment overrides use the `DESKDIVE_` prefix with `__` nesting (for example `DESKDIVE_CONTROL__TASK_KIND=plan`).

See [deskdive.example.toml](../deskdive.example.toml) for a ready-to-edit sample.

## Topologies (`[routing]`)

| Topology | Required role keys | Use case |
| --- | --- | --- |
| `full_duplex` | `duplex` | Native full-duplex WebSocket voice and vision session |
| `brain_only` | `brain` | Single turn-based HTTP vision/chat model |
| `split` | `brain`, `actor` | Separate HTTP planner and fast action model |
| `hybrid` | `duplex`, `brain` | Full-duplex session delegating heavier reasoning to an async HTTP brain |

Optional role keys: `decider` (HTTP turn-based helper), `speech` (allowed in `brain_only` and `split`).

## Provider wire kinds (`[providers.<name>]`)

- Full-duplex WebSocket: `minicpm-o-realtime` (alias `map-realtime`), `openai-realtime`, `gemini-live`, `qwen-omni-realtime` (alias `dashscope-realtime`), `local-duplex`.
- Turn-based HTTP: `openai-compat`, `anthropic`, `gemini`, `openai-responses`.

Per-provider fields: `kind`, `endpoint` (optional for default cloud endpoints), `model`, `api_key_env`, `extra_body`, `headers`, `query_params`, `subprotocol`, `tool_codec` (`json` or `xml`), `audio_in_hz`, `audio_out_hz`, `vision_cap` (`{ fps = N }` or `{ max_bytes = N }`).

## Explicit boundaries (`[boundaries]`)

```toml
[boundaries]
private_apps = ["1Password", "KeePassXC"]
blocked_apps = []
blocked_regions = []
```

## Control and HUD (`[control]`, `[ui]`)

```toml
[control]
task_kind = "run" # "run" | "plan" | "guide"
model_timeout_secs = 60

[ui]
hud_style = "pill"
hud_anchor = "top-right"
hud_scale = 1.0
```

## Migrating from `v0.5.x`

- Bump `version = 3`.
- Rename `[privacy]` to `[boundaries]`.
- Remove `protect_password_managers`, `[routing].verify`, and `[shells.*].route = "relay"`.
