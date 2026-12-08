param(
    [string]$ProfileDirectory = (Join-Path $env:LOCALAPPDATA 'LingerDevTeam\claude-auth')
)

# User-operated login only. No model task is submitted by this helper.
$ErrorActionPreference = 'Stop'
$teamTarget = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'fixtures\dev-team-certification\target.json') -Raw | ConvertFrom-Json
$teamClaude = (Get-Command claude -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
$teamVersion = (& $teamClaude --version | Out-String).Trim().Split(' ')[0]
if ($teamVersion -ne $teamTarget.client.observedLocalVersion) {
    throw 'Claude version changed; update and revalidate the certification profile first.'
}
$teamProfile = [IO.Path]::GetFullPath($ProfileDirectory)
$teamWorkspace = Join-Path $teamProfile 'login-workspace'
New-Item -ItemType Directory -Force -Path $teamWorkspace | Out-Null
$teamNames = @('CLAUDE_CONFIG_DIR', 'DISABLE_AUTOUPDATER', 'CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC')
$teamNames += @(Get-ChildItem Env: | Where-Object { $_.Name -match '^(ANTHROPIC_|CLAUDE_CODE_OAUTH_|CLAUDE_CODE_USE_)' } | Select-Object -ExpandProperty Name)
$teamNames = @($teamNames | Select-Object -Unique)
$teamSaved = @{}
foreach ($teamName in $teamNames) {
    $teamSaved[$teamName] = [Environment]::GetEnvironmentVariable($teamName, 'Process')
}
$teamLocationPushed = $false
try {
    foreach ($teamName in $teamNames) { [Environment]::SetEnvironmentVariable($teamName, $null, 'Process') }
    [Environment]::SetEnvironmentVariable('CLAUDE_CONFIG_DIR', $teamProfile, 'Process')
    [Environment]::SetEnvironmentVariable('DISABLE_AUTOUPDATER', '1', 'Process')
    [Environment]::SetEnvironmentVariable('CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC', '1', 'Process')
    Push-Location -LiteralPath $teamWorkspace
    $teamLocationPushed = $true
    Write-Host 'Complete Claude login in the authorization page. This does not start a model task.'
    & $teamClaude auth login
    if ($LASTEXITCODE -ne 0) { throw 'Claude login did not complete.' }
    $teamAuthRaw = & $teamClaude auth status 2>$null | Out-String
    $teamAuth = $teamAuthRaw | ConvertFrom-Json
    [pscustomobject]@{ ProfileDirectory = $teamProfile; LoggedIn = $teamAuth.loggedIn; AuthMethod = $teamAuth.authMethod }
    if (-not $teamAuth.loggedIn) { throw 'The dedicated profile is not logged in.' }
}
finally {
    if ($teamLocationPushed) { Pop-Location }
    foreach ($teamName in $teamNames) { [Environment]::SetEnvironmentVariable($teamName, $teamSaved[$teamName], 'Process') }
}
