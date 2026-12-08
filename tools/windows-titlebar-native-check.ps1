# Build and exercise only the isolated example. The live Linger stays running.
param([int]$Port = 9348)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$output = Join-Path $root '.linger-recon/windows-titlebar'
$example = Join-Path $root 'src-tauri/target/debug/examples/windows_chrome_check.exe'
$fixture = Join-Path $output 'native-fixture.js'
Push-Location $root
$checkProcess = $null
$previousArguments = $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS
try {
    node tools/windows-titlebar-smoke.cjs --native-fixture
    if ($LASTEXITCODE -ne 0) { throw 'Native fixture generation failed' }
    cargo build --locked --manifest-path src-tauri/Cargo.toml --example windows_chrome_check
    if ($LASTEXITCODE -ne 0) { throw 'Native example build failed' }
    # Tauri's build hook embeds a manifest into its main binary, not examples.
    # Wry also needs Common Controls v6 in this standalone test executable.
    $manifestTool = Get-ChildItem -Path 'C:/Program Files (x86)/Windows Kits/10/bin/*/x64/mt.exe' |
        Sort-Object FullName -Descending | Select-Object -First 1
    if ($null -eq $manifestTool) { throw 'Windows SDK mt.exe is required for the isolated example' }
    & $manifestTool.FullName -nologo -manifest (Join-Path $root 'src-tauri/examples/windows_chrome_check.exe.manifest') "-outputresource:$example;#1"
    if ($LASTEXITCODE -ne 0) { throw 'Embedding native check manifest failed' }
    $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--remote-debugging-port=$Port"
    $checkProcess = Start-Process -FilePath $example -ArgumentList ('"' + $fixture + '"') -WindowStyle Hidden -PassThru `
        -RedirectStandardError (Join-Path $output 'native-stderr.log') `
        -RedirectStandardOutput (Join-Path $output 'native-stdout.log')
    $ready = $false
    for ($attempt = 0; $attempt -lt 40; $attempt++) {
        if ($checkProcess.HasExited) { throw "Native example exited: $($checkProcess.ExitCode)" }
        try {
            $null = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/json/version" -TimeoutSec 1
            $ready = $true
            break
        } catch { Start-Sleep -Milliseconds 250 }
    }
    if (-not $ready) { throw 'Native example debugging endpoint did not start' }
    node tools/windows-titlebar-native-check.cjs $checkProcess.Id $Port
    if ($LASTEXITCODE -ne 0) { throw 'Native titlebar checks failed' }
} finally {
    if ($null -ne $checkProcess -and -not $checkProcess.HasExited) {
        Stop-Process -Id $checkProcess.Id
    }
    $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = $previousArguments
    Pop-Location
}
