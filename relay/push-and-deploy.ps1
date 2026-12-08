# 从 Windows 把 relay/ 推到服务器并执行 deploy.sh。
#
#   .\relay\push-and-deploy.ps1 -Domain relay.example.com -RemoteHost root@relay.example.com
#   .\relay\push-and-deploy.ps1 -ShowSecret            # 只打印进程启动密钥（不是桌面登录凭证）
#
# 为什么不用 scp：到这台服务器的 SSH 连接会在握手阶段被随机掐断、偶尔还会在握手之后挂死
# （sshd 侧无记录，重试即过，见计划 §8 风险 14）。所以每次调用都跑在带硬超时的后台作业里，
# 掐断或挂死都重试；中继文件打成一个 tar.gz 以 base64 一次送到，把会话次数压到最少。
param(
    [string]$RemoteHost = $env:LINGER_DEPLOY_SSH_TARGET,
    [string]$Domain = $env:LINGER_DEPLOY_DOMAIN,
    [string]$Email = '',
    # 服务器上已有的证书（比如腾讯云免费证书的 Nginx 包）。留空则由 certbot --webroot 签。
    [string]$CertPem = '',
    [string]$CertKey = '',
    # 腾讯云控制台下载的「Nginx」证书包（<域名>_nginx.zip）：本地校验域名 → 上传到
    # /etc/nginx/ssl/<域名>/ → 服务器上校验私钥与证书匹配 → 部署。90 天续期就是重跑这一条。
    [string]$CertZip = '',
    [switch]$ShowSecret,
    [string]$NodeBin = '/usr/local/node/bin/node'
)

$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$AppDir = '/opt/linger-relay'
$Files = 'linger-relay.mjs', 'device-routing.mjs', 'phone-shell.mjs', 'accounts.mjs', 'admin.mjs', 'user-commands.mjs', 'home.mjs', 'home-locales.mjs', 'smtp.mjs', 'linger-relay.service', 'nginx.conf.example', 'deploy.sh'

function Invoke-SshRetry([string]$cmd, [int]$retries = 8, [int]$timeoutSec = 60) {
    for ($i = 1; $i -le $retries; $i++) {
        $job = Start-Job -ScriptBlock {
            param($h, $c)
            $ErrorActionPreference = 'Continue'
            $out = & ssh -o BatchMode=yes -o ConnectTimeout=15 -o ServerAliveInterval=5 -o ServerAliveCountMax=3 $h $c 2>&1 | ForEach-Object { "$_" }
            [pscustomobject]@{ Code = $LASTEXITCODE; Out = ($out -join "`n") }
        } -ArgumentList $RemoteHost, $cmd
        $finished = Wait-Job $job -Timeout $timeoutSec
        if (-not $finished) {
            Stop-Job $job; Remove-Job $job -Force
            Get-CimInstance Win32_Process -Filter "Name='ssh.exe'" |
                Where-Object { $_.CommandLine -like "*$($RemoteHost.Split('@')[-1])*" } |
                ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
            Write-Host "  (ssh 超过 ${timeoutSec}s 没回来，第 $i 次重试)" -ForegroundColor DarkGray
            continue
        }
        $r = Receive-Job $job; Remove-Job $job -Force
        if ($r.Code -eq 255 -and $r.Out -match 'kex_exchange_identification|Connection closed by .* port 22|Connection reset|Connection timed out|Broken pipe') {
            Write-Host "  (ssh 在握手阶段被掐，第 $i 次重试)" -ForegroundColor DarkGray
            Start-Sleep -Milliseconds 900
            continue
        }
        if ($r.Code -ne 0) { throw "远端命令失败 (exit $($r.Code)):`n$($r.Out)" }
        return $r.Out
    }
    throw "ssh 连续 $retries 次都没成功"
}

if (-not $RemoteHost) { throw 'Specify -RemoteHost or set LINGER_DEPLOY_SSH_TARGET.' }
if ($ShowSecret) {
    Write-Host (Invoke-SshRetry "bash $AppDir/deploy.sh --show-secret")
    exit 0
}
if (-not $Domain) { throw 'Specify -Domain or set LINGER_DEPLOY_DOMAIN.' }

# ---- 证书包：解压、校验域名、上传、服务器侧校验私钥匹配 ----
if ($CertZip) {
    if (-not (Test-Path $CertZip)) { throw "证书包不存在：$CertZip" }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $certStage = Join-Path $env:TEMP ("linger-cert-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $certStage | Out-Null
    try {
        $zip = [IO.Compression.ZipFile]::OpenRead($CertZip)
        foreach ($e in $zip.Entries) {
            if ($e.Length -gt 0) { [IO.Compression.ZipFileExtensions]::ExtractToFile($e, (Join-Path $certStage (Split-Path -Leaf $e.FullName)), $true) }
        }
        $zip.Dispose()
        $bundle = Get-ChildItem $certStage -Filter '*_bundle.crt' | Select-Object -First 1
        if (-not $bundle) { $bundle = Get-ChildItem $certStage -Filter '*.crt' | Select-Object -First 1 }
        if (-not $bundle) { $bundle = Get-ChildItem $certStage -Filter '*.pem' | Select-Object -First 1 }
        $keyFile = Get-ChildItem $certStage -Filter '*.key' | Select-Object -First 1
        if (-not $bundle -or -not $keyFile) { throw "证书包里找不到 *_bundle.crt / *.key：$((Get-ChildItem $certStage).Name -join ', ')" }

        # 叶子证书的 CN/SAN 必须是这个域名——别把别的站点的证书装上去。
        $pemText = Get-Content $bundle.FullName -Raw
        $leaf = [regex]::Match($pemText, '-----BEGIN CERTIFICATE-----[\s\S]*?-----END CERTIFICATE-----').Value
        $leafCert = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2 (, [Text.Encoding]::ASCII.GetBytes($leaf))
        $san = ($leafCert.Extensions | Where-Object { $_.Oid.Value -eq '2.5.29.17' } | ForEach-Object { $_.Format($false) }) -join ';'
        if ($leafCert.Subject -notmatch "CN=$([regex]::Escape($Domain))(,|$)" -and $san -notmatch "DNS Name=$([regex]::Escape($Domain))(,|;|$)") {
            throw "证书不是给 $Domain 的：subject=$($leafCert.Subject) SAN=$san"
        }
        if ($leafCert.NotAfter -lt (Get-Date).AddDays(7)) { throw "证书 $($leafCert.NotAfter.ToString('yyyy-MM-dd')) 就到期了，别装这张" }
        Write-Host ">> 证书 OK：$($leafCert.Subject) · 签发 $($leafCert.Issuer.Split(',')[0]) · 有效至 $($leafCert.NotAfter.ToString('yyyy-MM-dd'))"

        $sslDir = "/etc/nginx/ssl/$Domain"
        $remotePem = "$sslDir/$Domain.pem"
        $remoteKey = "$sslDir/$Domain.key"
        $pemB64 = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes(($pemText -replace "`r`n", "`n")))
        $keyB64 = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes(((Get-Content $keyFile.FullName -Raw) -replace "`r`n", "`n")))
        Write-Host ">> 上传证书 → ${RemoteHost}:$sslDir（先落 .new，服务器上校验私钥与证书匹配后再替换）"
        # 不用双引号：PowerShell 转给 ssh.exe 的参数里嵌双引号不可靠。md5 只取十六进制段，比较无需引号。
        $install = "set -e; umask 077; mkdir -p $sslDir; echo $pemB64 | base64 -d > $remotePem.new; echo $keyB64 | base64 -d > $remoteKey.new; " +
                   "c=`$(openssl x509 -in $remotePem.new -pubkey -noout | openssl md5 | awk '{print `$NF}'); k=`$(openssl pkey -in $remoteKey.new -pubout 2>/dev/null | openssl md5 | awk '{print `$NF}'); " +
                   "if [ -z `$c ] || [ `$c != `$k ]; then rm -f $remotePem.new $remoteKey.new; echo KEY_MISMATCH; exit 3; fi; " +
                   "mv -f $remotePem.new $remotePem; mv -f $remoteKey.new $remoteKey; chmod 644 $remotePem; chmod 600 $remoteKey; chown root:root $remotePem $remoteKey; " +
                   "openssl x509 -in $remotePem -noout -subject -enddate | tr -s ' '"
        Write-Host (Invoke-SshRetry $install)
        $CertPem = $remotePem
        $CertKey = $remoteKey
    } finally {
        Remove-Item -Recurse -Force $certStage -ErrorAction SilentlyContinue
    }
}

# ---- 打包：LF 归一化后 tar.gz → base64（≈ 11 KB，一条命令送完）----
$stage = Join-Path $env:TEMP ("linger-relay-push-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $stage | Out-Null
try {
    if (Test-Path -LiteralPath (Join-Path $here 'desktop-version.json') -PathType Leaf) {
        $Files += 'desktop-version.json'
    }
    foreach ($f in $Files) {
        $text = [IO.File]::ReadAllText((Join-Path $here $f)) -replace "`r`n", "`n"
        [IO.File]::WriteAllText((Join-Path $stage $f), $text, (New-Object Text.UTF8Encoding $false))
    }
    & node (Join-Path $here 'build-phone-shell.mjs') (Join-Path $stage 'phone-web')
    if ($LASTEXITCODE -ne 0) { throw 'phone shell build failed' }
    $Files += 'phone-web'
    $tgz = Join-Path $stage 'bundle.tgz'
    # Prefer System32 tar: Git Bash tar treats "C:\..." as a remote host (C:).
    $tarExe = Join-Path $env:WINDIR 'System32\tar.exe'
    if (-not (Test-Path -LiteralPath $tarExe)) { $tarExe = 'tar' }
    & $tarExe -czf $tgz -C $stage @Files
    if ($LASTEXITCODE -ne 0) { throw 'tar 打包失败' }
    # Prefer scp for the tarball: embedding ~30KB base64 in one ssh argv can truncate
    # mid-stream and leave a half-updated /opt/linger-relay (seen with desktop-version.json).
    $remoteTgz = "/tmp/linger-relay-bundle.tgz"
    Write-Host ">> 上传 relay/ → ${RemoteHost}:$AppDir（scp bundle.tgz）"
    scp -o BatchMode=yes -o ConnectTimeout=20 $tgz "${RemoteHost}:$remoteTgz"
    if ($LASTEXITCODE -ne 0) { throw "scp bundle.tgz failed: $LASTEXITCODE" }
    $listing = Invoke-SshRetry "mkdir -p $AppDir && tar xzf $remoteTgz -C $AppDir && rm -f $remoteTgz && ls -l $AppDir | tail -n +2"
    Write-Host ($listing -split "`n" | ForEach-Object { '  ' + $_ }) -Separator "`n"
} finally {
    Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
}

Write-Host ">> 执行 deploy.sh $Domain（签证书可能要一会儿）"
$emailArg = if ($Email) { " '$Email'" } else { '' }
$certEnv = if ($CertPem -and $CertKey) { "CERT_PEM='$CertPem' CERT_KEY='$CertKey' " } else { '' }
Write-Host (Invoke-SshRetry "${certEnv}NODE_BIN=$NodeBin bash $AppDir/deploy.sh '$Domain'$emailArg" 4 300)

Write-Host ">> 从本机验证（证书链必须受信，这里不加 -k）"
$ErrorActionPreference = 'Continue'
$health = & curl.exe -sS --max-time 15 "https://$Domain/_relay/health" 2>&1
Write-Host "  https://$Domain/_relay/health → $health"
try {
    $tcp = New-Object Net.Sockets.TcpClient($Domain, 443)
    $ssl = New-Object Net.Security.SslStream($tcp.GetStream(), $false)
    $ssl.AuthenticateAsClient($Domain)
    $served = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2 $ssl.RemoteCertificate
    Write-Host "  服务端证书：$($served.Subject) · $($served.Issuer.Split(',')[0]) · 有效至 $($served.NotAfter.ToString('yyyy-MM-dd')) · 本机信任链校验通过"
    $ssl.Dispose(); $tcp.Dispose()
} catch {
    Write-Host "  服务端证书校验失败：$($_.Exception.Message)" -ForegroundColor Yellow
}
Write-Host "完成。密钥：.\relay\push-and-deploy.ps1 -ShowSecret（在你自己的终端里看）"
