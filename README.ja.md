# Pierlink

<p align="center">
  <a href="README.md">English</a> ·
  <a href="README.es.md">Español</a> ·
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="README.zh-TW.md">繁體中文</a> ·
  <strong>日本語</strong>
</p>

> **Rust 製の高性能 Webhook デバッガ & トンネル**: 固定サブドメイン + ゾンビセッション自動引き継ぎ + オフライン時のエッジ SQLite バッファ（取りこぼしゼロ）+ ワンクリック再送 + 内蔵 MCP Server + セルフホスト対応バイナリ。

![Pierlink デモ](docs/demo.gif)

> **現在のステータス（`v0.1` ローカル MVP）:** コアトンネル、エッジバッファリング、オンライン時のレスポンス透過、自動/手動リプレイ、内蔵 Inspect Web UI、内蔵 `stdio` MCP Server（機密ヘッダーの自動マスクをデフォルト有効化）、Toxiproxy カオステストを実装・検証済みです。マルチテナントクラウドアカウント、課金機能、単一ポート `443` の ALPN/SNI 多重化、Streamable HTTP MCP トンネリングは本リポジトリには**まだ含まれていません**。

---

## アーキテクチャ（3 クレート構成の Rust Workspace）

```text
crates/
├── pierlink-proto/   # 共有プロトコルフレーム（[u32 BE 長][JSON]）、バリデーション、API DTO
├── pierlink-edge/    # エッジリレー：TLS/TCP トンネル、HTTPS イングレス、SQLite WAL バッファ、リプレイ API、Inspect UI
└── pierlink-cli/     # ローカル CLI：指数バックオフ再接続、ハートビート監視、HTTP 転送 & ACK、events/replay コマンド、stdio MCP Server
```

### 実装済みの機能

- **固定サブドメインとゾンビセッション引き継ぎ:** 同一サブドメインと有効なトークンで再接続すると、古いセッションをアトミックに置換（`Kicked` フレーム送信）し、予期しない切断後もサブドメインがロックされません。
- **At-least-once エッジバッファリング（SQLite WAL）:** 受信した Webhook は転送前に永続化されます（デフォルト上限 `512 KiB`、`24h` 保持・定期自動削除）。
- **オンライン時のレスポンス透過:** CLI 接続中はローカルサービスの HTTP ステータス・ヘッダー・ボディをそのまま返却します（`text/plain` `success` や Slack `url_verification` 等の厳格なコールバックに対応）。メタデータとして `X-Pierlink-Event-Id`、`X-Pierlink-Seq`、`X-Pierlink-Status`、`X-Pierlink-Latency-Ms` を付与します。
- **オフライン保存と再接続時の自動リプレイ:** CLI がオフラインまたはタイムアウトした際はリクエストを保存して `202 Accepted`（`X-Pierlink-Status: buffered`）を返し、再接続時に未期限切れの `pending` イベントを `seq` 昇順で自動再送します。
- **サイレント TCP ブラックホール対策:** ハートビート Ping/Pong に加え、アイドル読み取りウォッチドッグ（`max(3 * heartbeat, 6s)`）とフレーム書き込みタイムアウト（`10s`）を備え、FIN/RST なしのハーフオープン切断を検知して再接続します。
- **ワンクリック再送と内蔵 Web Inspect UI:** 外部依存ゼロのシングルページ UI を `pierlink-edge` が `http://127.0.0.1:9480/` で配信。ちらつきのない差分更新、JSON シンタックスハイライト、cURL コピー、単体/一括リプレイ、5 言語対応（`English`、`Español`、`简体中文`、`繁體中文`、`日本語`）。
- **純粋な TLS/TCP トンネル:** UDP/QUIC を使用しないため、制限の厳しい企業ファイアウォール環境でも安定動作します。
- **内蔵 MCP Server（`pierlink mcp`、`stdio`）:** AI アシスタント（Cursor、Claude Desktop など）から JSON-RPC 2.0 経由でセッション確認、Webhook 詳細取得、安全な `curl` 生成、単体/一括リプレイを実行可能。`Authorization`、`Cookie`、`Stripe-Signature`、`X-API-Key` などの機密ヘッダーはデフォルトで `[REDACTED]` にマスクされ、ログは `stderr` に分離出力されます（`--read-only` モード対応）。

---

## クイックスタート（`*.localtest.me` による無料ローカル環境）

独自ドメインや VPS は不要です。`*.localtest.me` は自動的に `127.0.0.1` に解決されます。

### 1. ローカル用ワイルドカード TLS 証明書の生成（`mkcert` 推奨）

```bash
# 推奨：mkcert をインストールしてローカル CA を信頼
brew install mkcert && mkcert -install

# ./certs/localtest.me.pem、localtest.me-key.pem、rootCA.pem を生成
./scripts/setup-certs.sh
```

> `mkcert` が未インストールの場合、`scripts/setup-certs.sh` は OpenSSL にフォールバックしてローカル開発用 CA とワイルドカード証明書を生成します（接続時は `--cacert certs/rootCA.pem` を指定してください）。

### 2. Cargo で直接起動

```bash
# ターミナル 1：ローカルのモック Webhook 受信サーバー（:3000）
python3 scripts/mock_receiver.py

# ターミナル 2：エッジリレー（HTTPS 入口 :8443 / TLS トンネル :9443 / 管理・Inspect UI :9480）
cargo run --bin pierlink-edge

# ターミナル 3：TLS 経由で接続する CLI クライアント
cargo run --bin pierlink -- connect \
  --relay 127.0.0.1:9443 \
  --server-name relay.localtest.me \
  --subdomain demo \
  --token dev-token \
  --target http://127.0.0.1:3000 \
  --ca-cert certs/rootCA.pem
```

テスト Webhook の送信と確認・再送：

```bash
curl --cacert certs/rootCA.pem \
  -X POST "https://demo.localtest.me:8443/webhooks/stripe" \
  -H "Content-Type: application/json" \
  --data @examples/stripe-webhook.json

cargo run --bin pierlink -- status
cargo run --bin pierlink -- events --subdomain demo
cargo run --bin pierlink -- replay <EVENT_ID>
```

ブラウザで **`http://127.0.0.1:9480/`** を開くと Web Inspect & Replay UI が利用できます。

> macOS で CommandLineTools のみを使用している場合（Xcode ライセンス未同意時）は、Cargo コマンドの先頭に `DEVELOPER_DIR=/Library/Developer/CommandLineTools` を付けてください。

### 3. Docker Compose 切断/リプレイ & Toxiproxy カオステスト

```bash
./scripts/setup-certs.sh
docker compose up -d --build

# オンライン配信 -> CLI 停止 -> Stripe/GitHub 保存 (202) -> 再接続自動リプレイ -> 手動リプレイ
./scripts/test-disconnect-replay.sh

# Toxiproxy カオステスト（遅延ジッター、サイレント TCP ブラックホール、バースト中の TCP RST、整合性監査）
./scripts/test-chaos-toxiproxy.sh
```

> `Dockerfile` はデフォルトで中国本土向け USTC ミラーを使用します。公式ソースを使う場合は次のように上書きしてください：
> `docker build --build-arg DEBIAN_MIRROR= --build-arg CARGO_MIRROR_INDEX= .`

### 4. 内蔵 MCP Server モード（`pierlink mcp`）

`stdio` JSON-RPC 2.0 経由でローカルの Pierlink を AI アシスタントに接続できます（ログは `stderr` に出力し、`stdout` はプロトコル専用に保たれます）：

```bash
cargo build -p pierlink-cli
# 機密ヘッダーはデフォルトでマスクされます。再送を禁止する場合は --read-only を付けてください
./target/debug/pierlink mcp --admin-url http://127.0.0.1:9480 --read-only
```

MCP クライアント設定例（Cursor / Claude Desktop など）：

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

- **Tools:** `list_sessions`、`list_events`、`get_event`、`build_curl`、および `replay_event` / `replay_pending`（`--read-only` 時は無効）
- **Resources:** `pierlink://sessions`、`pierlink://events/{event_id}`
- **オプション:** `--admin-url`、`--admin-token`、`--subdomain`、`--read-only`、`--no-redact`（デフォルトのマスクを解除）、`--max-body-chars`（デフォルト `16384`）

### 5. デモ GIF / MP4 の再録画

```bash
# Chrome と ffmpeg が必要です。実際の edge・CLI・モック受信サーバー・stdio MCP Server をローカル起動して録画します
./scripts/record_demo.sh
```

---

## 管理 / Inspect API（`http://127.0.0.1:9480`）

| メソッド | パス | 説明 |
| --- | --- | --- |
| `GET` | `/` または `/inspect` | 内蔵シングルページ Web Inspect & Replay UI |
| `GET` | `/healthz` | ヘルスチェック |
| `GET` | `/api/sessions` | アクティブなトンネルセッション一覧 |
| `GET` | `/api/events?subdomain=&status=&limit=` | 受信イベント一覧（`all` / `pending` / `delivered` / `failed`） |
| `GET` | `/api/events/:event_id` | ヘッダー、ペイロード、配信メタデータの詳細 |
| `POST` | `/api/events/:event_id/replay` | 単一イベントをリセットして再送（`replay=true`） |
| `POST` | `/api/subdomains/:subdomain/replay-pending?include_failed=true` | 保留中・失敗イベントを一括再送 |
| `POST` | `/api/cleanup` | 期限切れイベントを即時削除 |

---

## ライセンス

現在は [MIT License](LICENSE) の下で公開されています（`Cargo.toml` と同一）。

> **備考:** 一般公開前に Open-Core 方針に合わせてライセンスを変更できます（例：`pierlink-proto`・`pierlink-cli` は `MIT` / `Apache-2.0`、`pierlink-edge` は `AGPLv3`）。
