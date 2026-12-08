# Exercise real Shell properties only on an owned hidden window and temp link.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'chatgpt-window-identity.ps1')
Initialize-ChatgptWindowIdentity
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class LingerIdentityFixture {
    [DllImport("user32.dll",CharSet=CharSet.Unicode)] public static extern IntPtr CreateWindowEx(uint exStyle,string className,string name,uint style,int x,int y,int width,int height,IntPtr parent,IntPtr menu,IntPtr instance,IntPtr parameter);
    [DllImport("user32.dll")] public static extern bool DestroyWindow(IntPtr window);
}
'@
$identityFixtureWindow = [LingerIdentityFixture]::CreateWindowEx(0,'STATIC','Linger identity fixture',0,0,0,1,1,[IntPtr]::Zero,[IntPtr]::Zero,[IntPtr]::Zero,[IntPtr]::Zero)
if ($identityFixtureWindow -eq [IntPtr]::Zero) { throw 'Private window creation failed.' }
$identityFixtureDirectory = Join-Path ([IO.Path]::GetTempPath()) ('linger-window-identity-' + [Guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($identityFixtureDirectory) | Out-Null
try {
    $identityRejected = $false
    try { [Linger.ChatgptWindowIdentity]::SetWindow($identityFixtureWindow, $PID + 1, 'fixture!App') }
    catch { $identityRejected = $true }
    if (-not $identityRejected -or $null -ne [Linger.ChatgptWindowIdentity]::ReadWindow($identityFixtureWindow)) { throw 'Foreign process guard failed.' }
    'PASS: foreign-process-guard'
    [Linger.ChatgptWindowIdentity]::SetWindow($identityFixtureWindow, $PID, 'fixture!App')
    if ([Linger.ChatgptWindowIdentity]::ReadWindow($identityFixtureWindow) -ne 'fixture!App') { throw 'Window identity did not persist.' }
    'PASS: window-property-readback'
    [Linger.ChatgptWindowIdentity]::SetWindow($identityFixtureWindow, $PID, [NullString]::Value)
    if ($null -ne [Linger.ChatgptWindowIdentity]::ReadWindow($identityFixtureWindow)) { throw 'Original inherited identity was not restored.' }
    'PASS: restore-inherited-identity'
    $identityFixturePath = Join-Path $identityFixtureDirectory 'fixture.lnk'
    $identityFixtureShell = New-Object -ComObject WScript.Shell
    $identityFixtureLink = $identityFixtureShell.CreateShortcut($identityFixturePath)
    $identityFixtureLink.TargetPath = Join-Path $env:SystemRoot 'System32\notepad.exe'
    $identityFixtureLink.Save()
    Set-ChatgptShortcutIdentity $identityFixturePath 'fixture!App'
    $identityFixtureExplorer = New-Object -ComObject Shell.Application
    $identityFixtureItem = $identityFixtureExplorer.Namespace($identityFixtureDirectory).ParseName('fixture.lnk')
    if ($identityFixtureItem.ExtendedProperty('System.AppUserModel.ID') -ne 'fixture!App') { throw 'Shortcut identity did not persist.' }
    if ($identityFixtureShell.CreateShortcut($identityFixturePath).TargetPath -notlike '*\notepad.exe') { throw 'Shortcut target was changed.' }
    'PASS: shortcut-identity-preserves-target'
} finally {
    [void][LingerIdentityFixture]::DestroyWindow($identityFixtureWindow)
    $identityResolvedFixture = [IO.Path]::GetFullPath($identityFixtureDirectory)
    $identityTempRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\'
    if ($identityResolvedFixture.StartsWith($identityTempRoot, [StringComparison]::OrdinalIgnoreCase) -and
        [IO.Path]::GetFileName($identityResolvedFixture) -like 'linger-window-identity-*') {
        Remove-Item -LiteralPath $identityResolvedFixture -Recurse -Force
    }
}
