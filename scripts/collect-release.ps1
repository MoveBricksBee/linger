# Copy freshly built Tauri installers into release/ and keep only the latest version.
param(
    [Parameter(Mandatory = $true)][string]$BundleRoot,
    [Parameter(Mandatory = $true)][string]$ReleaseDir
)

$ErrorActionPreference = 'Stop'
$exts = @('.exe', '.msi', '.dmg', '.appimage')

function Compare-Semver([string]$A, [string]$B) {
    $pa = $A.Split('.') | ForEach-Object { [int]$_ }
    $pb = $B.Split('.') | ForEach-Object { [int]$_ }
    for ($i = 0; $i -lt 3; $i++) {
        if ($pa[$i] -ne $pb[$i]) { return $pa[$i] - $pb[$i] }
    }
    return 0
}

if (-not (Test-Path -LiteralPath $BundleRoot)) {
    Write-Host "[collect-release] bundle dir missing: $BundleRoot"
    exit 0
}

$files = Get-ChildItem -LiteralPath $BundleRoot -Recurse -File -ErrorAction SilentlyContinue |
    Where-Object {
        $exts -contains $_.Extension.ToLowerInvariant() -and $_.Name -notmatch 'uninstall'
    }

if (-not $files) {
    Write-Host "[collect-release] no installer artifacts under $BundleRoot"
    exit 0
}

New-Item -ItemType Directory -Force -Path $ReleaseDir | Out-Null
foreach ($f in $files) {
    Copy-Item -LiteralPath $f.FullName -Destination (Join-Path $ReleaseDir $f.Name) -Force
    Write-Host "[collect-release] copied $($f.Name)"
}

$latest = $null
Get-ChildItem -LiteralPath $ReleaseDir -File -ErrorAction SilentlyContinue | ForEach-Object {
    if ($_.Name -match '(\d+\.\d+\.\d+)') {
        $ver = $Matches[1]
        if (-not $latest -or (Compare-Semver $ver $latest) -gt 0) { $latest = $ver }
    }
}

if ($latest) {
    Get-ChildItem -LiteralPath $ReleaseDir -Force -ErrorAction SilentlyContinue | ForEach-Object {
        if ($_.Name -match '(\d+\.\d+\.\d+)' -and $Matches[1] -ne $latest) {
            Remove-Item -LiteralPath $_.FullName -Recurse -Force
            Write-Host "[collect-release] removed old $($_.Name)"
        }
    }
    Write-Host "[collect-release] kept version $latest in $ReleaseDir"
} else {
    Write-Host "[collect-release] kept current artifacts in $ReleaseDir"
}
