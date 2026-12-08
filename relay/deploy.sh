#!/bin/bash
# Linger 中继 · 服务器端一键部署（幂等，在服务器上以 root 运行）。
#
#   bash /opt/linger-relay/deploy.sh <域名> [证书邮箱]
#       证书来源二选一：
#       · 默认：certbot --webroot（80 端口必须能被 Let's Encrypt 访问；备案拦截的机器上会失败并给出指引）
#       · 手工：CERT_PEM=/path/x.pem CERT_KEY=/path/x.key bash deploy.sh <域名>
#         （比如腾讯云控制台申请的免费证书，下载 Nginx 格式后放到 /etc/nginx/ssl/<域名>/）
#   bash /opt/linger-relay/deploy.sh --show-secret      # 只打印进程启动密钥（不是桌面登录凭证）
#
# 目标环境：CentOS 7 / 任意 systemd 发行版，已有 nginx 占 80/443、Node ≥ 18。
# 做的事：建 linger 用户 → 写 /etc/linger-relay.env（首次生成进程密钥；缺的账号库和 SMTP 键只追加）→
#         systemd 单元 → 拿证书 → nginx 片段（80 跳转 + 443 反代）→ 健康检查。不动同机其它站点任何一处。
#         缺的 LINGER_ADMIN_SECRET 追加为空。不写 LINGER_EXPOSE_CAPTCHA，也不覆盖已经填过的 SMTP 密码或管理密钥。
set -euo pipefail
export PATH=/usr/local/node/bin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

APP_DIR=/opt/linger-relay
ENV_FILE=/etc/linger-relay.env
UNIT=/etc/systemd/system/linger-relay.service
CONF=/etc/nginx/conf.d/linger-relay.conf
NODE_BIN="${NODE_BIN:-/usr/local/node/bin/node}"
PORT="${PORT:-7803}"
CERT_PEM="${CERT_PEM:-}"
CERT_KEY="${CERT_KEY:-}"

log() { echo "[deploy] $*"; }
die() { echo "[deploy] 错误：$*" >&2; exit 1; }

if [ "${1:-}" = "--show-secret" ]; then
  [ -f "$ENV_FILE" ] || die "还没部署过（$ENV_FILE 不存在）"
  grep '^RELAY_SECRET=' "$ENV_FILE" | cut -d= -f2-
  exit 0
fi

DOMAIN="${1:-}"
EMAIL="${2:-}"
[ -n "$DOMAIN" ] || die "用法：deploy.sh <域名> [证书邮箱]"
[ "$(id -u)" = 0 ] || die "要以 root 运行"

# ---- 0. 前置 ---------------------------------------------------------------
[ -x "$NODE_BIN" ] || die "找不到 node：$NODE_BIN（用 NODE_BIN=/path/to/node 指定）"
"$NODE_BIN" -e 'const v=+process.versions.node.split(".")[0]; if (v<18) { console.error("需要 Node >= 18，当前 "+process.version); process.exit(1) }'
command -v nginx >/dev/null || die "缺 nginx"
[ -f "$APP_DIR/linger-relay.mjs" ] || die "$APP_DIR/linger-relay.mjs 不存在，先把 relay/ 目录传上来"
getent hosts "$DOMAIN" >/dev/null || log "警告：本机解析不到 $DOMAIN，证书签发可能失败（先加 A 记录）"

# Windows 上传来的文件可能带 CRLF。
sed -i 's/\r$//' "$APP_DIR"/*.mjs "$APP_DIR"/*.sh "$APP_DIR"/*.service "$APP_DIR"/*.example 2>/dev/null || true

# ---- 1. 用户与目录 -----------------------------------------------------------
id -u linger >/dev/null 2>&1 || useradd --system --no-create-home --shell /sbin/nologin linger
chown -R root:root "$APP_DIR"
# Windows 上打包过来的文件会带 666：root 要执行的脚本不能让别人可写。
find "$APP_DIR" -type d -exec chmod 755 {} +
find "$APP_DIR" -type f -exec chmod 644 {} +
chmod 755 "$APP_DIR"/deploy.sh
install -d -o linger -g linger -m 700 /var/lib/linger-relay
# 桌面安装包静态目录（nginx alias）；缺文件时 404，不挡中继本身。
install -d -o root -g root -m 755 /var/www/linger-desktop/releases

# ---- 2. 进程密钥（只在首次生成）与账号库 / 发信配置（缺键才追加，不覆盖已有密码）----
if [ ! -f "$ENV_FILE" ]; then
  SECRET="$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')"
  ( umask 077; printf 'RELAY_SECRET=%s\nPORT=%s\nHOST=127.0.0.1\n' "$SECRET" "$PORT" > "$ENV_FILE" )
  log "已生成进程启动密钥 → $ENV_FILE（查看：bash $APP_DIR/deploy.sh --show-secret）"
fi
append_env() {
  local key="$1" value="$2"
  if ! grep -q "^${key}=" "$ENV_FILE"; then
    printf '%s=%s\n' "$key" "$value" >> "$ENV_FILE"
    log "已补上 $key"
  fi
}
append_env ACCOUNT_FILE /var/lib/linger-relay/accounts.json
append_env LINGER_SMTP_HOST ''
append_env LINGER_SMTP_PORT 465
append_env LINGER_SMTP_USER ''
append_env LINGER_SMTP_PASS ''
append_env LINGER_SMTP_FROM ''
append_env LINGER_SMTP_SECURE true
append_env LINGER_ADMIN_SECRET ''
chown root:linger "$ENV_FILE"
chmod 640 "$ENV_FILE"

# ---- 3. systemd -----------------------------------------------------------------
sed "s#__NODE_BIN__#$NODE_BIN#g" "$APP_DIR/linger-relay.service" > "$UNIT"
chmod 644 "$UNIT"
systemctl daemon-reload
systemctl enable linger-relay >/dev/null 2>&1 || true
systemctl restart linger-relay
sleep 1
if ! curl -fsS "http://127.0.0.1:$PORT/_relay/health" >/dev/null; then
  journalctl -u linger-relay -n 30 --no-pager || true
  die "中继进程没起来"
fi
log "中继进程健康：127.0.0.1:$PORT"

# ---- 4. 证书 --------------------------------------------------------------------
render_conf() {
  # $1=cert $2=key；只渲染，调用方负责 nginx -t
  sed "s#__DOMAIN__#$DOMAIN#g; s#__PORT__#$PORT#g; s#__CERT__#$1#g; s#__KEY__#$2#g" \
    "$APP_DIR/nginx.conf.example" > "$CONF"
}

if [ -n "$CERT_PEM" ] || [ -n "$CERT_KEY" ]; then
  [ -f "$CERT_PEM" ] || die "CERT_PEM 不存在：$CERT_PEM"
  [ -f "$CERT_KEY" ] || die "CERT_KEY 不存在：$CERT_KEY"
  log "使用手工提供的证书：$CERT_PEM"
else
  LE_DIR="/etc/letsencrypt/live/$DOMAIN"
  if [ ! -f "$LE_DIR/fullchain.pem" ]; then
    command -v certbot >/dev/null || die "缺 certbot；或改用 CERT_PEM/CERT_KEY 指定现成证书"
    # 先只上一个 80 块（acme 目录 + 其余全 301），拿证书用；443 块等证书到手再渲染。
    mkdir -p /var/www/certbot
    cat > "$CONF" <<EOF
server {
    listen 80;
    listen [::]:80;
    server_name $DOMAIN;
    access_log off;
    location /.well-known/acme-challenge/ { root /var/www/certbot; }
    location / { return 301 https://\$host\$request_uri; }
}
EOF
    nginx -t && systemctl reload nginx
    CERTBOT_ARGS=(certonly --webroot -w /var/www/certbot -d "$DOMAIN" --non-interactive --agree-tos --no-eff-email)
    [ -n "$EMAIL" ] && CERTBOT_ARGS+=(-m "$EMAIL")
    if ! certbot "${CERTBOT_ARGS[@]}"; then
      cat >&2 <<EOF

[deploy] Let's Encrypt 签发失败。中继进程已在跑，只差证书。最常见原因：这台机器的 80 端口被云厂商
[deploy] 按「未备案」拦截（腾讯云会把 http://$DOMAIN 302 到 dnspod.qcloud.com/static/webblock.html），
[deploy] Let's Encrypt 的 HTTP-01 验证到不了 nginx。解决办法（与同机其它站点一致）：
[deploy]   1. 腾讯云控制台 → SSL 证书 → 申请免费证书 → 域名 $DOMAIN → DNS 自动验证 → 签发后下载「Nginx」格式
[deploy]   2. 放到服务器：/etc/nginx/ssl/$DOMAIN/$DOMAIN.pem（bundle.crt 改名）与 /etc/nginx/ssl/$DOMAIN/$DOMAIN.key
[deploy]   3. 重跑：CERT_PEM=/etc/nginx/ssl/$DOMAIN/$DOMAIN.pem CERT_KEY=/etc/nginx/ssl/$DOMAIN/$DOMAIN.key bash $APP_DIR/deploy.sh $DOMAIN
[deploy] 或者用 DNS-01（acme.sh + DNSPod API token）拿 Let's Encrypt 通配符证书，一次解决所有子域。
EOF
      exit 2
    fi
  else
    log "证书已存在（$LE_DIR），跳过签发"
  fi
  CERT_PEM="$LE_DIR/fullchain.pem"
  CERT_KEY="$LE_DIR/privkey.pem"
fi

# ---- 5. nginx：80 跳转 + 443 反代 ----------------------------------------------------
render_conf "$CERT_PEM" "$CERT_KEY"
nginx -t
systemctl reload nginx
log "已写入 $CONF"

# ---- 6. 验证 --------------------------------------------------------------------
sleep 1
# 经本机 443 + SNI 直打（不依赖公网 DNS/边缘），证书链是否受信由后面从外部再验一次。
HEALTH="$(curl -fsSk --resolve "$DOMAIN:443:127.0.0.1" "https://$DOMAIN/_relay/health")" || die "https://$DOMAIN/_relay/health（本机直打）不通"
log "https://$DOMAIN/_relay/health → $HEALTH"
for unit in nginx linger-relay; do
  log "$unit: $(systemctl is-active "$unit")"
done
log "完成。桌面 Linger → 设置 → 其它 → 手机同步 → 远程中继："
log "  中继地址：https://$DOMAIN"
log "  然后用邮箱注册或登录。手机打开同一个地址，用同一个邮箱登录。"
log "  注册要能发信：把 LINGER_SMTP_HOST / USER / PASS / FROM 填进 $ENV_FILE 后 systemctl restart linger-relay"
log "  注册用户后台：把 8 到 128 位的 LINGER_ADMIN_SECRET 填进 $ENV_FILE 后 systemctl restart linger-relay，用用户名 admin 打开 https://$DOMAIN/_admin/，进去后可以改密码"
log "  进程启动密钥不是登录凭证。查看：bash $APP_DIR/deploy.sh --show-secret"
