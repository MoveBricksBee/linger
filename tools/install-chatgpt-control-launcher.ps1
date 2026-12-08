param(
    [ValidateRange(1024,65535)][int]$Port = 9334,
    [switch]$CheckOnly,
    [switch]$RunWorker,
    [switch]$RestartClient,
    [ValidateRange(0,60)][int]$DelaySeconds = 0,
    [string]$ReportPath
)
$ErrorActionPreference = 'Stop'
$repairRoot = Split-Path -Parent $PSScriptRoot
if (-not $ReportPath) { $ReportPath = Join-Path $env:LOCALAPPDATA 'Linger\chatgpt-connection-repair.json' }
$ReportPath = [IO.Path]::GetFullPath($ReportPath)
$repairTaskName = "Linger.ChatGPT.Control.$Port"
$repairPowerShell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
$repairLauncher = Join-Path $PSScriptRoot 'start-chatgpt-team-control.ps1'
. (Join-Path $PSScriptRoot 'chatgpt-window-identity.ps1')
function Get-RepairFileHash([string]$Path) {
    $repairFileHasher = [Security.Cryptography.SHA256]::Create()
    try { [BitConverter]::ToString($repairFileHasher.ComputeHash([IO.File]::ReadAllBytes($Path))).Replace('-','') }
    finally { $repairFileHasher.Dispose() }
}
$repairBundleFiles = @('install-chatgpt-control-launcher.ps1','start-chatgpt-team-control.ps1','chatgpt-window-identity.ps1')
$repairBundleHashes = @($repairBundleFiles | ForEach-Object { Get-RepairFileHash (Join-Path $PSScriptRoot $_) })
$repairBundleHasher = [Security.Cryptography.SHA256]::Create()
try { $repairBundleId = [BitConverter]::ToString($repairBundleHasher.ComputeHash([Text.Encoding]::UTF8.GetBytes(($repairBundleHashes -join ':')))).Replace('-','').Substring(0,16) }
finally { $repairBundleHasher.Dispose() }
$repairInstallRoot = Join-Path $env:LOCALAPPDATA 'Linger\desktop-control'
$repairBundleRoot = Join-Path $repairInstallRoot $repairBundleId
$repairWorkerScript = Join-Path $repairBundleRoot 'install-chatgpt-control-launcher.ps1'
$repairBackupDirectory = Join-Path $env:LOCALAPPDATA 'Linger\chatgpt-shortcut-backups'
$repairPrograms = [Environment]::GetFolderPath('Programs')
$repairDesktop = [Environment]::GetFolderPath('Desktop')
$repairShortcutPath = Join-Path $repairPrograms 'ChatGPT.lnk'

function Write-RepairState([string]$Status, [string]$ErrorText = '') {
    $repairStateDirectory = Split-Path -Parent $ReportPath
    [IO.Directory]::CreateDirectory($repairStateDirectory) | Out-Null
    $repairState = [ordered]@{
        status = $Status; port = $Port; workerPid = $PID
        checkedAt = [DateTimeOffset]::Now.ToString('o')
        restartRequested = [bool]$RestartClient; modelPromptsSent = 0
    }
    if ($ErrorText) { $repairState.error = $ErrorText }
    $repairStage = "$ReportPath.pending"
    $repairState | ConvertTo-Json | Set-Content -LiteralPath $repairStage -Encoding UTF8
    Move-Item -LiteralPath $repairStage -Destination $ReportPath -Force
}

function Get-RepairEndpoint {
    foreach ($repairHost in @('127.0.0.1','[::1]')) {
        try {
            # Invoke-RestMethod returns a JSON array as one pipeline object in
            # Windows PowerShell. An outer @() would hide individual targets.
            $repairTargets = Invoke-RestMethod -Uri "http://${repairHost}:$Port/json/list" -TimeoutSec 2
            $repairMain = @($repairTargets | Where-Object { $_.type -eq 'page' -and $_.url -eq 'app://-/index.html' })
            if ($repairMain.Count -eq 1 -and $repairMain[0].webSocketDebuggerUrl) { return $repairMain[0] }
        } catch {}
    }
    return $null
}

function Test-RepairRenderer($Endpoint) {
    if (-not $Endpoint) { throw 'The unique desktop control endpoint was not observed.' }
    $repairSocket = New-Object System.Net.WebSockets.ClientWebSocket
    $repairCancel = New-Object System.Threading.CancellationTokenSource
    try {
        $repairCancel.CancelAfter(15000)
        [void]$repairSocket.ConnectAsync([Uri]$Endpoint.webSocketDebuggerUrl, $repairCancel.Token).GetAwaiter().GetResult()
        $repairRequest = [Text.Encoding]::UTF8.GetBytes('{"id":1,"method":"Runtime.evaluate","params":{"expression":"({ok: true, url: location.href})","returnByValue":true}}')
        [void]$repairSocket.SendAsync([ArraySegment[byte]]::new($repairRequest), [Net.WebSockets.WebSocketMessageType]::Text, $true, $repairCancel.Token).GetAwaiter().GetResult()
        $repairBuffer = New-Object byte[] 65536
        # CDP can send events before the response. Only our matching response
        # proves that the current renderer is reachable.
        do {
            $repairReply = New-Object IO.MemoryStream
            try {
                do {
                    $repairReceived = $repairSocket.ReceiveAsync([ArraySegment[byte]]::new($repairBuffer), $repairCancel.Token).GetAwaiter().GetResult()
                    if ($repairReceived.MessageType -ne [Net.WebSockets.WebSocketMessageType]::Text) { throw 'Unexpected desktop control frame.' }
                    $repairReply.Write($repairBuffer, 0, $repairReceived.Count)
                    if ($repairReply.Length -gt 65536) { throw 'Desktop control response too large.' }
                } while (-not $repairReceived.EndOfMessage)
                $repairValue = [Text.Encoding]::UTF8.GetString($repairReply.ToArray()) | ConvertFrom-Json
            } finally { $repairReply.Dispose() }
        } while ($repairValue.id -ne 1)
        if ($repairValue.error -or $repairValue.result.exceptionDetails -or
            $repairValue.result.result.value.ok -ne $true -or
            $repairValue.result.result.value.url -ne 'app://-/index.html') { throw 'Desktop renderer readback failed.' }
    } finally {
        $repairSocket.Dispose()
        $repairCancel.Dispose()
    }
}

function Get-RepairHealth {
    $repairCurrentPackage = Get-AppxPackage -Name 'OpenAI.Codex' | Select-Object -First 1
    $repairCurrentProcesses = @(Get-CimInstance Win32_Process -Filter "Name = 'ChatGPT.exe'" |
        Where-Object { $_.CommandLine -and $_.CommandLine -notmatch ' --type=' } |
        ForEach-Object {
            [pscustomobject]@{
                pid = $_.ProcessId; executable = $_.ExecutablePath
                debuggingEnabled = [bool]($_.CommandLine -match ('(?:^|\s)--remote-debugging-port=' + $Port + '(?:\s|$)'))
            }
        })
    $repairHealth = [ordered]@{
        checkedAt = [DateTimeOffset]::Now.ToString('o'); port = $Port
        registeredVersion = if ($repairCurrentPackage) { $repairCurrentPackage.Version.ToString() } else { $null }
        runningMainProcesses = $repairCurrentProcesses
        endpointAvailable = $false; rendererVerified = $false; restartRequired = $false
        modelPromptsSent = 0
    }
    try {
        $repairCurrentEndpoint = Get-RepairEndpoint
        $repairHealth.endpointAvailable = [bool]$repairCurrentEndpoint
        Test-RepairRenderer $repairCurrentEndpoint
        $repairHealth.rendererVerified = $true
        $repairHealth.status = 'connected_and_renderer_verified'
    } catch {
        $repairHealth.restartRequired = $repairCurrentProcesses.Count -gt 0
        $repairHealth.status = if ($repairHealth.restartRequired) { 'client_restart_required' } else { 'client_not_connected' }
        $repairHealth.error = $_.Exception.Message
    }
    return $repairHealth
}

function Install-RepairShortcut([string]$ShortcutPath, [switch]$ExistingClientOnly) {
    $repairShell = New-Object -ComObject WScript.Shell
    $repairExists = Test-Path -LiteralPath $ShortcutPath -PathType Leaf
    if ($ExistingClientOnly -and -not $repairExists) { return }
    $repairLink = $repairShell.CreateShortcut($ShortcutPath)
    if ($ExistingClientOnly) {
        # Only adopt the known desktop client entry. Leave unrelated/custom
        # shortcuts alone, including ones with their own profile arguments.
        if ($repairLink.TargetPath -notmatch '\\WindowsApps\\OpenAI\.Codex_[^\\]+\\app\\ChatGPT\.exe$' -or
            -not [string]::IsNullOrWhiteSpace($repairLink.Arguments)) { return }
    }
    $repairBackup = $null
    if ($repairExists) {
        [IO.Directory]::CreateDirectory($repairBackupDirectory) | Out-Null
        $repairHasher = [Security.Cryptography.SHA256]::Create()
        try { $repairHash = [BitConverter]::ToString($repairHasher.ComputeHash([Text.Encoding]::UTF8.GetBytes($ShortcutPath.ToLowerInvariant()))).Replace('-', '').Substring(0, 16) }
        finally { $repairHasher.Dispose() }
        $repairBackup = Join-Path $repairBackupDirectory ($repairHash + '-' + [IO.Path]::GetFileName($ShortcutPath))
        # Keep the original across repeated installations.
        if (-not (Test-Path -LiteralPath $repairBackup -PathType Leaf)) {
            Copy-Item -LiteralPath $ShortcutPath -Destination $repairBackup
        }
    }
    $repairDesiredTarget = Join-Path $env:SystemRoot 'System32\schtasks.exe'
    $repairDesiredArguments = '/Run /TN "' + $repairTaskName + '"'
    $repairDesiredDirectory = if ($repairBundleRoot) { $repairBundleRoot } else { $repairRoot }
    $repairDesiredIcon = if ($repairPackage) { (Join-Path $repairPackage.InstallLocation 'app\ChatGPT.exe') + ',0' } else { $repairLink.IconLocation }
    $repairDesiredIdentity = if ($repairPackage.PackageFamilyName) { $repairPackage.PackageFamilyName + '!App' } else { $null }
    $repairCurrentIdentity = $null
    if ($repairExists -and $repairDesiredIdentity) {
        $repairIdentityShell = New-Object -ComObject Shell.Application
        $repairIdentityItem = $repairIdentityShell.Namespace((Split-Path -Parent $ShortcutPath)).ParseName((Split-Path -Leaf $ShortcutPath))
        $repairCurrentIdentity = $repairIdentityItem.ExtendedProperty('System.AppUserModel.ID')
    }
    if ($repairExists -and $repairLink.TargetPath -ieq $repairDesiredTarget -and
        $repairLink.Arguments -eq $repairDesiredArguments -and $repairLink.WorkingDirectory -ieq $repairDesiredDirectory -and
        $repairLink.IconLocation -ieq $repairDesiredIcon -and $repairCurrentIdentity -eq $repairDesiredIdentity) {
        return [pscustomobject]@{path=$ShortcutPath;backup=$repairBackup;changed=$false}
    }
    $repairLink.TargetPath = $repairDesiredTarget
    $repairLink.Arguments = $repairDesiredArguments
    $repairLink.WorkingDirectory = $repairDesiredDirectory
    $repairLink.IconLocation = $repairDesiredIcon
    $repairLink.Description = 'Start ChatGPT with its local Linger connection.'
    $repairLink.WindowStyle = 7
    $repairLink.Save()
    if ($repairPackage.PackageFamilyName) {
        Set-ChatgptShortcutIdentity $ShortcutPath ($repairPackage.PackageFamilyName + '!App')
    }
    [pscustomobject]@{ path = $ShortcutPath; backup = $repairBackup;changed=$true }
}

function Repair-ClientLaunchEntries([switch]$Consolidate) {
    $script:repairPackage = Get-AppxPackage -Name 'OpenAI.Codex' | Select-Object -First 1
    if (-not $repairPackage) { throw 'Registered desktop package missing; shortcuts were not changed.' }
    $repairEntryShell = New-Object -ComObject WScript.Shell
    foreach ($repairEntryPath in @($repairShortcutPath, (Join-Path $repairDesktop 'ChatGPT.lnk'))) {
        if (-not (Test-Path -LiteralPath $repairEntryPath -PathType Leaf)) {
            Install-RepairShortcut $repairEntryPath
        } else {
            $repairEntry = $repairEntryShell.CreateShortcut($repairEntryPath)
            if ($repairEntry.TargetPath -ieq (Join-Path $env:SystemRoot 'System32\schtasks.exe') -and
                $repairEntry.Arguments -eq ('/Run /TN "' + $repairTaskName + '"')) {
                Install-RepairShortcut $repairEntryPath
            } else {
                Install-RepairShortcut $repairEntryPath -ExistingClientOnly
            }
        }
    }
    if ($Consolidate) {
        $repairOldDesktop = Join-Path $repairDesktop ('ChatGPT{0}Linger{1}{2}{3}.lnk' -f [char]0xff08, [char]0x8fde, [char]0x63a5, [char]0xff09)
        foreach ($repairOldEntryPath in @((Join-Path $repairPrograms 'ChatGPT - Linger.lnk'), $repairOldDesktop)) {
            if (-not (Test-Path -LiteralPath $repairOldEntryPath -PathType Leaf)) { continue }
            $repairOldEntry = $repairEntryShell.CreateShortcut($repairOldEntryPath)
            if ($repairOldEntry.TargetPath -ieq (Join-Path $env:SystemRoot 'System32\schtasks.exe') -and
                $repairOldEntry.Arguments -eq ('/Run /TN "' + $repairTaskName + '"')) {
                [IO.Directory]::CreateDirectory($repairBackupDirectory) | Out-Null
                $repairRetiredPath = Join-Path $repairBackupDirectory (([Guid]::NewGuid().ToString('N')) + '-' + [IO.Path]::GetFileName($repairOldEntryPath))
                Move-Item -LiteralPath $repairOldEntryPath -Destination $repairRetiredPath
                [pscustomobject]@{path=$repairOldEntryPath;retiredTo=$repairRetiredPath;changed=$true}
            }
        }
    }
}

function Watch-ClientLaunchEntries([int]$ClientProcessId) {
    $repairWatched = Get-Process -Id $ClientProcessId -ErrorAction SilentlyContinue
    if (-not $repairWatched) { return }
    try {
        do {
            $repairChanges = @(Repair-ClientLaunchEntries | Where-Object {$_.changed})
            if ($repairChanges.Count) {
                $repairChanges | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath "$ReportPath.shortcuts.json" -Encoding UTF8
            }
            # The client may recreate its ordinary shortcut during startup or
            # updates. Repair that entry while this exact process is alive.
            # Respect an explicit quit; never relaunch it from this watcher.
        } while (-not $repairWatched.WaitForExit(2000))
    } finally { $repairWatched.Dispose() }
}

if ($RunWorker) {
    try {
        Write-RepairState 'worker_started'
        if ($DelaySeconds) { Start-Sleep -Seconds $DelaySeconds }
        $repairMain = Get-RepairEndpoint
        if (-not $repairMain) {
            if ($RestartClient) {
                $repairProcesses = @(Get-CimInstance Win32_Process -Filter "Name = 'ChatGPT.exe'" |
                    Where-Object { $_.CommandLine -and $_.CommandLine -notmatch ' --type=' })
                foreach ($repairProcess in $repairProcesses) {
                    Write-RepairState 'normal_client_close_requested'
                    # No /F and no /T: request normal closure of the identified
                    # main client only. Never force termination or kill agents.
                    & (Join-Path $env:SystemRoot 'System32\taskkill.exe') /PID $repairProcess.ProcessId 2>&1 |
                        Out-File -LiteralPath "$ReportPath.close.log" -Append -Encoding UTF8
                    if ($LASTEXITCODE -ne 0) { throw 'Normal client close failed. Exit the client yourself; no forced termination was attempted.' }
                }
            }
            Write-RepairState 'waiting_for_client_exit'
            & $repairLauncher -Port $Port -WaitForExit -WaitTimeoutSeconds 3600 |
                Out-File -LiteralPath "$ReportPath.launch.log" -Encoding UTF8
            $repairMain = Get-RepairEndpoint
        }
        if (-not $repairMain) { throw 'The unique desktop control endpoint was not observed.' }
        # Verify an actual renderer round trip, not just an open TCP listener.
        Test-RepairRenderer $repairMain
        Sync-ChatgptWindowIdentity | ConvertTo-Json -Depth 5 |
            Set-Content -LiteralPath "$ReportPath.identity.json" -Encoding UTF8
        Repair-ClientLaunchEntries -Consolidate | ConvertTo-Json -Depth 4 |
            Set-Content -LiteralPath "$ReportPath.shortcuts.json" -Encoding UTF8
        Write-RepairState 'connected_and_renderer_verified'
        # Keep the independently owned launcher alive for the client lifetime.
        # Closing Codex's tool job cannot cancel this Task Scheduler process.
        $repairLiveProcesses = @(Get-CimInstance Win32_Process -Filter "Name = 'ChatGPT.exe'" |
            Where-Object { $_.CommandLine -and $_.CommandLine -notmatch ' --type=' })
        foreach ($repairLiveProcess in $repairLiveProcesses) {
            Watch-ClientLaunchEntries -ClientProcessId $repairLiveProcess.ProcessId
        }
    } catch {
        Write-RepairState 'failed' $_.Exception.Message
        throw
    }
    return
}

$repairArguments = '-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "' + $repairWorkerScript +
    '" -RunWorker -Port ' + $Port + ' -ReportPath "' + $ReportPath + '"'
if ($RestartClient) { $repairArguments += ' -RestartClient' }
if ($DelaySeconds) { $repairArguments += ' -DelaySeconds ' + $DelaySeconds }
$repairPlan = [ordered]@{ taskName = $repairTaskName; executable = $repairPowerShell; arguments = $repairArguments
    reportPath = $ReportPath; logonType = 'InteractiveToken'; elevated = $false; recurring = $false
    installedBundle=$repairBundleRoot; sourceWorkspaceRequired=$false; shortcutGuard=$true }
if ($CheckOnly) {
    # A saved success report belongs to a previous process. Always probe now.
    $repairPlan.health = Get-RepairHealth
    $repairPlan | ConvertTo-Json -Depth 6
    return
}

[IO.Directory]::CreateDirectory($repairBundleRoot) | Out-Null
for ($repairFileIndex = 0; $repairFileIndex -lt $repairBundleFiles.Count; $repairFileIndex++) {
    $repairBundleSource = Join-Path $PSScriptRoot $repairBundleFiles[$repairFileIndex]
    $repairBundleTarget = Join-Path $repairBundleRoot $repairBundleFiles[$repairFileIndex]
    if ([IO.Path]::GetFullPath($repairBundleSource) -ine [IO.Path]::GetFullPath($repairBundleTarget)) {
        Copy-Item -LiteralPath $repairBundleSource -Destination $repairBundleTarget -Force
    }
    if ((Get-RepairFileHash $repairBundleTarget) -ne $repairBundleHashes[$repairFileIndex]) { throw 'Installed launcher integrity check failed.' }
}

$repairScheduler = New-Object -ComObject Schedule.Service
$repairScheduler.Connect()
$repairTask = $repairScheduler.NewTask(0)
$repairTask.RegistrationInfo.Description = 'Launch the existing ChatGPT account with its local Linger connection, independently of the agent process.'
$repairTask.Principal.UserId = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$repairTask.Principal.LogonType = 3 # Current interactive user; no password stored.
$repairTask.Principal.RunLevel = 0
$repairTask.Settings.Enabled = $true
$repairTask.Settings.Hidden = $true
$repairTask.Settings.DisallowStartIfOnBatteries = $false
$repairTask.Settings.StopIfGoingOnBatteries = $false
$repairTask.Settings.AllowHardTerminate = $false
$repairTask.Settings.ExecutionTimeLimit = 'PT0S'
$repairTask.Settings.MultipleInstances = 2 # Ignore a duplicate shortcut click.
$repairAction = $repairTask.Actions.Create(0)
$repairAction.Path = $repairPowerShell
$repairAction.Arguments = $repairArguments
$repairAction.WorkingDirectory = $repairBundleRoot
$repairRegistered = $repairScheduler.GetFolder('\').RegisterTaskDefinition($repairTaskName, $repairTask, 6, $null, $null, 3)

$repairShortcuts = @(Repair-ClientLaunchEntries -Consolidate)
$repairRunningTask = $repairRegistered.Run($null)
$repairPlan.status = 'independent_worker_dispatched'
$repairPlan.shortcut = $repairShortcutPath
$repairPlan.shortcuts = $repairShortcuts
$repairPlan | ConvertTo-Json
