# Local RTX 4090 Examples

Choose the [HTTP setup](http/README.md) for a local OpenAI-compatible vision model over loopback HTTP, or the [realtime setup](omni/README.md) for a native full-duplex WebSocket engine.

DeskDive talks to local inference engines over standard HTTP or WebSocket protocols. Start your preferred inference server on loopback first, then launch DeskDive with the matching `version = 3` configuration file.
