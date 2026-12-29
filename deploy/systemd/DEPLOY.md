# Tunbay 阶段 1 部署指南（日本 VPS 轻量单二进制 + systemd）

> 目标：**不在 VPS 上安装 Docker，不在 VPS 上编译 Rust / Go / xcaddy**。  
> 仅通过 `systemd` 托管两个二进制：
> - `/usr/local/bin/caddy`（含 `caddy-dns/cloudflare` 插件，负责 `tunbay.net` 与 `*.tunbay.net` DNS-01 通配符证书与 HTTPS 反代）
> - `/usr/local/bin/tunbay-edge`（负责 `127.0.0.1:8443` Webhook 入口、`0.0.0.0:9443` TLS 隧道控制面、`127.0.0.1:9480` 管理 API / Inspect UI）
>
> 预计总磁盘占用：< 100MB（含二进制 + SQLite 6h 缓冲 + 100MB journald 上限）。

---

## 0. VPS 前置检查（必须先做）

SSH 登录 VPS 后，依次检查磁盘、内存、CPU 架构与端口占用（**重点检查 `hy2aly.tunbay.net` 是否占用 80/443**）：

```bash
uname -m
df -h
free -h
ss -tulpn | grep -E ':80\b|:443\b|:8443\b|:9443\b|:9480\b' || true
```

- `uname -m` 输出 `x86_64` 对应 `amd64`；输出 `aarch64` 对应 `arm64`。
- 如果 **TCP 443 或 UDP 443** 已被 `hy2aly.tunbay.net`（例如 Hysteria2 通常占 **UDP 443**，Nginx/Caddy 占 **TCP 80/443**）占用：
  - 若仅 **UDP 443** 被 Hysteria2 占用，Caddy 可在全局块添加 `servers { protocols h1 h2 }` 关闭 HTTP/3，避免与 UDP 443 冲突。
  - 若 **TCP 80/443** 已被其他 Web 服务占用，需先决定反向代理复用或调整端口，切勿直接启动 `caddy.service`。

### Cloudflare DNS 检查（保持灰云 DNS only）

在 Cloudflare DNS 面板确认以下记录均为 **DNS only（灰云）**，指向 `<VPS_IP>`：
- `A` `@`（`tunbay.net`）→ `<VPS_IP>`
- `A` `*`（`*.tunbay.net`）→ `<VPS_IP>`
- `A` `relay`（`relay.tunbay.net`）→ `<VPS_IP>`（如未单独配置，也会命中 `*`）

---

## 1. 获取两个 Linux 单二进制（免 VPS 编译）

### 1.1 获取带 Cloudflare DNS 插件的 `caddy`

直接在 VPS 上从 Caddy 官方自定义构建接口下载（**不需要安装 Go 或 xcaddy**）：

```bash
# x86_64 (amd64)
curl -fsSL -o /tmp/caddy \
  "https://caddyserver.com/api/download?os=linux&arch=amd64&p=github.com%2Fcaddy-dns%2Fcloudflare"

# 如果是 aarch64 (arm64)，改用这一行：
# curl -fsSL -o /tmp/caddy \
#   "https://caddyserver.com/api/download?os=linux&arch=arm64&p=github.com%2Fcaddy-dns%2Fcloudflare"

sudo install -m 0755 /tmp/caddy /usr/local/bin/caddy
rm -f /tmp/caddy

# 校验版本与 Cloudflare 插件是否已内置
/usr/local/bin/caddy version
/usr/local/bin/caddy list-modules | grep cloudflare
```

> 若 VPS 下载慢，可在本地下载后 `scp` 到 VPS。

### 1.2 获取 `tunbay-edge` 静态 Linux 单二进制（免本机交叉编译、免 VPS 编译）

仓库已内置 [.github/workflows/release.yml](../../.github/workflows/release.yml)，支持产出全静态 `musl` Linux 二进制（`x86_64-unknown-linux-musl`、`aarch64-unknown-linux-musl`）以及 macOS 双架构二进制（`aarch64-apple-darwin`、`x86_64-apple-darwin`）。

> **SQLite 链接说明**：`crates/tunbay-edge/src/store.rs` 通过 `#[link(name = "sqlite3")]` 直接链接 C 库。CI 流水线会在构建 Linux `musl` 目标时自动拉取官方 SQLite 源码（校验 SHA3-256），用 `musl-gcc` 静态编译 `libsqlite3.a` 并链接进 `tunbay-edge`，因此产出的二进制 **无需 VPS 安装 `libsqlite3-0`**。

#### 方式 A（最省事，推荐）：从 GitHub Release 直接在 VPS 上 `curl` 下载

先在本地打 tag 并推送（触发 Release 流水线）：
```bash
git tag v0.1.0
git push origin v0.1.0
```

流水线完成后，**直接在 VPS 上一条命令拉取并安装**（无需先下载到 Mac 再 `scp`）：

```bash
# 按 VPS 的 uname -m 选择 target：x86_64 或 aarch64
TARGET="$(uname -m)-unknown-linux-musl"
VERSION="v0.1.0"
BASE_URL="https://github.com/tunbay-rs/tunbay/releases/download/${VERSION}"

curl -fsSL -o /tmp/tunbay-edge "${BASE_URL}/tunbay-edge-${TARGET}"
curl -fsSL -o /tmp/SHA256SUMS.txt "${BASE_URL}/SHA256SUMS.txt"

# 校验 SHA256（匹配对应文件行）
(cd /tmp && grep "tunbay-edge-${TARGET}$" SHA256SUMS.txt | sed "s/tunbay-edge-${TARGET}/tunbay-edge/" | sha256sum -c -)

sudo install -m 0755 /tmp/tunbay-edge /usr/local/bin/tunbay-edge
rm -f /tmp/tunbay-edge /tmp/SHA256SUMS.txt
```

也可以直接下载压缩包同时获取 `tunbay` 与 `tunbay-edge`：
```bash
TARGET="$(uname -m)-unknown-linux-musl"
VERSION="v0.1.0"
curl -fsSL "https://github.com/tunbay-rs/tunbay/releases/download/${VERSION}/tunbay-${VERSION}-${TARGET}.tar.gz" \
  | sudo tar -xz -C /usr/local/bin tunbay-edge
```

#### 方式 B：测试阶段通过 `workflow_dispatch` 拉取 Artifact

不想打公开 tag 时，可在 GitHub 仓库 → **Actions** → **Release** → **Run workflow** 手动触发（只上传 Artifacts，不创建 Release）。下载 `dist-<target>` 中的 `tunbay-edge-<target>` 后上传到 VPS：
```bash
scp ./tunbay-edge-x86_64-unknown-linux-musl <USER>@<VPS_HOST>:/tmp/tunbay-edge
ssh <USER>@<VPS_HOST> "sudo install -m 0755 /tmp/tunbay-edge /usr/local/bin/tunbay-edge && rm -f /tmp/tunbay-edge"
```

#### 方式 C（备选）：本机 M 系列 Mac 交叉编译

由于 `store.rs` 直接 `#[link(name = "sqlite3")]`，本机使用 `cargo-zigbuild` 编译 `musl` 目标仍需提前准备对应架构的 `libsqlite3.a`；更推荐直接用上面的 GitHub Actions 流水线（方式 A / B）。

---

## 2. 创建系统用户、目录与 journald 限流

```bash
# 创建无登录权限的专用系统用户
sudo useradd --system --home-dir /var/lib/tunbay --shell /usr/sbin/nologin tunbay || true
sudo useradd --system --home-dir /var/lib/caddy --shell /usr/sbin/nologin caddy || true

# 创建配置、证书与数据目录
sudo mkdir -p /etc/tunbay/tls /var/lib/tunbay /etc/caddy /var/lib/caddy
sudo chown tunbay:tunbay /var/lib/tunbay
sudo chmod 0750 /var/lib/tunbay
sudo chown caddy:caddy /var/lib/caddy
sudo chmod 0750 /var/lib/caddy
sudo chown root:tunbay /etc/tunbay/tls
sudo chmod 0750 /etc/tunbay/tls
```

### 上传并安装部署模板（从本地仓库目录执行）

```bash
scp deploy/systemd/tunbay-edge.service deploy/systemd/caddy.service \
    deploy/systemd/Caddyfile.example deploy/systemd/edge.env.example \
    deploy/systemd/caddy.env.example deploy/systemd/journald-tunbay.conf.example \
    <USER>@<VPS_HOST>:/tmp/
```

在 VPS 上安装配置与服务单元：

```bash
# 1. 限制 journald 磁盘占用（100MB 上限）
sudo mkdir -p /etc/systemd/journald.conf.d
sudo install -m 0644 /tmp/journald-tunbay.conf.example /etc/systemd/journald.conf.d/tunbay.conf
sudo systemctl restart systemd-journald
sudo journalctl --vacuum-size=100M

# 2. 安装 systemd unit 文件
sudo install -m 0644 /tmp/caddy.service /etc/systemd/system/caddy.service
sudo install -m 0644 /tmp/tunbay-edge.service /etc/systemd/system/tunbay-edge.service

# 3. 安装 Caddyfile 与环境变量文件（仅首次安装时复制，避免覆盖线上配置）
sudo install -m 0644 /tmp/Caddyfile.example /etc/caddy/Caddyfile
sudo install -m 0600 -o root -g root /tmp/caddy.env.example /etc/caddy/caddy.env
sudo install -m 0600 -o root -g root /tmp/edge.env.example /etc/tunbay/edge.env

# 清理 /tmp 模板
rm -f /tmp/tunbay-edge.service /tmp/caddy.service /tmp/*.example
```

编辑真实密钥（**严禁提交回 Git 仓库**）：

```bash
# 生成强随机 token（分别填入 edge.env）
openssl rand -hex 24   # TUNBAY_REQUIRED_TOKEN
openssl rand -hex 24   # TUNBAY_ADMIN_TOKEN

sudo nano /etc/caddy/caddy.env   # 填入 Cloudflare DNS API Token（仅授权 tunbay.net DNS:Edit + Zone:Read）
sudo nano /etc/tunbay/edge.env   # 填入上方生成的两个随机 token
```

---

## 3. 启动 Caddy 签发通配符证书，并同步给 `tunbay-edge`（用于 `:9443`）

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now caddy

# 查看证书签发日志（等待出现 certificate obtained successfully）
sudo journalctl -u caddy -n 80 --no-pager
```

Caddy 通过 Cloudflare DNS-01 签发 `*.tunbay.net` 后，证书通常位于 `/var/lib/caddy/.local/share/caddy/certificates/acme-v02.api.letsencrypt.org-directory/wildcard_.tunbay.net/`。查找实际路径并复制到 `/etc/tunbay/tls/`（权限 `640`，属组 `tunbay`）：

```bash
# 先定位实际证书文件
sudo find /var/lib/caddy/.local/share/caddy/certificates -type f | grep -E '\.(crt|key)$'

# 创建最小同步脚本 /usr/local/sbin/tunbay-sync-cert.sh（续期后复用）
sudo tee /usr/local/sbin/tunbay-sync-cert.sh >/dev/null <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
CERT_DIR="$(find /var/lib/caddy/.local/share/caddy/certificates -type d -name 'wildcard_.tunbay.net' | head -n1)"
if [[ -z "${CERT_DIR}" ]]; then
  echo "wildcard_.tunbay.net cert dir not found" >&2
  exit 1
fi
install -o root -g tunbay -m 0644 "${CERT_DIR}/wildcard_.tunbay.net.crt" /etc/tunbay/tls/fullchain.pem
install -o root -g tunbay -m 0640 "${CERT_DIR}/wildcard_.tunbay.net.key" /etc/tunbay/tls/privkey.pem
systemctl reload-or-restart tunbay-edge
EOF
sudo chmod 0750 /usr/local/sbin/tunbay-sync-cert.sh
sudo /usr/local/sbin/tunbay-sync-cert.sh
```

> 可加一条每周 cron（`sudo crontab -e`）：  
> `17 4 * * 1 /usr/local/sbin/tunbay-sync-cert.sh >/dev/null 2>&1`  
> 如希望仅在证书变化时重启 `tunbay-edge`，可在脚本中对比 `sha256sum` 后再执行 `systemctl restart tunbay-edge`。

然后启动 `tunbay-edge`：

```bash
sudo systemctl enable --now tunbay-edge
sudo systemctl status caddy tunbay-edge --no-pager
sudo journalctl -u tunbay-edge -n 50 --no-pager
```

---

## 4. 防火墙放行

- **TCP 80**：Caddy HTTP→HTTPS 跳转
- **TCP 443**：Webhook 公网 HTTPS（`*.tunbay.net`）
- **TCP 9443**：`tunbay connect` TLS 隧道控制面
- **UDP 443**：仅在未与 `hy2aly.tunbay.net` 冲突且需要 HTTP/3 时放行
- **不要放行 TCP 8443 / 9480 / 2019**：均仅监听 `127.0.0.1`

---

## 5. 日常运维、升级与回滚

### 查看实时日志与磁盘占用

```bash
sudo journalctl -u tunbay-edge -f
sudo journalctl -u caddy -f
sudo du -sh /var/lib/tunbay /var/lib/caddy /var/log/journal
df -h
```

### 升级 `tunbay-edge`（保留上一版用于秒级回滚）

```bash
sudo cp -a /usr/local/bin/tunbay-edge /usr/local/bin/tunbay-edge.bak
sudo install -m 0755 /tmp/tunbay-edge /usr/local/bin/tunbay-edge
rm -f /tmp/tunbay-edge
sudo systemctl restart tunbay-edge
sudo journalctl -u tunbay-edge -n 30 --no-pager
```

### 回滚

```bash
sudo mv /usr/local/bin/tunbay-edge.bak /usr/local/bin/tunbay-edge
sudo systemctl restart tunbay-edge
```

### SQLite 体积控制（小盘 VPS）

- `edge.env` 默认已设为 `TUNBAY_RETENTION_SECS=21600`（6 小时）和 `TUNBAY_MAX_BODY_BYTES=524288`（512 KiB）。
- `webhook_events` 每 60 秒自动清理过期记录；如需回收磁盘空页或截断 WAL，可在低峰期执行：
  ```bash
  sudo systemctl stop tunbay-edge
  sudo -u tunbay sqlite3 /var/lib/tunbay/tunbay.db "PRAGMA wal_checkpoint(TRUNCATE); VACUUM;"
  sudo systemctl start tunbay-edge
  ```

---

## 6. 本机 CLI 连接说明（重要已知限制）

当前 `crates/tunbay/src/tls.rs` 尚未内置系统根证书库（`webpki-roots` / `rustls-native-certs`），连接真实 Let's Encrypt 证书的 `relay.tunbay.net:9443` 时，请显式传入系统 CA 文件：

- **macOS**：`--ca-cert /etc/ssl/cert.pem`
- **Linux**：`--ca-cert /etc/ssl/certs/ca-certificates.crt`

示例：
```bash
tunbay connect \
  --relay relay.tunbay.net:9443 \
  --subdomain demo \
  --token "<TUNBAY_REQUIRED_TOKEN>" \
  --target http://127.0.0.1:3000 \
  --ca-cert /etc/ssl/cert.pem
```

访问仅绑定 `127.0.0.1:9480` 的 Admin API / Inspect UI（用于浏览器查看或 `tunbay mcp`）：
```bash
ssh -N -L 9480:127.0.0.1:9480 <USER>@<VPS_HOST>
```
