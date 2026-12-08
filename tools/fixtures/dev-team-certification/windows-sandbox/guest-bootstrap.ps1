# Runs only through the generated WSB LogonCommand in the disposable guest.
$ErrorActionPreference = 'Stop'
$teamPolicy = Get-Content -LiteralPath 'C:\TeamControl\policy.json' -Raw | ConvertFrom-Json
if ($env:USERNAME -ne 'WDAGUtilityAccount' -or $env:COMPUTERNAME -eq $teamPolicy.hostComputerName) {
    throw 'Disposable guest identity not established; no client launch or shutdown.'
}
$teamReport = @{ schemaVersion=1; owner=$teamPolicy.owner; certified=$false; modelPromptsSent=0; sessionsCreated=0; status='starting'; guestComputerName=$env:COMPUTERNAME; guestUser=$env:USERNAME; network='none' }
$teamReportPath = 'C:\TeamExport\guest-result.json'
try {
    foreach ($teamPath in @('C:\TeamWork','C:\TeamLocal\native-home','C:\TeamLocal\user-data')) {
        New-Item -ItemType Directory -Path $teamPath -Force | Out-Null
    }
    # All state and authentication remain in the guest, not the writable export.
    $env:CODEX_HOME = 'C:\TeamLocal\native-home'
    $env:CODEX_ELECTRON_USER_DATA_PATH = 'C:\TeamLocal\user-data'
    'sandbox_mode = "read-only"', 'approval_policy = "never"', 'web_search = "disabled"' |
        Set-Content -LiteralPath 'C:\TeamLocal\native-home\config.toml' -Encoding UTF8
    $teamProbeRaw = & 'C:\TeamTools\node.exe' 'C:\TeamControl\boundary.checks.cjs' | Out-String
    $teamProbeExit = $LASTEXITCODE
    $teamReport.boundary = $teamProbeRaw | ConvertFrom-Json
    if ($teamProbeExit -ne 0 -or -not $teamReport.boundary.passed) { throw 'Guest boundary probe failed.' }
    Copy-Item -LiteralPath 'C:\TeamInput' -Destination 'C:\TeamWork\candidate' -Recurse
    $teamArguments = @('--remote-debugging-address=127.0.0.1','--remote-debugging-port=9337','--user-data-dir=C:\TeamLocal\user-data')
    $teamClient = Start-Process -FilePath 'C:\TeamClient\ChatGPT.exe' -ArgumentList $teamArguments -WorkingDirectory 'C:\TeamWork\candidate' -WindowStyle Hidden -PassThru
    $teamReport.guestClientPid = $teamClient.Id
    $teamReady = $false
    $teamDeadline = (Get-Date).AddSeconds(45)
    while ((Get-Date) -lt $teamDeadline -and -not $teamClient.HasExited) {
        try {
            $teamPages = Invoke-RestMethod -Uri 'http://127.0.0.1:9337/json/list' -TimeoutSec 1
            if (@($teamPages | Where-Object { $_.type -eq 'page' -and $_.url -eq 'app://-/index.html' }).Count -eq 1) {
                $teamReady = $true
                break
            }
        } catch { }
        Start-Sleep -Milliseconds 250
    }
    $teamReport.dedicatedDesktopEndpointObserved = $teamReady
    if (-not $teamReady) { throw 'Guest client did not expose its dedicated endpoint.' }
    $teamVersion = Invoke-RestMethod -Uri 'http://127.0.0.1:9337/json/version' -TimeoutSec 2
    $teamReport.browserVersion = $teamVersion.Browser
    $teamReport.status = 'offline_guest_desktop_observed_not_certified'
} catch {
    $teamReport.status = 'blocked_or_failed'
    $teamReport.error = $_.Exception.Message
} finally {
    # The host does not accept this guest-writable report as model/quality proof.
    $teamReport | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $teamReportPath -Encoding UTF8
    # Only the checked disposable guest can reach this point. Shutting down the
    # guest drains its process tree; the host launcher must still confirm exit.
    & "$env:SystemRoot\System32\shutdown.exe" /s /t 0
}
