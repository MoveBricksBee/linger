# Offline endpoint selection checks, including Windows PowerShell's atomic JSON array.
$ErrorActionPreference = 'Stop'
$repairScriptPath = Join-Path $PSScriptRoot 'install-chatgpt-control-launcher.ps1'
$repairErrors = $null
$repairTokens = $null
$repairAst = [Management.Automation.Language.Parser]::ParseFile($repairScriptPath, [ref]$repairTokens, [ref]$repairErrors)
if ($repairErrors.Count) { throw 'Launcher syntax error' }
$repairFunction = $repairAst.Find({param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Get-RepairEndpoint'}, $true)
if (-not $repairFunction) { throw 'Endpoint selection function missing' }
Invoke-Expression $repairFunction.Extent.Text
$Port = 19334
function Invoke-RestMethod {
    param($Uri,$TimeoutSec)
    $global:RepairFixture.calls++
    if ($global:RepairFixture.fail -or ($global:RepairFixture.ipv6 -and $Uri -match '127\.0\.0\.1')) { throw 'Fixture endpoint unavailable' }
    # Match the non-enumerated JSON array returned by Invoke-RestMethod.
    return ,$global:RepairFixture.targets
}
$repairMain = [pscustomobject]@{type='page';url='app://-/index.html';webSocketDebuggerUrl='ws://127.0.0.1:19334/main'}
$repairAvatar = [pscustomobject]@{type='page';url='app://-/index.html?initialRoute=avatar';webSocketDebuggerUrl='ws://127.0.0.1:19334/avatar'}
$repairUtility = [pscustomobject]@{type='other';url='app://-/utility';webSocketDebuggerUrl='ws://127.0.0.1:19334/utility'}
foreach ($repairCase in @('multiple-targets','ipv6','no-main','duplicate-main','offline')) {
    $global:RepairFixture = @{calls=0;fail=($repairCase -eq 'offline');ipv6=($repairCase -eq 'ipv6');targets=@($repairUtility,$repairAvatar,$repairMain)}
    if ($repairCase -eq 'no-main') { $global:RepairFixture.targets = @($repairAvatar,$repairUtility) }
    if ($repairCase -eq 'duplicate-main') { $global:RepairFixture.targets = @($repairMain,$repairMain) }
    $repairEndpoint = Get-RepairEndpoint
    if ($repairCase -in @('multiple-targets','ipv6')) {
        if ($null -eq $repairEndpoint -or $repairEndpoint -is [array] -or
            $repairEndpoint.webSocketDebuggerUrl -ne $repairMain.webSocketDebuggerUrl) { throw "Wrong endpoint: $repairCase" }
        if ($repairCase -eq 'ipv6' -and $global:RepairFixture.calls -ne 2) { throw 'IPv6 fallback was not attempted' }
    } elseif ($null -ne $repairEndpoint) { throw "Unexpected endpoint: $repairCase" }
    Write-Output "PASS: $repairCase"
}

# Exercise real .lnk serialization only in a private temporary directory.
# No registered tasks, account shortcuts or live client processes are touched.
$repairShortcutFunction = $repairAst.Find({param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Install-RepairShortcut'}, $true)
if (-not $repairShortcutFunction) { throw 'Shortcut repair function missing' }
Invoke-Expression $repairShortcutFunction.Extent.Text
$repairFixtureDirectory = Join-Path ([IO.Path]::GetTempPath()) ('linger-shortcut-smoke-' + [Guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($repairFixtureDirectory) | Out-Null
$repairBackupDirectory = Join-Path $repairFixtureDirectory 'backups'
$repairRoot = $repairFixtureDirectory
$repairTaskName = 'Linger.Shortcut.Fixture'
$repairPackage = $null
$repairShell = New-Object -ComObject WScript.Shell
try {
    foreach ($repairCase in @('old-store-entry','custom-arguments','unrelated-entry','missing-entry','managed-entry')) {
        $repairFixturePath = Join-Path $repairFixtureDirectory ($repairCase + '.lnk')
        if ($repairCase -ne 'missing-entry') {
            $repairFixtureLink = $repairShell.CreateShortcut($repairFixturePath)
            $repairFixtureLink.TargetPath = if ($repairCase -eq 'unrelated-entry') { 'C:\fixture\ChatGPT.exe' } else { 'C:\Program Files\WindowsApps\OpenAI.Codex_1.0_x64__fixture\app\ChatGPT.exe' }
            $repairFixtureLink.Arguments = if ($repairCase -eq 'custom-arguments') { '--user-data-dir=C:\custom' } else { '' }
            $repairFixtureLink.Save()
            $repairOriginalHash = (Get-FileHash -LiteralPath $repairFixturePath).Hash
        }
        $repairResult = Install-RepairShortcut $repairFixturePath -ExistingClientOnly
        if ($repairCase -in @('old-store-entry','managed-entry')) {
            if (-not $repairResult -or -not (Test-Path -LiteralPath $repairResult.backup)) { throw "Original shortcut not backed up: $repairCase" }
            if ((Get-FileHash -LiteralPath $repairResult.backup).Hash -ne $repairOriginalHash) { throw 'Backup does not preserve original bytes' }
            $repairUpdated = $repairShell.CreateShortcut($repairFixturePath)
            if ($repairUpdated.TargetPath -notlike '*\schtasks.exe' -or $repairUpdated.Arguments -ne '/Run /TN "Linger.Shortcut.Fixture"') { throw 'Ordinary entry does not use the version-independent launcher' }
            # Reinstall through the managed path. The first backup must survive.
            $repairAgain = Install-RepairShortcut $repairFixturePath
            if ((Get-FileHash -LiteralPath $repairAgain.backup).Hash -ne $repairOriginalHash) { throw 'Repeated installation overwrote the original backup' }
        } elseif ($repairResult) { throw "Custom/missing shortcut was adopted: $repairCase" }
        elseif ($repairCase -eq 'missing-entry') {
            if (Test-Path -LiteralPath $repairFixturePath) { throw 'Created an unwanted ordinary entry' }
        } elseif ((Get-FileHash -LiteralPath $repairFixturePath).Hash -ne $repairOriginalHash) { throw "Custom shortcut changed: $repairCase" }
        Write-Output "PASS: shortcut-$repairCase"
    }
} finally {
    $repairResolvedFixture = [IO.Path]::GetFullPath($repairFixtureDirectory)
    $repairTempRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\'
    if ($repairResolvedFixture.StartsWith($repairTempRoot, [StringComparison]::OrdinalIgnoreCase) -and
        [IO.Path]::GetFileName($repairResolvedFixture) -like 'linger-shortcut-smoke-*') {
        Remove-Item -LiteralPath $repairResolvedFixture -Recurse -Force
    }
}
