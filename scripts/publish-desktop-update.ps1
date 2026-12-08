# Publish a Linger desktop release to the configured deployment.
#
#   .\scripts\publish-desktop-update.ps1 -Version 0.3.2 -Notes "fix update download"
#   .\scripts\publish-desktop-update.ps1 -Version 0.3.1 -SkipUpload
param(
    [Parameter(Mandatory = $true)][string]$Version,
    [string]$Notes = "",
    [string]$Domain = $env:LINGER_DEPLOY_DOMAIN,
    [string]$RemoteHost = $env:LINGER_DEPLOY_SSH_TARGET,
    [string]$SetupExe = '',
    [string]$CertPem = '',
    [string]$CertKey = '',
    [switch]$SkipUpload,
    [switch]$SkipDeploy
)

$ErrorActionPreference = 'Stop'
if (-not $Domain) { throw 'Specify -Domain or set LINGER_DEPLOY_DOMAIN.' }
if ((-not $SkipUpload -or -not $SkipDeploy) -and -not $RemoteHost) {
    throw 'Specify -RemoteHost or set LINGER_DEPLOY_SSH_TARGET.'
}
$root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$relayDir = Join-Path $root 'relay'
$releaseDir = Join-Path $root 'release'
$versionFile = Join-Path $relayDir 'desktop-version.json'

if (-not $SetupExe) {
    $SetupExe = Join-Path $releaseDir ("linger_{0}_x64-setup.exe" -f $Version)
}

$releaseNotes = if ($Notes) { $Notes } else { "Linger $Version" }
$downloadUrl = "https://{0}/desktop/releases/linger_{1}_x64-setup.exe" -f $Domain, $Version
$payload = [ordered]@{
    version = $Version
    release_notes = $releaseNotes
    files = @(
        [ordered]@{
            type = 'windows'
            download_url = $downloadUrl
        }
    )
}
$json = ($payload | ConvertTo-Json -Depth 5) + "`n"
if (-not $SkipUpload) {
    if (-not (Test-Path -LiteralPath $SetupExe)) {
        throw ("installer missing: {0} (use -SkipUpload to publish JSON only)" -f $SetupExe)
    }
    $remoteDir = '/var/www/linger-desktop/releases'
    $remoteName = "linger_{0}_x64-setup.exe" -f $Version
    Write-Host ("[publish] mkdir {0} on {1}" -f $remoteDir, $RemoteHost)
    ssh -o BatchMode=yes -o ConnectTimeout=20 $RemoteHost ("mkdir -p {0}" -f $remoteDir)
    if ($LASTEXITCODE -ne 0) { throw ("ssh mkdir failed: {0}" -f $LASTEXITCODE) }
    $remoteTarget = "{0}:{1}/{2}" -f $RemoteHost, $remoteDir, $remoteName
    Write-Host ("[publish] scp {0} -> {1}" -f $SetupExe, $remoteTarget)
    scp -o BatchMode=yes -o ConnectTimeout=20 $SetupExe $remoteTarget
    if ($LASTEXITCODE -ne 0) { throw ("scp failed: {0}" -f $LASTEXITCODE) }
}

[System.IO.File]::WriteAllText($versionFile, $json, [System.Text.UTF8Encoding]::new($false))
Write-Host ("[publish] wrote {0}" -f $versionFile)

if (-not $SkipDeploy) {
    Write-Host ("[publish] push-and-deploy {0}" -f $Domain)
    $deployArgs = @{
        Domain = $Domain
        RemoteHost = $RemoteHost
    }
    if ($CertPem) { $deployArgs.CertPem = $CertPem }
    if ($CertKey) { $deployArgs.CertKey = $CertKey }
    & (Join-Path $relayDir 'push-and-deploy.ps1') @deployArgs
}

if ($SkipDeploy -and $SkipUpload) { return }

$checkUrl = "https://{0}/desktop/version.json" -f $Domain
Write-Host ("[publish] check: {0}" -f $checkUrl)
try {
    $resp = Invoke-RestMethod -Uri $checkUrl -TimeoutSec 30
    Write-Host ("[publish] live version = {0}" -f $resp.version)
} catch {
    Write-Host ("[publish] version.json not reachable yet: {0}" -f $_) -ForegroundColor Yellow
}
