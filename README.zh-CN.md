# Pierlink

<p align="center">
  <a href="README.md">English</a> ·
  <a href="README.es.md">Español</a> ·
  <strong>简体中文</strong> ·
  <a href="README.zh-TW.md">繁體中文</a> ·
  <a href="README.ja.md">日本語</a>
</p>

> **Rust 高性能 Webhook 调试与公网隧道**：固定子域名 + 僵尸连接自动顶替 + 离线边缘 SQLite 缓冲不丢单 + 一键重放 + 内置 MCP Server + 单文件可自部署。

![Pierlink 演示动图](docs/demo.gif)

> **当前状态（`v0.1` 本地闭环 MVP）：** 核心隧道、边缘 SQLite 缓冲、在线真实响应透传、自动/手动重放、内嵌 Inspect 调试界面、内置 `stdio` MCP Server（默认开启敏感 Header 脱敏）以及 Toxiproxy 真断流混沌测试均已实现并完成本地验证。多租户云端账号、计费系统、`443` 单端口 ALPN/SNI 复用与 Streamable HTTP MCP 穿透**尚未**包含在本仓库中。

---

## 架构说明（三模块 Rust Workspace）

```text
crates/
├── pierlink-proto/   # 共享协议帧（[u32 BE 长度][JSON]）、校验与 API DTO
├── pierlink-edge/    # 边缘转发服务端：TLS/TCP 隧道、HTTPS 入口、SQLite WAL 缓存、重放 API 与 Inspect 界面
└── pierlink-cli/     # 本地客户端：指数退避断线重连、心跳看门狗、HTTP 转发与 ACK、查看/重放命令、stdio MCP Server
```

### 已实现的核心能力

- **固定子域名 + 僵尸会话自动顶替：** 同子域名且 Token 校验通过的新连接会原子替换旧连接（并发送 `Kicked` 帧），避免异常断线后子域名被锁死。
- **至少一次边缘缓冲（SQLite WAL）：** 所有入站 Webhook 优先落库再转发（默认单条上限 `512 KiB`，保留 `24h` 并定时自动清理过期数据）。
- **在线真实响应透传：** CLI 在线时原样透传本地服务的状态码、响应头与响应体（兼容支付宝 `text/plain` `success`、Slack `url_verification` 等严格回调），并附加 `X-Pierlink-Event-Id`、`X-Pierlink-Seq`、`X-Pierlink-Status`、`X-Pierlink-Latency-Ms` 响应头。
- **断线离线缓存 + 重连按序自动补推：** CLI 离线或 ACK 超时时，边缘会先落库并返回 `202 Accepted`（`X-Pierlink-Status: buffered`）；重连后按 `seq` 升序自动重放所有未过期的 `pending` 事件。
- **静默 TCP 黑洞防护：** 心跳 Ping/Pong 搭配读空闲看门狗（`max(3 * heartbeat, 6s)`）与单帧写超时（`10s`），及时发现无 FIN/RST 的半开死连接并触发重连。
- **一键重放与内嵌 Web Inspect 界面：** `pierlink-edge` 在 `http://127.0.0.1:9480/` 直接提供零外部依赖单页调试台，支持无闪烁增量更新、JSON 语法高亮、复制 cURL、单条/批量重放及 5 种界面语言（`English`、`Español`、`简体中文`、`繁體中文`、`日本語`）。
- **纯 TLS/TCP 隧道：** 不依赖 UDP/QUIC，稳定穿过限制严格的办公与企业防火墙。
- **内置 MCP Server（`pierlink mcp`，`stdio`）：** 让 AI 助手（Cursor、Claude Desktop 等）通过 JSON-RPC 2.0 查看活跃会话、读取 Webhook 详情、生成安全转义的 `curl` 命令并触发单条/批量重放——默认将敏感请求头（`Authorization`、`Cookie`、`Stripe-Signature`、`X-API-Key` 等）脱敏为 `[REDACTED]`，日志严格输出到 `stderr`，并支持 `--read-only` 只读模式。

---

## 快速开始（基于 `*.localtest.me` 的零成本本地测试）

无需购买域名或云服务器，`*.localtest.me` 会自动解析到 `127.0.0.1`。

### 1. 生成本地通配符 TLS 证书（推荐 `mkcert`）

```bash
# 推荐：安装 mkcert 并信任本地根证书
brew install mkcert && mkcert -install

# 生成 ./certs/localtest.me.pem、localtest.me-key.pem 与 rootCA.pem
./scripts/setup-certs.sh
```

> 若未安装 `mkcert`，`scripts/setup-certs.sh` 会自动回退到 OpenSSL 生成本地开发 CA 与通配符证书（调用时传 `--cacert certs/rootCA.pem`）。

### 2. 使用 Cargo 直接运行

```bash
# 终端 1：启动本地模拟接收端（:3000）
python3 scripts/mock_receiver.py

# 终端 2：启动边缘转发服务端（HTTPS 入口 :8443 / TLS 隧道 :9443 / 管理与 Inspect 界面 :9480）
cargo run --bin pierlink-edge

# 终端 3：启动本地 CLI 客户端连接隧道
cargo run --bin pierlink -- connect \
  --relay 127.0.0.1:9443 \
  --server-name relay.localtest.me \
  --subdomain demo \
  --token dev-token \
  --target http://127.0.0.1:3000 \
  --ca-cert certs/rootCA.pem
```

发送测试回调并查看/重放：

```bash
curl --cacert certs/rootCA.pem \
  -X POST "https://demo.localtest.me:8443/webhooks/stripe" \
  -H "Content-Type: application/json" \
  --data @examples/stripe-webhook.json

cargo run --bin pierlink -- status
cargo run --bin pierlink -- events --subdomain demo
cargo run --bin pierlink -- replay <EVENT_ID>
```

在浏览器打开 **`http://127.0.0.1:9480/`** 即可使用 Web Inspect 调试与一键重放界面。

> 在 macOS 仅安装了 CommandLineTools（未同意 Xcode 许可协议）时，请在 Cargo 命令前加上 `DEVELOPER_DIR=/Library/Developer/CommandLineTools`。

### 3. Docker Compose 断线重放与 Toxiproxy 混沌测试

```bash
./scripts/setup-certs.sh
docker compose up -d --build

# 自动化验证：在线推送 -> 停止 CLI -> 离线缓冲 Stripe/GitHub (202) -> 重连自动补推 -> 手动重放
./scripts/test-disconnect-replay.sh

# Toxiproxy 混沌压测：高延迟抖动、TCP 静默黑洞、洪峰中途 TCP RST 与全量账本完整性校验
./scripts/test-chaos-toxiproxy.sh
```

> `Dockerfile` 默认使用 USTC 镜像以加速国内构建。若在海外或 CI 中希望改回官方源，可执行：
> `docker build --build-arg DEBIAN_MIRROR= --build-arg CARGO_MIRROR_INDEX= .`

### 4. 内置 MCP Server 模式（`pierlink mcp`）

通过 `stdio` JSON-RPC 2.0 将本地 Pierlink 调试能力接入 AI 助手（日志固定输出至 `stderr`，保证 `stdout` 仅含协议帧）：

```bash
cargo build -p pierlink-cli
# 默认开启敏感请求头脱敏；加上 --read-only 可禁用重放等写操作
./target/debug/pierlink mcp --admin-url http://127.0.0.1:9480 --read-only
```

MCP 客户端配置示例（Cursor / Claude Desktop 等）：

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

- **Tools：** `list_sessions`、`list_events`、`get_event`、`build_curl`，以及 `replay_event` / `replay_pending`（`--read-only` 下关闭）
- **Resources：** `pierlink://sessions`、`pierlink://events/{event_id}`
- **参数：** `--admin-url`、`--admin-token`、`--subdomain`、`--read-only`、`--no-redact`（关闭默认脱敏）、`--max-body-chars`（默认 `16384`）

### 5. 重新录制演示 GIF / MP4

```bash
# 需本机已安装 Chrome 与 ffmpeg；会启动真实服务端、CLI、模拟接收端与 stdio MCP Server 录制
./scripts/record_demo.sh
```

---

## 管理与调试 API（`http://127.0.0.1:9480`）

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/` 或 `/inspect` | 内嵌单页 Web Inspect 与重放界面 |
| `GET` | `/healthz` | 健康检查 |
| `GET` | `/api/sessions` | 查看当前活跃隧道会话 |
| `GET` | `/api/events?subdomain=&status=&limit=` | 查询历史事件（`all` / `pending` / `delivered` / `failed`） |
| `GET` | `/api/events/:event_id` | 查看完整请求头、负载内容与投递元数据 |
| `POST` | `/api/events/:event_id/replay` | 重置并立即重放单条事件（`replay=true`） |
| `POST` | `/api/subdomains/:subdomain/replay-pending?include_failed=true` | 批量重放待投递或失败事件 |
| `POST` | `/api/cleanup` | 立即清理已过期事件 |

---

## 开源许可

当前仓库使用 [MIT 许可证](LICENSE)（与根目录 `Cargo.toml` 保持一致）。

> **说明：** 在正式公开前可根据 Open-Core 策略调整许可方案（例如：`pierlink-proto` 与 `pierlink-cli` 采用 `MIT` / `Apache-2.0`，`pierlink-edge` 采用 `AGPLv3`）。
