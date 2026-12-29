# Tunbay 阶段 1 真实验收清单

在开始验收前，请确认 [DEPLOY.md](./DEPLOY.md) 中的部署步骤已完成。  
每项完成后在 `[ ]` 中打勾并记录实际现象 / 日志摘要（注意：**不要把真实 Token 或 VPS IP 写入仓库**）。

---

## A. VPS 前置检查

- [ ] **磁盘与内存**：`df -h` 与 `free -h` 确认剩余空间充足（`caddy` + `tunbay-edge` + 日志上限总计 ~100–200MB）。
- [ ] **端口冲突检查（重点核对 `hy2aly.tunbay.net`）**：
  ```bash
  ss -tulpn | grep -E ':80\b|:443\b|:8443\b|:9443\b|:9480\b'
  ```
  - [ ] TCP 80 / 443 由 `caddy` 监听（或已与现有服务妥善解耦）。
  - [ ] UDP 443 未与 `hy2aly.tunbay.net` 冲突（如冲突已在 Caddy 关闭 `h3`）。
  - [ ] TCP 9443 由 `tunbay-edge` 监听。
  - [ ] TCP 8443 与 9480 仅监听在 `127.0.0.1`（未暴露公网）。
- [ ] **防火墙**：仅放行 TCP 80、443、9443（以及必要的 SSH 端口）。
- [ ] **Cloudflare 灰云核对**：`tunbay.net`、`*.tunbay.net`、`relay.tunbay.net` 均为 **DNS only（灰云）**。
- [ ] **证书与健康检查**：
  - [ ] `journalctl -u caddy` 显示通配符证书 `*.tunbay.net` 签发成功且无 `CF_API_TOKEN` 泄露。
  - [ ] `curl -fsS https://tunbay.net/_health` 返回 `{"ok":true}`。
  - [ ] `curl -fsS https://demo.tunbay.net/_health` 返回 `{"ok":true}` 且证书有效（无需 `-k`）。
- [ ] **systemd 优雅退出验证**：
  - [ ] `sudo systemctl restart tunbay-edge` 在 1–2 秒内完成（无 90s 超时 `SIGKILL`），日志出现 `shutdown signal received, exiting tunbay-edge`。
- [ ] **权限与安全底线**：
  - [ ] `/etc/caddy/caddy.env` 与 `/etc/tunbay/edge.env` 权限均为 `600`（`root:root`）。
  - [ ] `/etc/tunbay/tls/privkey.pem` 权限为 `640`（`root:tunbay`）。
  - [ ] `journalctl --disk-usage` 受控在 `100M` 内。

---

## B. 3 项真实公网验收测试

### 测试 1：真实 GitHub Webhook（签名头透传 + 断线 SQLite 缓冲补发 + 一键 Replay）

准备本地接收器（例如 `python3 scripts/mock_receiver.py` 监听 `127.0.0.1:3000`），并另开终端建立 SSH 端口转发：
```bash
ssh -N -L 9480:127.0.0.1:9480 <USER>@<VPS_HOST>
```

1. [ ] **在线直通与签名头透传**：
   - 本地启动：
     ```bash
     tunbay connect --relay relay.tunbay.net:9443 --subdomain gh-test \
       --token "<TUNBAY_REQUIRED_TOKEN>" --target http://127.0.0.1:3000 \
       --ca-cert /etc/ssl/cert.pem
     ```
   - 在 GitHub 某个测试仓库配置 Webhook：`https://gh-test.tunbay.net/webhooks/github`，Secret 设为测试值，触发一次 `ping` 或 `push`。
   - 确认本地收到请求，且 **完整保留 `X-Hub-Signature-256`、`X-GitHub-Event`、`X-GitHub-Delivery`** 等原始请求头及原始 body，可正常通过 HMAC-SHA256 验签。
   - 确认 GitHub Deliveries 面板显示 `200 OK` 及响应头 `x-tunbay-status: delivered`。

2. [ ] **断线离线 SQLite 缓冲与重连自动补发**：
   - `Ctrl+C` 停止本地 `tunbay connect`。
   - 在 GitHub 面板点 **Redeliver** 或再触发一次 `push`。
   - 确认 GitHub 收到 `202 Accepted`（响应头 `x-tunbay-status: buffered`），事件已持久化至 VPS `/var/lib/tunbay/tunbay.db`。
   - 重新启动 `tunbay connect`（相同 `--subdomain` 与 `--token`）。
   - 确认终端输出 `pending=1`（或更多）并自动出现 `[REPLAY] seq=...` 成功转发到本地接收器。

3. [ ] **一键 Replay**：
   - 通过 CLI 执行（或浏览器打开 `http://127.0.0.1:9480` Inspect UI 点击 Replay）：
     ```bash
     tunbay events --admin-url http://127.0.0.1:9480 --admin-token "<TUNBAY_ADMIN_TOKEN>" --subdomain gh-test
     tunbay replay <EVENT_ID> --admin-url http://127.0.0.1:9480 --admin-token "<TUNBAY_ADMIN_TOKEN>"
     ```
   - 确认本地再次收到相同 payload，且 `x-tunbay-replay: true`、`attempt` 递增。

---

### 测试 2：手机流量公网访问 `https://<子域名>.tunbay.net`

使用手机 **蜂窝网络（关闭 Wi-Fi）** 进行真实外网路径验收：

- [ ] **HTTPS 证书与子域名路由**：手机浏览器访问 `https://gh-test.tunbay.net/_health`，显示有效 HTTPS 锁图标（无证书警告），返回 `{"ok":true}`。
- [ ] **请求透传与响应回传**：通过手机访问 `https://gh-test.tunbay.net/hello?from=mobile`，确认本地接收器日志出现来自手机蜂窝 IP 的 `X-Real-IP` / `X-Forwarded-For` 与 `X-Forwarded-Proto: https`，手机收到本地返回内容。
- [ ] **大请求体边界测试**：
  - [ ] 发送约 `400KB` POST 请求体到 `https://gh-test.tunbay.net/big`（低于默认 `512KB`），确认返回正常响应且本地完整接收。
  - [ ] 发送约 `700KB` POST 请求体，确认返回 `413 Payload Too Large`（证明上限生效，防止打爆小盘 VPS）。
- [ ] **断线重连与僵尸子域名接管**：
  - [ ] 终端 A 保持连接后断网/挂起进程模拟僵尸连接，或直接开启终端 B 使用相同 `--subdomain` 与 `--token` 连接。
  - [ ] 确认终端 B 输出 `replaced_zombie=<旧session_id>` 成功接管，终端 A 收到 `Kicked` 退出（带 `--no-exit-on-kick` 除外）。
  - [ ] 使用错误 `--token` 尝试接管同一子域名，确认被拒绝（`unauthorized`）。
- [ ] **WebSocket 兼容性说明（已知现状）**：
  - [ ] *说明*：`tunbay-edge v0.1` 当前仅支持 HTTP Webhook 请求/响应缓冲转发，会剥离 `Connection` / `Upgrade` 头，**暂不支持 WebSocket (`101 Switching Protocols`) 隧道升级**。Caddyfile 已预留 `flush_interval -1` 与长连接透传能力；本项记录为后续版本规划，不阻塞阶段 1 Webhook 验收。

---

### 测试 3：Cursor / Claude Desktop 调用 `tunbay mcp` 检查真实公网事件

先保持本地 SSH 端口转发开启：
```bash
ssh -N -L 9480:127.0.0.1:9480 <USER>@<VPS_HOST>
```

在 Cursor / Claude Desktop MCP 配置中添加（按你的本地二进制路径调整，**不要提交含真实 token 的配置文件**）：
```json
{
  "mcpServers": {
    "tunbay": {
      "command": "tunbay",
      "args": [
        "mcp",
        "--admin-url", "http://127.0.0.1:9480",
        "--admin-token", "<TUNBAY_ADMIN_TOKEN>",
        "--subdomain", "gh-test"
      ]
    }
  }
}
```

- [ ] **列出在线会话**：让 AI 调用 `list_sessions`，确认返回 `gh-test` 及当前 `pending_events`。
- [ ] **查询公网事件**：调用 `list_events`，确认能看到来自 `https://gh-test.tunbay.net` 的真实 GitHub / 手机请求记录。
- [ ] **默认敏感头脱敏检查**：调用 `get_event` 查看某条 GitHub Webhook，确认 `X-Hub-Signature-256`、`Authorization`、`Cookie` 等字段默认显示为 `[REDACTED]`。
- [ ] **生成复现命令**：调用 `build_curl`，确认输出完整可复现的 `curl` 命令（含 `https://gh-test.tunbay.net/...` 地址）。
- [ ] **MCP 触发重放**：调用 `replay_event`（未加 `--read-only` 时），确认本地接收器再次收到该事件。

---

## C. 验收收尾检查

- [ ] 检查 VPS 磁盘与 SQLite 文件大小：`du -sh /var/lib/tunbay /var/lib/caddy /var/log/journal`
- [ ] 确认本地 `git status` 未包含任何真实 `.env`、`Caddyfile`、证书私钥或 VPS IP。
