# Local HTTP Vision Setup (`brain_only`)

This example connects DeskDive to a local OpenAI-compatible vision server running on loopback (`http://127.0.0.1:8001/v1`) with zero cloud API calls.

## Quick start

1. Start an OpenAI-compatible vision server (for example `vllm/vllm-openai` via `compose.yaml`, Ollama, or llama.cpp server) bound to `127.0.0.1:8001`.
2. Edit `model` in `deskdive.toml` to match the model served by your local endpoint.
3. Verify the local config and environment:
   ```bash
   deskdive --config examples/rtx4090/http/deskdive.toml doctor --json
   ```
4. Launch DeskDive:
   ```bash
   deskdive --config examples/rtx4090/http/deskdive.toml run
   ```

No API key is required for unauthenticated loopback servers. If your server requires a bearer token, set `api_key_env` under `[providers.local_vlm]` and export that environment variable.
