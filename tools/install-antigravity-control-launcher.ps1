$ErrorActionPreference = 'Stop'

$programs = [Environment]::GetFolderPath('Programs')
$shell = New-Object -ComObject WScript.Shell
$installedShortcut = Join-Path $programs 'Antigravity.lnk'
$executable = Join-Path $env:LOCALAPPDATA 'Programs\antigravity\Antigravity.exe'
if (Test-Path -LiteralPath $installedShortcut -PathType Leaf) {
    $target = $shell.CreateShortcut($installedShortcut).TargetPath
    if ([IO.Path]::GetFileName($target) -ieq 'Antigravity.exe' -and (Test-Path -LiteralPath $target -PathType Leaf)) {
        $executable = $target
    }
}
if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
    throw 'Could not find the installed Antigravity.exe.'
}

$shortcutPath = Join-Path $programs 'Antigravity (Linger).lnk'
$shortcut = $shell.CreateShortcut($shortcutPath)
$shortcut.TargetPath = $executable
$shortcut.WorkingDirectory = Split-Path -Parent $executable
# Electron writes the assigned port to DevToolsActivePort in the existing profile.
$shortcut.Arguments = '--remote-debugging-address=127.0.0.1 --remote-debugging-port=0'
$shortcut.IconLocation = "$executable,0"
$shortcut.Description = 'Start Antigravity with the local desktop connection for Linger'
$shortcut.Save()

Get-Item -LiteralPath $shortcutPath | Select-Object -ExpandProperty FullName
