# Linger 远程中继

让手机在局域网之外也能接到桌面 Linger：桌面**主动出站**长轮询这个中继，手机连中继。
桌面通过出站连接接入中继，手机通过 HTTPS 访问。

```
手机 ──HTTPS──▶ nginx(443) ──▶ linger-relay.mjs(127.0.0.1:7803) ◀──HTTPS 长轮询── 桌面 Linger
```

## 文件

| 文件 | 作用 |
|---|---|
| `linger-relay.mjs` | 中继本体，Node ≥ 18，零依赖 |
| `accounts.mjs` | 邮箱注册、登录、找回；账号库默认 `/var/lib/linger-relay/accounts.json` |
| `admin.mjs` | 注册用户后台 `/_admin/`。初始口令是 `LINGER_ADMIN_SECRET`，用户名默认 `admin`。改密后以 `admin.json` 为准 |
| `user-commands.mjs` | 按账号存的快捷指令。和账号库分开，正文不进后台名单 |
| `smtp.mjs` | 唯一发信实现。只读 `LINGER_SMTP_*` |
| `linger-relay.test.mjs` | `node --test relay/linger-relay.test.mjs` |
| `linger-relay.service` | systemd 单元（专用用户 `linger`，`EnvironmentFile=/etc/linger-relay.env`） |
| `nginx.conf.example` | nginx `server` 块模板；`access_log off`、不缓冲、`/_account/` 64k、`/_relay/` 32m |
| `deploy.sh` | **服务器上**以 root 跑一次的幂等部署脚本 |
| `push-and-deploy.ps1` | **Windows 上**一键：上传以上文件并执行 `deploy.sh` |

## 部署（目标：已有 nginx 的 Linux 主机）

前提：域名 A 记录指向服务器；443 对公网开放；本机可以通过 SSH 登录部署主机。PowerShell 脚本接受 `-RemoteHost` 和 `-Domain`，也可以通过本地环境变量 `LINGER_DEPLOY_SSH_TARGET` 和 `LINGER_DEPLOY_DOMAIN` 提供。

```powershell
# 证书来源 A：Let's Encrypt（80 端口必须能被公网访问到 nginx）
.\relay\push-and-deploy.ps1 -Domain relay.example.com -RemoteHost root@relay.example.com [-Email you@example.com]

# 证书来源 B：服务器上已有的证书文件（腾讯云免费证书的 Nginx 包等）
.\relay\push-and-deploy.ps1 -Domain relay.example.com -RemoteHost root@relay.example.com `
    -CertPem /etc/nginx/ssl/relay.example.com/relay.example.com.pem `
    -CertKey /etc/nginx/ssl/relay.example.com/relay.example.com.key
```

`deploy.sh` 做的事（每一步幂等，重跑无副作用）：建 `linger` 系统用户 → 建 `/var/lib/linger-relay`（700，属主 linger）→
首次生成 `RELAY_SECRET` 写入 `/etc/linger-relay.env`（640 root:linger）→ 缺了才追加 `ACCOUNT_FILE`、空的
`LINGER_SMTP_*` 和空的 `LINGER_ADMIN_SECRET`（不覆盖已有密码和管理密钥，不写 `LINGER_EXPOSE_CAPTCHA`）→ 安装并启动 `linger-relay.service` → 拿证书（A：`certbot
certonly --webroot`；B：用给定文件）→ 写 `/etc/nginx/conf.d/linger-relay.conf`（80 跳转 + 443 反代）→
`nginx -t && reload` → `curl https://<域名>/_relay/health`。它不碰同机其它站点。

手工部署等价于：把 `linger-relay.mjs`、`accounts.mjs`、`admin.mjs`、`user-commands.mjs`、`home.mjs`、`home-locales.mjs`、`smtp.mjs`、`linger-relay.service`、`nginx.conf.example`、`deploy.sh`
放到 `/opt/linger-relay/`，`bash /opt/linger-relay/deploy.sh <域名>`。

### 使用已有证书

如果域名无法通过 HTTP-01 验证，可以用 DNS 验证签发证书，再通过 `-CertPem` 和 `-CertKey` 部署。PowerShell 脚本也支持 `-CertZip`，上传前会校验证书域名和有效期。

## 桌面侧配置

独立桌面首版通过本地 MCP 工作。维护托管构建时，可在编译环境设置 `LINGER_PUBLIC_RELAY_URL` 和 `LINGER_MANAGED_LICENSE_BASE`。中继主页的公开地址由部署环境的 `LINGER_RELAY_PUBLIC_ORIGIN` 配置。

- 设置 → 手机同步：用邮箱注册或登录。密码不写入本机设置。一个账号同时只留最后登录的那台桌面在线。
- 手机扫配对页上的远程码，用同一个邮箱登录。同一 Wi-Fi 的局域网二维码不经账号服务。
- 发信没配好时，注册会提示「邮件服务未配置，暂不能注册」。把 `LINGER_SMTP_HOST`、`LINGER_SMTP_USER`、
  `LINGER_SMTP_PASS`、`LINGER_SMTP_FROM` 填进 `/etc/linger-relay.env`，然后 `systemctl restart linger-relay`。

`RELAY_SECRET` 只用来启动进程，不是桌面或手机的登录凭证。

## 注册用户后台

没有默认打开的管理页。在 `/etc/linger-relay.env` 写上 8 到 128 位的 `LINGER_ADMIN_SECRET`，然后 `systemctl restart linger-relay`。浏览器打开 `https://<域名>/_admin/`，用户名是 `admin`（要用别的名字，在第一次启动前设置 `LINGER_ADMIN_USER`），密码就是这串初始口令。

第一次启动会把用户名和口令哈希写到 `/var/lib/linger-relay/admin.json`。之后在页面里修改密码，改的是这个文件。环境变量里的旧口令不再用来登录。口令为空、短于 8 位或长于 128 位，并且还没有 `admin.json` 时，`/_admin` 返回 404。

页面在手机上按卡片排开。每行有停用和删除。有登录设备时可以只下线，账号还能再登录。删除会清掉这个账号和它的登录，不能恢复。「中继在线」是当前桌面这次连续在线了多久。下线、停用，或被一次新的桌面登录顶掉时，马上显示离线；否则要等桌面超过 40 秒没有拉取。「桌面会话」是这个账号最近一次桌面活动的时间。「手机」只计当前还连着中继的手机页面，同一条登录开着多个页面仍是一台；登录过但页面已经关掉的不算。旁边的时间是这些连接里最近一次有活动的时刻。最后一次使用时间记在账号上，桌面离线后还在。停用筛选按账号是否停用，不看它此刻还显不显示在线。接口不返回密码哈希、盐和会话令牌。

「运行」页只读：当前对外桌面版本和说明、安装包链接、注册邮件有没有配上、进程启动了多久、几台桌面在线、手机请求有没有积压。这里不能改版本，也不显示发信密码。

「设置 → 要求激活码」默认关闭，设置独立保存在账号库同目录的 `activation-policy.json`。新版桌面启动后从官方中继的 `GET /_relay/activation-policy` 读取设置，运行时每分钟同步一次。开启后，未激活的设备需要完成 KeyForge 激活才能开始新操作，手机由配对的桌面执行同一策略。断网时使用上次成功读取的设置。首次读取失败时可以在桌面联网重试。发布时先升级中继，再发布支持此设置的桌面版本。

登录态只在中继进程内存里，cookie 保留 30 天；进程重启之后要重新登录。同一 IP 连续 8 次账号或密码错误后，10 分钟内不能再试。改密码时当前密码连续错 8 次同样锁 10 分钟。

## 运维

- 日志：`journalctl -u linger-relay -f`（只有生命周期事件，没有请求行，也不打印验证码）
- 健康：`curl https://<域名>/_relay/health` → `{"ok":true}`。这里看不出有没有桌面在线。
- 进程启动密钥：`.\relay\push-and-deploy.ps1 -ShowSecret`（或服务器上 `bash /opt/linger-relay/deploy.sh --show-secret`）。
  轮换它要删掉 `/etc/linger-relay.env` 再跑 `deploy.sh`。这不会让已经注册的账号失效，也不用填进桌面设置。
- 升级中继：重跑 `push-and-deploy.ps1`（会覆盖 `.mjs` 并 `systemctl restart`）。升级之后，旧的远程二维码（地址里夹着桌面 token）不再能当登录凭证；同一 Wi-Fi 的局域网二维码照旧可用。
- 桌面发版：
  - 版本 JSON：`GET https://<域名>/desktop/version.json`（公开，不依赖桌面在线）
  - `desktop-version.example.json` 展示清单格式。正式清单由发布脚本生成，部署服务只在清单存在时提供版本数据。
  - 官网从版本清单读取下载项。`files[].type` 可填 `windows`、`macos` 或 `linux`，下载地址使用 HTTPS。
  - 安装包静态目录：`/var/www/linger-desktop/releases/` → `https://<域名>/desktop/releases/<file>`
  - 本地一键：`.\scripts\publish-desktop-update.ps1 -Version 0.3.2 -Notes "…"`（写 JSON、上传 setup.exe、再跑 push-and-deploy）
- 卸载：`systemctl disable --now linger-relay; rm -f /etc/systemd/system/linger-relay.service /etc/nginx/conf.d/linger-relay.conf /etc/linger-relay.env; rm -rf /opt/linger-relay /var/lib/linger-relay /var/www/linger-desktop; nginx -t && systemctl reload nginx; certbot delete --cert-name <域名>`

## 边界与已知情况

- 一个中继实例服务多个账号。每个账号同时只留一台桌面在线，手机最多 8 台，并跟着当前这台桌面。
- 限流按公开资源 IP、登录账号的读取、回执查询、消息发送、其它操作分别计数（每类每分钟 120 次）。草稿上报与自动化设置不会消耗提问或新建会话的发送额度；手机每个会话同时只保留一个草稿状态上报，响应后再同步最新状态。
- 证书必须是公信 CA 签发（Let's Encrypt 或腾讯云免费证书都行）；桌面与手机都不接受自签，
  deploy 阶段的临时自签证书只用来验证 443 通路，桌面连它会报 TLS 错误。
- 手机壳（`linger-mobile/mobile-app`）配对页写着「同一 Wi-Fi」，扫远程码时忽略它。
- 手机 token 在 `/api/*` 的查询串里（EventSource 带不了 header），所以 nginx 片段 `access_log off`；
  要日志就自定义 `log_format` 只记 `$uri`。
