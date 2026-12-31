# PostGhost

LLM-first content development platform. Draft, format, schedule, and publish content across platforms via [Iris](https://github.com/TechGodHQ/iris).

## What It Does

PostGhost is the content layer of the TechGodHQ ecosystem:

- **Draft** — write content once, platform-agnostic
- **Format** — render for multiple platforms (Twitter threads, LinkedIn posts, Instagram captions, blog posts)
- **Schedule** — queue content for future publishing
- **Publish** — send to platforms via Iris's unified messaging API

PostGhost does **not** implement platform providers. It formats content and tells [Iris](https://github.com/TechGodHQ/iris) where to send it.

## Architecture

```
┌─────────────┐     ┌─────────────┐     ┌─────────────────┐
│  PostGhost  │────▶│    Iris     │────▶│  SMS            │
│  (content)  │     │ (transport) │     │  Telegram       │
│             │     │             │     │  Instagram      │
│             │     │             │     │  LinkedIn       │
│             │     │             │     │  ...            │
└─────────────┘     └─────────────┘     └─────────────────┘
```

## Quick Start

```bash
# Build
cargo build --release

# Start the server (requires Iris running on localhost:8090)
cargo run --release -- serve

# Create a draft
cargo run -- draft --title "Hello World" --body "My first post"

# Check server health
cargo run -- doctor
```

## Agent API and MCP

PostGhost exposes its agent operations twice from the same process and the same
shared implementation:

- `/agent/*` — REST/JSON endpoints for programmatic draft, format, publish,
  post, schedule and calendar access.
- `/mcp` — MCP Streamable HTTP (protocol `2026-07-28`), served by the
  `hydra-mcp-http` v0.4.0 runtime.

Both surfaces require an agent API key sent as `Authorization: Bearer pgk_...`.
Create a key with `POST /api/v1/keys` (unauthenticated, intended for the local
operator) and attach it to every request.

The MCP endpoint exposes nine tools — `create_draft`, `list_posts`, `get_post`,
`update_post`, `delete_post`, `schedule_post`, `calendar`, `format_content`,
`publish` — each backed by the
same code path as its REST counterpart. MCP clients must send
`MCP-Protocol-Version: 2026-07-28`, an `Mcp-Method` header matching the JSON-RPC
method, and `Mcp-Name` for `tools/call`. Requests that present an `Origin`
header are rejected.

```bash
curl -s http://127.0.0.1:8092/mcp \
  -H "Authorization: Bearer $POSTGHOST_AGENT_KEY" \
  -H "Content-Type: application/json" \
  -H "Accept: application/json, text/event-stream" \
  -H "MCP-Protocol-Version: 2026-07-28" \
  -H "Mcp-Method: tools/list" \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}'
```

## Tech Stack

| Component | Technology |
|-----------|-----------|
| Language | Rust |
| Server | Axum |
| CLI | Clap |
| HTTP Client | Reqwest |
| Desktop/Mobile UI | Tauri 2.0 *(planned)* |

## License

MIT
