# Realtime full-duplex voice and vision

DeskDive connects directly over persistent bidirectional WebSocket protocols (`tokio-tungstenite` + `rustls`), keeping echo cancellation (`aec3`), resampling (`rubato`), ring buffers (`ringbuf`), and VAD (`earshot`) in native Rust.

## Supported wire protocols

| `kind` | Alias | Notes |
| --- | --- | --- |
| `minicpm-o-realtime` | `map-realtime` | Real-time omni WebSocket protocol (supports `subprotocol`, `audio_in_hz`, `audio_out_hz`) |
| `openai-realtime` | | OpenAI Realtime-compatible WebSocket endpoints (cloud or local servers) |
| `gemini-live` | | Gemini Live WebSocket protocol (separates `thought: true` reasoning from speech/text) |
| `qwen-omni-realtime` | `dashscope-realtime` | Qwen Omni WebSocket protocol (audio-before-image ordering and JPEG caps) |
| `local-duplex` | | Binary frame protocol supporting ROI tile updates |

## Per-provider overrides

You can override `headers`, `query_params`, `subprotocol`, `tool_codec` (`json` or `xml`), `audio_in_hz`, `audio_out_hz`, and `vision_cap` (`{ fps = N }` or `{ max_bytes = N }`) in `[providers.<name>]`. Secrets placed in `headers` or `api_key_env` are redacted from error messages and logs.

Inference servers run outside DeskDive so you can upgrade quantization or serving engines independently.
