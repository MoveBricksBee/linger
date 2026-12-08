# Authentication-only disposable guest. No project mounts or automatic model turn.
$ErrorActionPreference = 'Stop'
$teamPolicy = Get-Content -LiteralPath 'C:\TeamControl\policy.json' -Raw | ConvertFrom-Json
if ($env:USERNAME -ne 'WDAGUtilityAccount' -or $env:COMPUTERNAME -eq $teamPolicy.hostComputerName) { throw 'Guest identity not established.' }
$teamReport = @{ owner=$teamPolicy.owner; purpose='manual-login'; certified=$false; modelPromptsSent=0; status='starting'; guestComputerName=$env:COMPUTERNAME }
$teamReportPath = 'C:\TeamExport\login-state.json'
try {
    foreach ($teamDir in @('C:\TeamLocal\native-home','C:\TeamLocal\user-data','C:\TeamWork\empty')) { New-Item -ItemType Directory -Path $teamDir -Force | Out-Null }
    $env:CODEX_HOME = 'C:\TeamLocal\native-home'
    $env:CODEX_ELECTRON_USER_DATA_PATH = 'C:\TeamLocal\user-data'
    'sandbox_mode = "read-only"', 'approval_policy = "never"', 'web_search = "disabled"' | Set-Content -LiteralPath 'C:\TeamLocal\native-home\config.toml' -Encoding UTF8
    if ((Get-FileHash -LiteralPath 'C:\TeamClient\ChatGPT.exe' -Algorithm SHA256).Hash.ToLowerInvariant() -ne $teamPolicy.clientExecutableSha256) { throw 'Client fingerprint changed.' }
    $teamClient = Start-Process -FilePath 'C:\TeamClient\ChatGPT.exe' -WorkingDirectory 'C:\TeamWork\empty' -ArgumentList @('--remote-debugging-address=127.0.0.1','--remote-debugging-port=9337','--user-data-dir=C:\TeamLocal\user-data') -WindowStyle Normal -PassThru
    $teamReport.status = 'manual_login_window_open'
    $teamReport.guestClientPid = $teamClient.Id
    while (-not $teamClient.HasExited) {
        try {
            $teamPages = Invoke-RestMethod -Uri 'http://127.0.0.1:9337/json/list' -TimeoutSec 1
            $teamReport.dedicatedDesktopEndpointObserved = (@($teamPages | Where-Object { $_.type -eq 'page' -and $_.url -eq 'app://-/index.html' }).Count -eq 1)
        } catch { $teamReport.dedicatedDesktopEndpointObserved = $false }
        $teamReport.updatedAt = (Get-Date).ToString('o')
        $teamReport | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $teamReportPath -Encoding UTF8
        Start-Sleep -Seconds 2
    }
    $teamReport.status = 'client_exited'
} catch { $teamReport.status = 'blocked_or_failed'; $teamReport.error = $_.Exception.Message }
finally { $teamReport | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $teamReportPath -Encoding UTF8 }
