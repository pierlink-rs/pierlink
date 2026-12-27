# Pierlink

<p align="center">
  <a href="README.md">English</a> ·
  <a href="README.es.md">Español</a> ·
  <a href="README.zh-CN.md">简体中文</a> ·
  <strong>繁體中文</strong> ·
  <a href="README.ja.md">日本語</a>
</p>

> **Rust 高效能 Webhook 除錯與公網通道**：固定子網域 + 殭屍連線自動頂替 + 離線邊緣 SQLite 緩衝不掉單 + 一鍵重放 + 內建 MCP Server + 單檔可自部署。

![Pierlink 示範動圖](docs/demo.gif)

> **目前狀態（`v0.1` 本地閉環 MVP）：** 核心通道、邊緣 SQLite 緩衝、線上真實回應透傳、自動/手動重放、內嵌 Inspect 除錯介面、內建 `stdio` MCP Server（預設開啟敏感標頭遮罩）以及 Toxiproxy 真斷流混沌測試均已完成並於本地驗證。多租戶雲端帳號、計費系統、`443` 單埠 ALPN/SNI 多工複用與 Streamable HTTP MCP 穿透**尚未**包含於本儲存庫。

---

## 架構說明（三模組 Rust Workspace）

```text
crates/
├── pierlink-proto/   # 共用協定幀（[u32 BE 長度][JSON]）、驗證與 API DTO
├── pierlink-edge/    # 邊緣轉發服務端：TLS/TCP 通道、HTTPS 入口、SQLite WAL 快取、重放 API 與 Inspect 介面
└── pierlink-cli/     # 本地用戶端：指數退避斷線重連、心跳看門狗、HTTP 轉發與 ACK、檢視/重放指令、stdio MCP Server
```

### 已實作的核心能力

- **固定子網域 + 殭屍工作階段自動頂替：** 相同子網域且 Token 驗證通過的新連線會原子替換舊連線（並發送 `Kicked` 幀），避免異常斷線後子網域遭到鎖死。
- **至少一次邊緣緩衝（SQLite WAL）：** 所有入站 Webhook 會先寫入資料庫再轉發（預設單筆上限 `512 KiB`，保留 `24h` 並定期自動清理過期資料）。
- **線上真實回應透傳：** CLI 在線時原樣透傳本地服務的狀態碼、回應標頭與內容（相容於 `text/plain` `success` 或 Slack `url_verification` 等嚴格回呼），並附加 `X-Pierlink-Event-Id`、`X-Pierlink-Seq`、`X-Pierlink-Status`、`X-Pierlink-Latency-Ms` 標頭。
- **斷線離線快取 + 重連依序自動補推：** CLI 離線或 ACK 逾時時，邊緣會先落庫並回傳 `202 Accepted`（`X-Pierlink-Status: buffered`）；重連後依 `seq` 遞增順序自動重放所有未過期的 `pending` 事件。
- **靜默 TCP 黑洞防護：** 心跳 Ping/Pong 搭配讀取閒置看門狗（`max(3 * heartbeat, 6s)`）與單幀寫入逾時（`10s`），即時偵測無 FIN/RST 的半開死連線並觸發重連。
- **一鍵重放與內嵌 Web Inspect 介面：** `pierlink-edge` 於 `http://127.0.0.1:9480/` 直接提供零外部依賴單頁除錯台，支援無閃爍增量更新、JSON 語法突顯、複製 cURL、單筆/批次重放與 5 種介面語言（`English`、`Español`、`简体中文`、`繁體中文`、`日本語`）。
- **純 TLS/TCP 通道：** 不依賴 UDP/QUIC，可穩定穿透限制嚴格的辦公與企業防火牆。
- **內建 MCP Server（`pierlink mcp`，`stdio`）：** 讓 AI 助理（Cursor、Claude Desktop 等）透過 JSON-RPC 2.0 檢視活躍工作階段、讀取 Webhook 詳情、產生安全跳脫的 `curl` 指令並觸發單筆/批次重放——預設將敏感標頭（`Authorization`、`Cookie`、`Stripe-Signature`、`X-API-Key` 等）遮罩為 `[REDACTED]`，日誌嚴格輸出至 `stderr`，並支援 `--read-only` 唯讀模式。

---

## 快速開始（基於 `*.localtest.me` 的零成本本地測試）

無需購買網域或雲端主機，`*.localtest.me` 會自動解析至 `127.0.0.1`。

### 1. 產生本地萬用字元 TLS 憑證（推薦 `mkcert`）

```bash
# 推薦：安裝 mkcert 並信任本地根憑證
brew install mkcert && mkcert -install

# 產生 ./certs/localtest.me.pem、localtest.me-key.pem 與 rootCA.pem
./scripts/setup-certs.sh
```

> 若未安裝 `mkcert`，`scripts/setup-certs.sh` 會自動改用 OpenSSL 產生本地開發 CA 與萬用字元憑證（呼叫時請加上 `--cacert certs/rootCA.pem`）。

### 2. 使用 Cargo 直接執行

```bash
# 終端機 1：啟動本地模擬接收端（:3000）
python3 scripts/mock_receiver.py

# 終端機 2：啟動邊緣轉發服務端（HTTPS 入口 :8443 / TLS 通道 :9443 / 管理與 Inspect 介面 :9480）
cargo run --bin pierlink-edge

# 終端機 3：啟動本地 CLI 用戶端連線通道
cargo run --bin pierlink -- connect \
  --relay 127.0.0.1:9443 \
  --server-name relay.localtest.me \
  --subdomain demo \
  --token dev-token \
  --target http://127.0.0.1:3000 \
  --ca-cert certs/rootCA.pem
```

發送測試回呼並檢視/重放：

```bash
curl --cacert certs/rootCA.pem \
  -X POST "https://demo.localtest.me:8443/webhooks/stripe" \
  -H "Content-Type: application/json" \
  --data @examples/stripe-webhook.json

cargo run --bin pierlink -- status
cargo run --bin pierlink -- events --subdomain demo
cargo run --bin pierlink -- replay <EVENT_ID>
```

在瀏覽器開啟 **`http://127.0.0.1:9480/`** 即可使用 Web Inspect 除錯與一鍵重放介面。

> 在 macOS 僅安裝 CommandLineTools（尚未同意 Xcode 授權協議）時，請於 Cargo 指令前加上 `DEVELOPER_DIR=/Library/Developer/CommandLineTools`。

### 3. Docker Compose 斷線重放與 Toxiproxy 混沌測試

```bash
./scripts/setup-certs.sh
docker compose up -d --build

# 自動化驗證：線上推送 -> 停止 CLI -> 離線緩衝 Stripe/GitHub (202) -> 重連自動補推 -> 手動重放
./scripts/test-disconnect-replay.sh

# Toxiproxy 混沌壓測：高延遲抖動、TCP 靜默黑洞、洪峰中途 TCP RST 與全量帳本完整性校驗
./scripts/test-chaos-toxiproxy.sh
```

> `Dockerfile` 預設使用 USTC 鏡像以加速中國大陸建置；若在海外或 CI 中希望改回官方來源，可執行：
> `docker build --build-arg DEBIAN_MIRROR= --build-arg CARGO_MIRROR_INDEX= .`

### 4. 內建 MCP Server 模式（`pierlink mcp`）

透過 `stdio` JSON-RPC 2.0 將本地 Pierlink 除錯能力接入 AI 助理（日誌固定輸出至 `stderr`，確保 `stdout` 僅含協定幀）：

```bash
cargo build -p pierlink-cli
# 預設開啟敏感標頭遮罩；加上 --read-only 可停用重放等寫入操作
./target/debug/pierlink mcp --admin-url http://127.0.0.1:9480 --read-only
```

MCP 用戶端設定範例（Cursor / Claude Desktop 等）：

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

- **Tools：** `list_sessions`、`list_events`、`get_event`、`build_curl`，以及 `replay_event` / `replay_pending`（`--read-only` 下停用）
- **Resources：** `pierlink://sessions`、`pierlink://events/{event_id}`
- **參數：** `--admin-url`、`--admin-token`、`--subdomain`、`--read-only`、`--no-redact`（關閉預設遮罩）、`--max-body-chars`（預設 `16384`）

### 5. 重新錄製示範 GIF / MP4

```bash
# 需本機已安裝 Chrome 與 ffmpeg；會啟動真實服務端、CLI、模擬接收端與 stdio MCP Server 進行錄製
./scripts/record_demo.sh
```

---

## 管理與除錯 API（`http://127.0.0.1:9480`）

| 方法 | 路徑 | 說明 |
| --- | --- | --- |
| `GET` | `/` 或 `/inspect` | 內嵌單頁 Web Inspect 與重放介面 |
| `GET` | `/healthz` | 健康檢查 |
| `GET` | `/api/sessions` | 檢視目前活躍通道工作階段 |
| `GET` | `/api/events?subdomain=&status=&limit=` | 查詢歷史事件（`all` / `pending` / `delivered` / `failed`） |
| `GET` | `/api/events/:event_id` | 檢視完整請求標頭、內容與投遞中繼資料 |
| `POST` | `/api/events/:event_id/replay` | 重設並立即重放單筆事件（`replay=true`） |
| `POST` | `/api/subdomains/:subdomain/replay-pending?include_failed=true` | 批次重放待投遞或失敗事件 |
| `POST` | `/api/cleanup` | 立即清理已過期事件 |

---

## 開源授權

目前本儲存庫採用 [MIT 授權條款](LICENSE)（與根目錄 `Cargo.toml` 一致）。

> **說明：** 在正式公開前可依 Open-Core 策略調整授權方案（例如：`pierlink-proto` 與 `pierlink-cli` 採用 `MIT` / `Apache-2.0`，`pierlink-edge` 採用 `AGPLv3`）。
