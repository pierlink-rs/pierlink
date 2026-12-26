# Pierlink

> **High-performance Rust webhook debugger & tunnel**: stable subdomain + zombie session takeover + offline edge SQLite buffering (no dropped webhooks) + one-click replay + self-hostable single binary.
>
> **Rust 高性能 Webhook 调试与公网隧道**：固定子域名 + 僵尸连接自动顶替 + 离线边缘 SQLite 缓冲不丢单 + 一键重放 + 可自部署。

<!-- Demo GIF placeholder: add docs/demo.gif and uncomment the line below -->
<!-- ![Pierlink Demo](docs/demo.gif) -->

> **Status (`v0.1` local MVP):** Core tunnel, edge buffering, live response passthrough, auto/manual replay, embedded Inspect Web UI, and chaos testing are implemented and verified locally. Public cloud multi-tenant accounts, billing, and single-port `443` ALPN/SNI multiplexing are **not** included in this repository yet.

---

## Architecture (3-Crate Rust Workspace)

```text
crates/
├── pierlink-proto/   # Shared wire protocol frames ([u32 BE len][JSON]), validation & API DTOs
├── pierlink-edge/    # Edge relay: TLS/TCP tunnel, HTTPS ingress, SQLite WAL buffer, replay API & Inspect UI
└── pierlink-cli/     # Local CLI: exponential backoff reconnect, heartbeat watchdog, HTTP forward & ACK, events/replay
```

### What's Implemented Today

- **Stable subdomain & zombie session takeover:** Same subdomain + valid token atomically replaces stale sessions (sending `Kicked` frame) so subdomains don't get locked after abrupt disconnects.
- **At-least-once edge buffering (SQLite WAL):** Incoming webhooks are persisted before forwarding (default max `512 KiB`, `24h` retention with periodic cleanup).
- **Live response passthrough:** While CLI is online, the target's HTTP status, headers, and body are returned verbatim (works with strict callbacks such as `text/plain` `success` or Slack `url_verification` challenges), with `X-Pierlink-Event-Id`, `X-Pierlink-Seq`, `X-Pierlink-Status`, and `X-Pierlink-Latency-Ms` metadata headers.
- **Offline buffering & auto-replay on reconnect:** While CLI is offline or times out, edge persists the request and returns `202 Accepted` (`X-Pierlink-Status: buffered`). When CLI reconnects, all unexpired `pending` events are replayed in ascending `seq` order.
- **Silent TCP blackhole protection:** Heartbeat ping/pong with idle read watchdog (`max(3 * heartbeat, 6s)`) and per-frame write timeout (`10s`) to detect half-open connections without FIN/RST.
- **One-click manual replay & embedded Web Inspect UI:** Zero-dependency single-page UI served by `pierlink-edge` at `http://127.0.0.1:9480/` with incremental (flicker-free) updates, JSON syntax highlighting, Copy cURL, single & batch replay, and i18n (`English` default, `Español`, `简体中文`, `繁體中文`, `日本語`).
- **Pure TLS/TCP tunnel:** Avoids UDP/QUIC to work reliably behind restrictive corporate firewalls.

---

## Quick Start (Local Zero-Cost Setup with `*.localtest.me`)

No public domain or VPS required — `*.localtest.me` resolves automatically to `127.0.0.1`.

### 1. Generate local wildcard TLS certificates (`mkcert` recommended)

```bash
# Recommended: install mkcert and trust local CA
brew install mkcert && mkcert -install

# Generates ./certs/localtest.me.pem, localtest.me-key.pem, rootCA.pem
./scripts/setup-certs.sh
```

> If `mkcert` is not installed, `scripts/setup-certs.sh` falls back to OpenSSL to generate a local dev CA and wildcard certificate (`--cacert certs/rootCA.pem`).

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

> On macOS with CommandLineTools only (if Xcode license is not accepted), prefix Cargo commands with `DEVELOPER_DIR=/Library/Developer/CommandLineTools`.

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

> **Note:** Open-Core licensing can be updated before public release (e.g., `MIT` / `Apache-2.0` for `pierlink-proto` & `pierlink-cli`, or `AGPLv3` for `pierlink-edge`).

---

## 中文简要说明

1. **生成本地证书**：运行 `./scripts/setup-certs.sh`（优先 `mkcert`，未安装时自动回退 OpenSSL 本地 CA）。
2. **启动闭环**：
   - Docker 方式：`docker compose up -d --build`（默认端口：Webhook 入口 `8443`、TLS 隧道 `9443`、管理与 Inspect 界面 `9480`）。
   - 验证断线重放：`./scripts/test-disconnect-replay.sh`；验证真断流与并发压测：`./scripts/test-chaos-toxiproxy.sh`。
3. **打开调试台**：浏览器访问 `http://127.0.0.1:9480/`，支持在线会话状态、实时无闪烁事件流、JSON 高亮、一键重放、复制 cURL 及 5 种语言切换（默认英文）。
4. **范围说明**：本仓库为开源核心（Open-Core）`v0.1` 本地闭环版本，不包含商业计费、用户系统或生产部署配置。
