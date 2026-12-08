param([string]$Executable)
$ErrorActionPreference = 'Stop'
$launcher = Join-Path $PSScriptRoot 'start-linger-independent.ps1'
$parseErrors = $null
$tokens = $null
$ast = [Management.Automation.Language.Parser]::ParseFile($launcher, [ref]$tokens, [ref]$parseErrors)
if ($parseErrors.Count) { throw 'Launcher syntax error.' }
$build = $ast.Find({param($node)
    $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Get-HiddenWorkerHost'
}, $true)
Invoke-Expression $build.Extent.Text
$fixtureDirectory = Join-Path ([IO.Path]::GetTempPath()) ('linger console smoke ' + [Guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($fixtureDirectory) | Out-Null
function Assert-GuiSubsystem([string]$Path) {
    $bytes = [IO.File]::ReadAllBytes($Path)
    $pe = [BitConverter]::ToInt32($bytes, 0x3c)
    if ([BitConverter]::ToUInt16($bytes, $pe + 24 + 68) -ne 2) { throw "Console subsystem: $Path" }
}
try {
    $hostPath = Get-HiddenWorkerHost $fixtureDirectory (Join-Path $PSScriptRoot 'linger-hidden-worker.cs')
    Assert-GuiSubsystem $hostPath
    if ($Executable) { Assert-GuiSubsystem ([IO.Path]::GetFullPath($Executable)) }
    $fixturePath = Join-Path $fixtureDirectory 'worker fixture.ps1'
    $outputPath = Join-Path $fixtureDirectory 'worker result.json'
    @'
param([string]$Output, [string]$Sample)
$ErrorActionPreference = 'Stop'
trap { $_ | Out-String | Set-Content -LiteralPath $Output; exit 9 }
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class ConsoleProbe {
    [DllImport("kernel32.dll")] public static extern IntPtr GetConsoleWindow();
    [DllImport("kernel32.dll")] public static extern uint GetConsoleProcessList([Out] uint[] ids, uint count);
}
"@
@{window=[ConsoleProbe]::GetConsoleWindow().ToInt64();
  processes=[ConsoleProbe]::GetConsoleProcessList((New-Object System.UInt32[] 16),16);
  sample=$Sample} | ConvertTo-Json | Set-Content -LiteralPath $Output -Encoding UTF8
'@ | Set-Content -LiteralPath $fixturePath -Encoding UTF8
    $start = New-Object Diagnostics.ProcessStartInfo
    $start.FileName = $hostPath
    # A spaced argument ending in a backslash exercises Windows argv quoting.
    $start.Arguments = '-NoProfile -NonInteractive -File "' + $fixturePath + '" -Output "' + $outputPath + '" -Sample "space path\\"'
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardError = $true
    $child = [Diagnostics.Process]::Start($start)
    try {
        if (-not $child.WaitForExit(15000)) { $child.Kill(); throw 'Worker did not finish.' }
        if ($child.ExitCode -ne 0) {
            $details = if (Test-Path -LiteralPath $outputPath) { Get-Content -LiteralPath $outputPath -Raw } else { 'No fixture output.' }
            throw "Worker exit code: $($child.ExitCode): $details $($child.StandardError.ReadToEnd())"
        }
    } finally { $child.Dispose() }
    $result = Get-Content -LiteralPath $outputPath -Raw | ConvertFrom-Json
    # Windows PowerShell may report itself in a headless console process list;
    # it must have no console HWND and must not share the launcher's console.
    if ($result.window -ne 0 -or $result.processes -gt 1) { throw "Worker has a console window: $($result | ConvertTo-Json -Compress)" }
    if ($result.sample -cne 'space path\') { throw 'Argument round trip failed.' }
    $start.Arguments = '-NoProfile -NonInteractive -Command "exit 7"'
    $child = [Diagnostics.Process]::Start($start)
    try {
        if (-not $child.WaitForExit(15000)) { $child.Kill(); throw 'Exit propagation timed out.' }
        if ($child.ExitCode -ne 7) { throw 'Worker exit code was not propagated.' }
    } finally { $child.Dispose() }
    Write-Output 'PASS: GUI subsystem, console-free PowerShell, spaced/trailing-slash arguments, exit propagation'
} finally {
    # This exact GUID directory was created by this check; no recursive shell deletion.
    [IO.Directory]::Delete($fixtureDirectory, $true)
}
