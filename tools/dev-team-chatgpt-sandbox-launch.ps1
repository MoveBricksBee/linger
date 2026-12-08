param(
    [Parameter(Mandatory=$true)][string]$BundleManifest,
    [switch]$CheckOnly
)
$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion.Major -lt 7) { throw 'Use pwsh 7+ for complete long-path fingerprint verification.' }
if (-not ('DevTeamCanonicalPath' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;
public static class DevTeamCanonicalPath {
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern SafeFileHandle CreateFileW(string path, uint access, uint share, IntPtr security, uint creation, uint flags, IntPtr template);
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern uint GetFinalPathNameByHandleW(SafeFileHandle handle, StringBuilder path, uint length, uint flags);
    public static string Resolve(string path) {
        string full = System.IO.Path.GetFullPath(path);
        if (!full.StartsWith(@"\\?\")) full = @"\\?\" + full;
        using (var handle = CreateFileW(full, 0, 7, IntPtr.Zero, 3, 0x02000000, IntPtr.Zero)) {
            if (handle.IsInvalid) throw new Win32Exception(Marshal.GetLastWin32Error());
            var text = new StringBuilder(32768);
            uint length = GetFinalPathNameByHandleW(handle, text, 32768, 0);
            if (length == 0 || length >= 32768) throw new Win32Exception(Marshal.GetLastWin32Error());
            string value = text.ToString();
            if (value.StartsWith(@"\\?\UNC\")) throw new InvalidOperationException("Local owned paths required.");
            return value.StartsWith(@"\\?\") ? value.Substring(4) : value;
        }
    }
}
'@
}
$teamBundlePath = [DevTeamCanonicalPath]::Resolve($BundleManifest)
$teamBundle = Get-Content -LiteralPath $teamBundlePath -Raw | ConvertFrom-Json
$teamRoot = [DevTeamCanonicalPath]::Resolve($teamBundle.root)
if ((Split-Path -Parent $teamBundlePath) -ne $teamRoot -or (Split-Path -Leaf $teamRoot) -notlike 'wsb-*') {
    throw 'Unexpected bundle ownership path.'
}
foreach ($teamEntry in $teamBundle.files.PSObject.Properties) {
    $teamFile = [DevTeamCanonicalPath]::Resolve((Join-Path $teamRoot $teamEntry.Name))
    if (-not $teamFile.StartsWith($teamRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) { throw 'Bundle file escaped owned root.' }
    if ((Get-FileHash -LiteralPath $teamFile -Algorithm SHA256).Hash.ToLowerInvariant() -ne $teamEntry.Value) { throw 'Bundle file fingerprint changed.' }
}
[xml]$teamConfig = Get-Content -LiteralPath $teamBundle.config -Raw
if ($teamConfig.Configuration.Networking -ne 'Disable' -or $teamConfig.Configuration.ClipboardRedirection -ne 'Disable') { throw 'Offline/clipboard boundary changed.' }
$teamExpected = @{
    'C:\TeamClient' = @($teamBundle.payload, 'true')
    'C:\TeamInput' = @((Join-Path $teamRoot 'input'), 'true')
    'C:\TeamControl' = @((Join-Path $teamRoot 'control'), 'true')
    'C:\TeamTools' = @((Join-Path $teamRoot 'tools'), 'true')
    'C:\TeamExport' = @((Join-Path $teamRoot 'export'), 'false')
}
$teamMappings = @($teamConfig.Configuration.MappedFolders.MappedFolder)
if ($teamMappings.Count -ne 5) { throw 'Unexpected host mount count.' }
$teamSeen = @{}
foreach ($teamMapping in $teamMappings) {
    $teamDestination = [string]$teamMapping.SandboxFolder
    $teamExpectedRow = $teamExpected[$teamDestination]
    if (-not $teamExpectedRow -or $teamSeen.ContainsKey($teamDestination) -or
        [IO.Path]::GetFullPath($teamMapping.HostFolder) -ne [IO.Path]::GetFullPath($teamExpectedRow[0]) -or
        $teamMapping.ReadOnly -ne $teamExpectedRow[1]) { throw 'Host mount boundary changed.' }
    $teamSeen[$teamDestination] = $true
}
$teamPayload = [DevTeamCanonicalPath]::Resolve($teamBundle.payload)
if ((Split-Path -Parent (Split-Path -Parent $teamPayload)) -ne (Split-Path -Parent $teamRoot)) { throw 'Client copy is outside owned evidence tree.' }
$teamPayloadManifest = Get-Content -LiteralPath $teamBundle.payloadManifest -Raw | ConvertFrom-Json
if ((Get-FileHash -LiteralPath $teamBundle.payloadManifest -Algorithm SHA256).Hash.ToLowerInvariant() -ne $teamBundle.payloadManifestSha256) { throw 'Client manifest fingerprint changed.' }
foreach ($teamEntry in $teamPayloadManifest.PSObject.Properties) {
    $teamFile = [DevTeamCanonicalPath]::Resolve((Join-Path $teamPayload $teamEntry.Name))
    if (-not $teamFile.StartsWith($teamPayload + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) { throw 'Payload member escaped owned root.' }
    if ((Get-FileHash -LiteralPath $teamFile -Algorithm SHA256).Hash.ToLowerInvariant() -ne $teamEntry.Value) { throw 'Frozen client copy changed.' }
}
$teamFeature = Get-WindowsOptionalFeature -Online -FeatureName Containers-DisposableClientVM
$teamActivation = $null
$teamRebootOutstanding = $null
if ($teamBundle.activationEvidence) {
    $teamActivation = Get-Content -LiteralPath $teamBundle.activationEvidence -Raw | ConvertFrom-Json
    if ($teamActivation.Status -ne 'enable_retry_completed' -or $teamActivation.After -ne 'Enabled') { throw 'Feature activation evidence is incomplete.' }
    $teamBootNow = [DateTimeOffset](Get-CimInstance Win32_OperatingSystem).LastBootUpTime
    $teamBootThen = [DateTimeOffset]$teamActivation.BootTimeAfter
    $teamRebootOutstanding = $teamActivation.Result.RestartNeeded -and $teamBootNow -le $teamBootThen
}
$teamState = [pscustomobject]@{ Status='checked_not_launched'; FeatureState=$teamFeature.State.ToString(); Config=$teamBundle.config; Owner=$teamBundle.owner; Certified=$false; ActivationEvidenceAvailable=($null -ne $teamActivation); RequiredHostRebootOutstanding=$teamRebootOutstanding }
if ($CheckOnly) { $teamState | ConvertTo-Json -Compress; return }
if ($teamFeature.State -ne 'Enabled') { throw 'Windows Sandbox is not enabled. This launcher never enables features or reboots the host.' }
if (-not $teamActivation) { throw 'Feature activation evidence is required before launch.' }
if ($teamRebootOutstanding) { throw 'Feature enable requires a host reboot; no Sandbox launch or automatic reboot attempted.' }
$teamExisting = @(Get-Process WindowsSandbox,WindowsSandboxClient,WindowsSandboxRemoteSession -ErrorAction SilentlyContinue)
if ($teamExisting.Count) { throw 'An existing Windows Sandbox is active; no session takeover attempted.' }
$teamSandboxExe = Join-Path $env:SystemRoot 'System32\WindowsSandbox.exe'
if (-not (Test-Path -LiteralPath $teamSandboxExe)) { throw 'Windows Sandbox launcher unavailable after feature check.' }
$teamChild = Start-Process -FilePath $teamSandboxExe -ArgumentList @('"' + $teamBundle.config + '"') -WindowStyle Hidden -PassThru
[pscustomobject]@{ Status='launched_waiting_for_guest'; LauncherPid=$teamChild.Id; Owner=$teamBundle.owner; GuestResult=(Join-Path $teamRoot 'export\guest-result.json'); Certified=$false } | ConvertTo-Json -Compress
# The guest requests its own shutdown. Do not stop any host process by name.
# A matching guest report alone is not proof the VM has drained or passed.
