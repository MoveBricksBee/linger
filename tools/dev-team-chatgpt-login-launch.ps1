param([Parameter(Mandatory=$true)][string]$BundleManifest, [switch]$CheckOnly, [switch]$InteractiveLogin)
$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion.Major -lt 7) { throw 'PowerShell 7 required.' }
if (-not ('DevTeamCanonicalPath' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;
public static class DevTeamCanonicalPath {
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern SafeFileHandle CreateFileW(string p, uint a, uint s, IntPtr security, uint c, uint f, IntPtr t);
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern uint GetFinalPathNameByHandleW(SafeFileHandle h, StringBuilder p, uint n, uint f);
    public static string Resolve(string path) {
        string full = System.IO.Path.GetFullPath(path);
        if (!full.StartsWith(@"\\?\")) full = @"\\?\" + full;
        using (var h = CreateFileW(full, 0, 7, IntPtr.Zero, 3, 0x02000000, IntPtr.Zero)) {
            if (h.IsInvalid) throw new Win32Exception(Marshal.GetLastWin32Error());
            var text = new StringBuilder(32768);
            uint n = GetFinalPathNameByHandleW(h, text, 32768, 0);
            if (n == 0 || n >= 32768) throw new Win32Exception(Marshal.GetLastWin32Error());
            string value = text.ToString();
            if (value.StartsWith(@"\\?\UNC\")) throw new InvalidOperationException("Local paths required.");
            return value.StartsWith(@"\\?\") ? value.Substring(4) : value;
        }
    }
}
'@
}
$teamBundlePath = [DevTeamCanonicalPath]::Resolve($BundleManifest)
$teamBundle = Get-Content -LiteralPath $teamBundlePath -Raw | ConvertFrom-Json
$teamRoot = [DevTeamCanonicalPath]::Resolve($teamBundle.root)
if ((Split-Path -Parent $teamBundlePath) -ne $teamRoot -or (Split-Path -Leaf $teamRoot) -notlike 'wsb-*' -or $teamBundle.purpose -ne 'manual-login') { throw 'Authentication bundle ownership mismatch.' }
foreach ($teamEntry in $teamBundle.files.PSObject.Properties) {
    $teamFile = [DevTeamCanonicalPath]::Resolve((Join-Path $teamRoot $teamEntry.Name))
    if (-not $teamFile.StartsWith($teamRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -or (Get-FileHash -LiteralPath $teamFile -Algorithm SHA256).Hash.ToLowerInvariant() -ne $teamEntry.Value) { throw 'Bundle member changed or escaped.' }
}
$teamPayload = [DevTeamCanonicalPath]::Resolve($teamBundle.payload)
if ((Split-Path -Parent (Split-Path -Parent $teamPayload)) -ne (Split-Path -Parent $teamRoot)) { throw 'Client copy outside owned evidence tree.' }
if ((Get-FileHash -LiteralPath $teamBundle.payloadManifest -Algorithm SHA256).Hash.ToLowerInvariant() -ne $teamBundle.payloadManifestSha256) { throw 'Client manifest changed.' }
$teamPayloadManifest = Get-Content -LiteralPath $teamBundle.payloadManifest -Raw | ConvertFrom-Json
foreach ($teamEntry in $teamPayloadManifest.PSObject.Properties) {
    $teamFile = [DevTeamCanonicalPath]::Resolve((Join-Path $teamPayload $teamEntry.Name))
    if (-not $teamFile.StartsWith($teamPayload + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -or (Get-FileHash -LiteralPath $teamFile -Algorithm SHA256).Hash.ToLowerInvariant() -ne $teamEntry.Value) { throw 'Frozen client changed.' }
}
[xml]$teamConfig = Get-Content -LiteralPath $teamBundle.config -Raw
if ($teamConfig.Configuration.Networking -ne 'Enable' -or $teamConfig.Configuration.ClipboardRedirection -ne 'Disable' -or $teamConfig.Configuration.ProtectedClient -ne 'Enable') { throw 'Authentication isolation settings changed.' }
$teamExpected = @{'C:\TeamClient'=@($teamPayload,'true');'C:\TeamControl'=@((Join-Path $teamRoot 'control'),'true');'C:\TeamTools'=@((Join-Path $teamRoot 'tools'),'true');'C:\TeamExport'=@((Join-Path $teamRoot 'export'),'false')}
$teamSeen = @{}
$teamMappings = @($teamConfig.Configuration.MappedFolders.MappedFolder)
if ($teamMappings.Count -ne 4) { throw 'Authentication guest must not mount a project.' }
foreach ($teamMapping in $teamMappings) {
    $teamDestination = [string]$teamMapping.SandboxFolder
    $teamRow = $teamExpected[$teamDestination]
    if (-not $teamRow -or $teamSeen.ContainsKey($teamDestination) -or [DevTeamCanonicalPath]::Resolve($teamMapping.HostFolder) -ne [DevTeamCanonicalPath]::Resolve($teamRow[0]) -or $teamMapping.ReadOnly -ne $teamRow[1]) { throw 'Authentication mount changed.' }
    $teamSeen[$teamDestination]=$true
}
$teamFeature = Get-WindowsOptionalFeature -Online -FeatureName Containers-DisposableClientVM
$teamState = @{status='checked_not_launched';purpose='manual-login';owner=$teamBundle.owner;featureState=$teamFeature.State.ToString();certified=$false}
if ($CheckOnly) { $teamState | ConvertTo-Json -Compress; return }
if (-not $InteractiveLogin) { throw 'Explicit interactive login mode required.' }
if ($teamFeature.State -ne 'Enabled' -or $teamFeature.RestartNeeded) { throw 'Sandbox not ready; no automatic feature changes or reboot.' }
if (@(Get-Process WindowsSandbox,WindowsSandboxClient,WindowsSandboxRemoteSession,WindowsSandboxServer -ErrorAction SilentlyContinue).Count) { throw 'Existing Sandbox present; no takeover.' }
$teamChild = Start-Process -FilePath (Join-Path $env:SystemRoot 'System32\WindowsSandbox.exe') -ArgumentList @('"'+$teamBundle.config+'"') -WindowStyle Normal -PassThru
@{status='manual_login_launched';owner=$teamBundle.owner;launcherPid=$teamChild.Id;guestReport=(Join-Path $teamRoot 'export\login-state.json');certified=$false} | ConvertTo-Json -Compress
