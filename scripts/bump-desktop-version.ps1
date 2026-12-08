# Bump Linger desktop version in Cargo.toml + tauri.conf.json.
#
#   .\scripts\bump-desktop-version.ps1              # patch +1
#   .\scripts\bump-desktop-version.ps1 -Part minor
#   .\scripts\bump-desktop-version.ps1 -Version 0.4.0
param(
    [ValidateSet('patch', 'minor', 'major')]
    [string]$Part = 'patch',
    [string]$Version = ''
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$cargo = Join-Path $root 'src-tauri\Cargo.toml'
$tauri = Join-Path $root 'src-tauri\tauri.conf.json'

function Get-CargoVersion([string]$Path) {
    $m = Select-String -Path $Path -Pattern '^\s*version\s*=\s*"(\d+\.\d+\.\d+)"' | Select-Object -First 1
    if (-not $m) { throw "no version in $Path" }
    return $m.Matches[0].Groups[1].Value
}

function Step-Semver([string]$Current, [string]$Which) {
    $parts = $Current.Split('.') | ForEach-Object { [int]$_ }
    switch ($Which) {
        'major' { $parts[0]++; $parts[1] = 0; $parts[2] = 0 }
        'minor' { $parts[1]++; $parts[2] = 0 }
        default { $parts[2]++ }
    }
    return '{0}.{1}.{2}' -f $parts[0], $parts[1], $parts[2]
}

function Set-JsonVersion([string]$Path, [string]$NewVersion) {
    $text = [IO.File]::ReadAllText($Path)
    $updated = [regex]::Replace(
        $text,
        '("version"\s*:\s*")\d+\.\d+\.\d+(")',
        "`${1}$NewVersion`${2}",
        1
    )
    if ($updated -eq $text) { throw "tauri.conf.json version not replaced" }
    [IO.File]::WriteAllText($Path, $updated)
}

$old = Get-CargoVersion $cargo
$new = if ($Version) { $Version } else { Step-Semver $old $Part }
if ($new -notmatch '^\d+\.\d+\.\d+$') { throw "bad version: $new" }

if ($old -eq $new) {
    Write-Host ("[bump] already {0}" -f $new)
    Write-Output $new
    exit 0
}

$cargoText = [IO.File]::ReadAllText($cargo)
$cargoText2 = [regex]::Replace($cargoText, '(?m)^(\s*version\s*=\s*")\d+\.\d+\.\d+(")', "`${1}$new`${2}", 1)
if ($cargoText2 -eq $cargoText) { throw "Cargo.toml version not replaced" }
[IO.File]::WriteAllText($cargo, $cargoText2)
Set-JsonVersion $tauri $new

Write-Host ("[bump] {0} -> {1}" -f $old, $new)
Write-Output $new
