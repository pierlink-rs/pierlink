# Pierlink

<p align="center">
  <strong>English</strong> ·
  <a href="README.es.md">Español</a> ·
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="README.zh-TW.md">繁體中文</a> ·
  <a href="README.ja.md">日本語</a>
</p>

> **High-performance Rust webhook debugger & tunnel**: stable subdomain + zombie session takeover + offline edge SQLite buffering (no dropped webhooks) + one-click replay + built-in MCP server + self-hostable binary.

![Pierlink Demo](docs/demo.gif)

> **Status (`v0.1` local MVP):** Core tunnel, edge buffering, live response passthrough, auto/manual replay, embedded Inspect Web UI, built-in `stdio` MCP server (with sensitive header redaction enabled by default), and Toxiproxy chaos tests are implemented and verified locally. Multi-tenant cloud accounts, billing, single-port `443` ALPN/SNI multiplexing, and Streamable HTTP MCP tunneling are **not** included in this repository yet.

---

## Architecture (3-Crate Rust Workspace)

```text
crates/
├── pierlink-proto/   # Shared wire protocol frames ([u32 BE len][JSON]), validation & API DTOs
├── pierlink-edge/    # Edge relay: TLS/TCP tunnel, HTTPS ingress, SQLite WAL buffer, replay API & Inspect UI
└── pierlink-cli/     # Local CLI: exponential backoff reconnect, heartbeat watchdog, HTTP forward & ACK, events/replay, stdio MCP server
```

### What's Implemented Today

- **Stable subdomain & zombie session takeover:** Same subdomain + valid token atomically replaces stale sessions (sending a `Kicked` frame) so subdomains never stay locked after abrupt disconnects.
- **At-least-once edge buffering (SQLite WAL):** Incoming webhooks are persisted before forwarding (default max `512 KiB`, `24h` retention with periodic cleanup).
- **Live response passthrough:** While CLI is online, the local target's HTTP status, headers, and body are returned verbatim (compatible with strict callbacks such as `text/plain` `success` or Slack `url_verification` challenges), accompanied by `X-Pierlink-Event-Id`, `X-Pierlink-Seq`, `X-Pierlink-Status`, and `X-Pierlink-Latency-Ms` headers.
- **Offline buffering & auto-replay on reconnect:** While CLI is offline or times out, the edge persists the request and returns `202 Accepted` (`X-Pierlink-Status: buffered`). When CLI reconnects, all unexpired `pending` events are replayed in ascending `seq` order.
- **Silent TCP blackhole protection:** Heartbeat ping/pong with an idle read watchdog (`max(3 * heartbeat, 6s)`) and per-frame write timeout (`10s`) to detect half-open connections without FIN/RST.
- **One-click replay & embedded Web Inspect UI:** Zero-dependency single-page UI served by `pierlink-edge` at `http://127.0.0.1:9480/` with flicker-free incremental updates, JSON syntax highlighting, Copy cURL, single & batch replay, and 5 UI languages (`English`, `Español`, `简体中文`, `繁體中文`, `日本語`).
- **Pure TLS/TCP tunnel:** Avoids UDP/QUIC to work reliably behind restrictive corporate firewalls.
- **Built-in MCP server (`pierlink mcp`, `stdio`):** Lets AI assistants (Cursor, Claude Desktop, etc.) inspect active sessions, browse/read captured webhook events, build safe `curl` commands, and trigger single/batch replays over JSON-RPC 2.0 — with sensitive headers (`Authorization`, `Cookie`, `Stripe-Signature`, `X-API-Key`, etc.) redacted as `[REDACTED]` by default, logs routed cleanly to `stderr`, and optional `--read-only` mode.

---

## Quick Start (Local Zero-Cost Setup with `*.localtest.me`)

No public domain or VPS required — `*.localtest.me` resolves automatically to `127.0.0.1`.

### 1. Generate local wildcard TLS certificates (`mkcert` recommended)

```bash
# Recommended: install mkcert and trust the local CA
brew install mkcert && mkcert -install

# Generates ./certs/localtest.me.pem, localtest.me-key.pem, and rootCA.pem
./scripts/setup-certs.sh
```

> If `mkcert` is not installed, `scripts/setup-certs.sh` falls back to OpenSSL to generate a local dev CA and wildcard certificate (trust with `--cacert certs/rootCA.pem`).

### 2. Run directly with Cargo

```bash
# Terminal 1: mock local webhook receiver (:3000)
python3 scripts/mock_receiver.py

# Terminal 2: edge relay (HTTPS ingress :8443 / TLS tunnel :9443 / Admin & Inspect UI :9480)
cargo run --bin pierlink-edge

# Terminal 3: CLI client connecting to edge over TLS
cargo run --bin pierlink -- connect \
  --relay 127.0.0.1:9443 \
  --server-name relay.localtest.me \
  --subdomain demo \
  --token dev-token \
  --target http://127.0.0.1:3000 \
  --ca-cert certs/rootCA.pem
```

Send a sample webhook and inspect/replay:

```bash
curl --cacert certs/rootCA.pem \
  -X POST "https://demo.localtest.me:8443/webhooks/stripe" \
  -H "Content-Type: application/json" \
  --data @examples/stripe-webhook.json

cargo run --bin pierlink -- status
cargo run --bin pierlink -- events --subdomain demo
cargo run --bin pierlink -- replay <EVENT_ID>
```

Open **`http://127.0.0.1:9480/`** in your browser for the Web Inspect & Replay UI.

> On macOS with CommandLineTools only (if the Xcode license has not been accepted), prefix Cargo commands with `DEVELOPER_DIR=/Library/Developer/CommandLineTools`.

### 3. Docker Compose Disconnect / Replay & Toxiproxy Chaos Tests

```bash
./scripts/setup-certs.sh
docker compose up -d --build

# Live -> stop CLI -> buffer Stripe/GitHub (202) -> reconnect auto-replay -> manual replay
./scripts/test-disconnect-replay.sh

# Chaos suite via Toxiproxy (latency jitter, silent TCP blackhole, mid-burst TCP RST, integrity audit)
./scripts/test-chaos-toxiproxy.sh
```

> By default `Dockerfile` uses USTC mirrors for faster mainland China builds. Override for upstream/global builds:
> `docker build --build-arg DEBIAN_MIRROR= --build-arg CARGO_MIRROR_INDEX= .`

### 4. Built-in MCP Server Mode (`pierlink mcp`)

Connect AI assistants to your local Pierlink instance over `stdio` JSON-RPC 2.0 (logs go to `stderr` so `stdout` stays clean):

```bash
cargo build -p pierlink-cli
# Sensitive headers are redacted by default; pass --read-only to disable replay tools
./target/debug/pierlink mcp --admin-url http://127.0.0.1:9480 --read-only
```

Example MCP client config (Cursor / Claude Desktop / etc.):

```json
{
  "mcpServers": {
    "pierlink": {
      "command": "/path/to/pierlink/target/debug/pierlink",
      "args": ["mcp", "--admin-url", "http://127.0.0.1:9480"]
    }
  }
}
```

- **Tools:** `list_sessions`, `list_events`, `get_event`, `build_curl`, plus `replay_event` & `replay_pending` (disabled with `--read-only`)
- **Resources:** `pierlink://sessions`, `pierlink://events/{event_id}`
- **Flags:** `--admin-url`, `--admin-token`, `--subdomain`, `--read-only`, `--no-redact` (disable default redaction), `--max-body-chars` (default `16384`)

### 5. Re-record the Demo GIF / MP4

```bash
# Requires Chrome and ffmpeg; runs real edge, CLI, mock receiver, and stdio MCP server locally
./scripts/record_demo.sh
```

---

## Admin / Inspect API (`http://127.0.0.1:9480`)

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/` or `/inspect` | Embedded single-page Web Inspect & Replay UI |
| `GET` | `/healthz` | Health check |
| `GET` | `/api/sessions` | List active tunnel sessions |
| `GET` | `/api/events?subdomain=&status=&limit=` | List captured events (`all` / `pending` / `delivered` / `failed`) |
| `GET` | `/api/events/:event_id` | Full event headers, payload, and delivery metadata |
| `POST` | `/api/events/:event_id/replay` | Reset and dispatch a single event (`replay=true`) |
| `POST` | `/api/subdomains/:subdomain/replay-pending?include_failed=true` | Batch replay pending/failed events |
| `POST` | `/api/cleanup` | Purge expired events immediately |

---

## License

Currently licensed under the [MIT License](LICENSE) (matching `Cargo.toml`).

> **Note:** Open-Core licensing can be updated before public release (for example, `MIT` / `Apache-2.0` for `pierlink-proto` & `pierlink-cli`, or `AGPLv3` for `pierlink-edge`).
