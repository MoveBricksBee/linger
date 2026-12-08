# Drop compiler caches after a successful pack.
# Keeps src-tauri/target/release/linger.exe (+ .pdb/.d) and the installers in release/.
param(
    [Parameter(Mandatory = $true)][string]$Root
)

$ErrorActionPreference = 'Continue'

function Remove-PackCache([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return }
    try {
        Remove-Item -LiteralPath $Path -Recurse -Force -ErrorAction Stop
        Write-Host "[clean-pack] removed $Path"
    } catch {
        Write-Host "[clean-pack] skipped $Path : $($_.Exception.Message)"
    }
}

function Test-StaleLingerBinary([string]$Name) {
    return $Name -like 'linger.exe.*' -or
        $Name -like 'linger.pdb.*' -or
        $Name -like 'linger.prev-*' -or
        $Name -like 'linger.bak-*' -or
        $Name -like 'linger.next*'
}

$target = Join-Path $Root 'src-tauri\target'
Remove-PackCache (Join-Path $target 'debug')
Remove-PackCache (Join-Path $Root 'node_modules')

if (Test-Path -LiteralPath $target) {
    Get-ChildItem -LiteralPath $target -Force -Directory | ForEach-Object {
        if ($_.Name -eq 'release' -or $_.Name -eq 'debug') { return }
        $hasProfile = (Test-Path -LiteralPath (Join-Path $_.FullName 'debug')) -or
            (Test-Path -LiteralPath (Join-Path $_.FullName 'release'))
        if ($hasProfile) { Remove-PackCache $_.FullName }
    }
}

$release = Join-Path $target 'release'
foreach ($dir in @(
        'deps', 'build', 'bundle', 'incremental', 'examples',
        'nsis', 'resources', 'wix', '.fingerprint'
    )) {
    Remove-PackCache (Join-Path $release $dir)
}

if (Test-Path -LiteralPath $release) {
    Get-ChildItem -LiteralPath $release -Force -File | ForEach-Object {
        if (Test-StaleLingerBinary $_.Name) { Remove-PackCache $_.FullName }
    }
}

Write-Host "[clean-pack] kept $(Join-Path $release 'linger.exe') and $Root\release"
