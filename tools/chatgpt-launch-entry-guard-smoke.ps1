# Real .lnk files in a private fixture. No real apps, tasks or user entries.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'chatgpt-window-identity.ps1')
$guardTokens=$null; $guardErrors=$null
$guardAst=[Management.Automation.Language.Parser]::ParseFile((Join-Path $PSScriptRoot 'install-chatgpt-control-launcher.ps1'),[ref]$guardTokens,[ref]$guardErrors)
if($guardErrors.Count){throw 'Installer syntax error'}
foreach($guardFunctionName in @('Install-RepairShortcut','Repair-ClientLaunchEntries','Watch-ClientLaunchEntries')){
    $guardFunction=$guardAst.Find({param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $guardFunctionName},$true)
    if(-not $guardFunction){throw "Missing guard function: $guardFunctionName"}
    Invoke-Expression $guardFunction.Extent.Text
}
$guardRoot=Join-Path ([IO.Path]::GetTempPath()) ('linger-entry-guard-'+[Guid]::NewGuid().ToString('N'))
$repairPrograms=Join-Path $guardRoot 'programs'
$repairDesktop=Join-Path $guardRoot 'desktop'
$repairBackupDirectory=Join-Path $guardRoot 'backups'
$repairBundleRoot=Join-Path $guardRoot 'installed'
$repairRoot=$guardRoot
$repairShortcutPath=Join-Path $repairPrograms 'ChatGPT.lnk'
$repairTaskName='Linger.Fixture.Control'
$ReportPath=Join-Path $guardRoot 'guard-state.json'
foreach($guardDirectory in @($repairPrograms,$repairDesktop,$repairBundleRoot)){[IO.Directory]::CreateDirectory($guardDirectory)|Out-Null}
$global:GuardFixtureVersion='26.1027.3384.0'
function Get-AppxPackage {
    [pscustomobject]@{InstallLocation=('C:\Program Files\WindowsApps\OpenAI.Codex_'+$global:GuardFixtureVersion+'_x64__fixture');
        PackageFamilyName='OpenAI.Codex_fixture';Version=[version]$global:GuardFixtureVersion}
}
$guardShell=New-Object -ComObject WScript.Shell
function Assert-Guard($Value,$Message){if(-not $Value){throw $Message}}
function Set-OriginalGuardEntry([string]$Arguments=''){
    $guardLink=$guardShell.CreateShortcut($repairShortcutPath)
    $guardLink.TargetPath=Join-Path (Get-AppxPackage).InstallLocation 'app\ChatGPT.exe'
    $guardLink.Arguments=$Arguments
    $guardLink.Save()
    Set-ChatgptShortcutIdentity $repairShortcutPath 'com.openai.codex'
}
function Assert-ManagedGuardEntry {
    $guardLink=$guardShell.CreateShortcut($repairShortcutPath)
    Assert-Guard ($guardLink.TargetPath -like '*\schtasks.exe') 'Normal entry bypasses the managed launcher'
    Assert-Guard ($guardLink.Arguments -eq '/Run /TN "Linger.Fixture.Control"') 'Wrong launch task'
    Assert-Guard ($guardLink.WorkingDirectory -eq $repairBundleRoot) 'Entry still depends on the source workspace'
}
try {
    $guardCreated=@(Repair-ClientLaunchEntries)
    Assert-Guard ($guardCreated.Count -eq 2) 'Expected one menu entry and one desktop entry'
    Assert-ManagedGuardEntry
    'PASS: single-managed-entry-per-location'
    $guardInitialHash=(Get-FileHash -LiteralPath $repairShortcutPath).Hash
    Assert-Guard (@(Repair-ClientLaunchEntries | Where-Object {$_.changed}).Count -eq 0) 'Stable guard rewrites correct entries'
    Assert-Guard ((Get-FileHash -LiteralPath $repairShortcutPath).Hash -eq $guardInitialHash) 'Stable guard changed link bytes'
    'PASS: idempotent-guard'
    Set-OriginalGuardEntry
    $guardRepaired=@(Repair-ClientLaunchEntries | Where-Object {$_.changed})
    Assert-Guard ($guardRepaired.Count -eq 1) 'Client-recreated ordinary entry was not repaired'
    Assert-ManagedGuardEntry
    'PASS: client-recreated-shortcut-repaired'
    Set-OriginalGuardEntry '--user-data-dir=C:\custom'
    $guardCustomHash=(Get-FileHash -LiteralPath $repairShortcutPath).Hash
    [void]@(Repair-ClientLaunchEntries)
    Assert-Guard ((Get-FileHash -LiteralPath $repairShortcutPath).Hash -eq $guardCustomHash) 'Custom profile was overwritten'
    'PASS: custom-profile-preserved'
    Set-OriginalGuardEntry
    [void]@(Repair-ClientLaunchEntries)
    $global:GuardFixtureVersion='26.1030.1.0'
    [void]@(Repair-ClientLaunchEntries)
    Assert-Guard ($guardShell.CreateShortcut($repairShortcutPath).IconLocation -like '*26.1030.1.0*') 'Updated registered version was not discovered'
    Assert-ManagedGuardEntry
    'PASS: registered-version-update'
    $guardOldMenu=Join-Path $repairPrograms 'ChatGPT - Linger.lnk'
    $guardOldDesktop=Join-Path $repairDesktop ('ChatGPT{0}Linger{1}{2}{3}.lnk' -f [char]0xff08,[char]0x8fde,[char]0x63a5,[char]0xff09)
    Copy-Item -LiteralPath $repairShortcutPath -Destination $guardOldMenu
    Copy-Item -LiteralPath $repairShortcutPath -Destination $guardOldDesktop
    $guardRetired=@(Repair-ClientLaunchEntries -Consolidate | Where-Object {$_.retiredTo})
    Assert-Guard ($guardRetired.Count -eq 2) 'Redundant managed aliases were not consolidated'
    foreach($guardRetiredEntry in $guardRetired){Assert-Guard (Test-Path -LiteralPath $guardRetiredEntry.retiredTo) 'Retired alias was not backed up'}
    Assert-Guard ((Get-ChildItem -LiteralPath $repairPrograms -Filter '*.lnk').Count -eq 1) 'Menu still has redundant aliases'
    Assert-Guard ((Get-ChildItem -LiteralPath $repairDesktop -Filter '*.lnk').Count -eq 1) 'Desktop still has redundant aliases'
    'PASS: redundant-aliases-backed-up'
    $global:GuardFixtureWaits=0; $global:GuardFixtureDisposed=$false
    $global:GuardFixtureProcess=[pscustomobject]@{}
    $global:GuardFixtureProcess|Add-Member ScriptMethod WaitForExit {
        param($Timeout)
        $global:GuardFixtureWaits++
        if($global:GuardFixtureWaits -eq 1){Set-OriginalGuardEntry; return $false}
        return $true
    }
    $global:GuardFixtureProcess|Add-Member ScriptMethod Dispose {$global:GuardFixtureDisposed=$true}
    function Get-Process {param($Id,$ErrorAction) return $global:GuardFixtureProcess}
    Watch-ClientLaunchEntries -ClientProcessId 123
    Assert-ManagedGuardEntry
    Assert-Guard ($global:GuardFixtureWaits -eq 2 -and $global:GuardFixtureDisposed) 'Watcher does not respect process exit'
    'PASS: watcher-repairs-and-respects-exit'
} finally {
    $guardResolved=[IO.Path]::GetFullPath($guardRoot)
    $guardTempPrefix=[IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\')+'\'
    if($guardResolved.StartsWith($guardTempPrefix,[StringComparison]::OrdinalIgnoreCase) -and [IO.Path]::GetFileName($guardResolved) -like 'linger-entry-guard-*'){
        Remove-Item -LiteralPath $guardResolved -Recurse -Force
    }
}
