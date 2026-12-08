# Build Linger installers and keep only the latest version in release/.
# After the installers are copied, drop compiler caches. The next pack rebuilds
# dependencies from scratch. linger.exe and the new installers stay.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
# Cargo.toml 只在 src-tauri。在仓库根目录跑 cargo tauri 会直接失败。
Set-Location (Join-Path $root 'src-tauri')

cargo tauri build
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

& (Join-Path $PSScriptRoot 'collect-release.ps1') `
    -BundleRoot (Join-Path $root 'src-tauri\target\release\bundle') `
    -ReleaseDir (Join-Path $root 'release')
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

& (Join-Path $PSScriptRoot 'clean-pack-caches.ps1') -Root $root
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
