# Local Full-Duplex WebSocket Setup (`full_duplex`)

This example connects DeskDive to a local full-duplex WebSocket inference server running on loopback (`ws://127.0.0.1:8091/v1/realtime`).

## Quick start

1. Run your external full-duplex engine (for example an OpenAI Realtime compatible or MiniCPM-o Realtime compatible server) on `127.0.0.1:8091`. Keep the inference engine outside DeskDive.
2. Adjust `kind`, `endpoint`, and `model` in `deskdive.toml` to match your running server. Supported duplex provider kinds are `minicpm-o-realtime`, `openai-realtime`, `gemini-live`, `qwen-omni-realtime`, and `local-duplex`.
3. Verify the local config and environment:
   ```bash
   deskdive --config examples/rtx4090/omni/deskdive.toml doctor --json
   ```
4. Launch DeskDive:
   ```bash
   deskdive --config examples/rtx4090/omni/deskdive.toml run
   ```

When using a single 24 GB GPU, choose a quantized checkpoint and context size that keep free VRAM headroom for your desktop compositor and capture pipeline.
