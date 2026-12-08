param(
    [string]$Executable = (Join-Path $PSScriptRoot '..\src-tauri\target\debug\linger.exe'),
    [switch]$Restart,
    [switch]$Rebuild,
    [int]$DebugPort = 9336,
    [string]$ReportPath = (Join-Path $PSScriptRoot '..\.linger-recon\independent-launch\status.json'),
    [string]$BridgePortFile = $env:LINGER_BRIDGE_PORT_FILE,
    [ValidateRange(1,600)][int]$StartupTimeoutSeconds = 60,
    [switch]$RunWorker,
    [string]$TaskName,
    [string]$CargoPath
)
$ErrorActionPreference = 'Stop'
if (-not $RunWorker) {
    if ($Rebuild -and (-not $Restart -or -not $PSBoundParameters.ContainsKey('Executable'))) {
        throw 'Use -Rebuild with -Restart and the intended -Executable.'
    }
    if ($Rebuild -and -not $PSBoundParameters.ContainsKey('ReportPath')) {
        $ReportPath = Join-Path $PSScriptRoot ("..\.linger-recon\rebuild-restart\{0}\status.json" -f [Guid]::NewGuid().ToString('N'))
    }
    # The scheduler receives absolute paths. Keep all of its target checks
    # within the worker's reporting/registration cleanup, even for a lost drive.
    $Executable = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Executable)
    $ReportPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($ReportPath)
    if ($BridgePortFile) { $BridgePortFile = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($BridgePortFile) }
}

function Assert-LaunchTarget {
    if (-not [IO.File]::Exists($Executable) -or [IO.Path]::GetFileName($Executable) -ine 'linger.exe') {
        throw 'Select an existing linger.exe.'
    }
    if ($DebugPort -lt 1024 -or $DebugPort -gt 65535) { throw 'Invalid WebView debug port.' }
}

function Get-PathKey([string]$Path) {
    $hasher = [Security.Cryptography.SHA256]::Create()
    try { return [BitConverter]::ToString($hasher.ComputeHash([Text.Encoding]::UTF8.GetBytes($Path.ToLowerInvariant()))).Replace('-', '') }
    finally { $hasher.Dispose() }
}

function Write-LaunchReport($Value) {
    [IO.Directory]::CreateDirectory((Split-Path -Parent $ReportPath)) | Out-Null
    $pendingReport = "$ReportPath.$PID.pending"
    $Value | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $pendingReport -Encoding UTF8
    for ($attempt = 0; ; $attempt++) {
        try {
            if ([IO.File]::Exists($ReportPath)) {
                [IO.File]::Replace($pendingReport, $ReportPath, [Management.Automation.Language.NullString]::Value)
            } else {
                [IO.File]::Move($pendingReport, $ReportPath)
            }
            return
        } catch [IO.IOException] {
            # A client polling this report can briefly hold it without FILE_SHARE_DELETE.
            if ($attempt -ge 9) { throw }
            Start-Sleep -Milliseconds 50
        }
    }
}

function Get-HiddenWorkerHost([string]$OutputDirectory, [string]$SourcePath = (Join-Path $PSScriptRoot 'linger-hidden-worker.cs')) {
    $source = $SourcePath
    $sourceHash = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash.Substring(0, 16)
    $hostPath = Join-Path $OutputDirectory ("linger-hidden-worker-$sourceHash.exe")
    if (-not (Test-Path -LiteralPath $hostPath -PathType Leaf)) {
        $compiler = Join-Path $env:SystemRoot 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
        if (-not (Test-Path -LiteralPath $compiler -PathType Leaf)) {
            $compiler = Join-Path $env:SystemRoot 'Microsoft.NET\Framework\v4.0.30319\csc.exe'
        }
        $compileInfo = New-Object Diagnostics.ProcessStartInfo
        $compileInfo.FileName = $compiler
        $compileInfo.Arguments = '/nologo /target:winexe /optimize+ "/out:' + $hostPath + '" "' + $source + '"'
        $compileInfo.UseShellExecute = $false
        $compileInfo.CreateNoWindow = $true
        $compileInfo.RedirectStandardOutput = $true
        $compileInfo.RedirectStandardError = $true
        $compileProcess = [Diagnostics.Process]::Start($compileInfo)
        try {
            $compilerOutput = $compileProcess.StandardOutput.ReadToEndAsync()
            $compilerError = $compileProcess.StandardError.ReadToEndAsync()
            if (-not $compileProcess.WaitForExit(30000)) {
                $compileProcess.Kill()
                $compileProcess.WaitForExit()
                throw 'Windowless task host compilation timed out.'
            }
            if ($compileProcess.ExitCode -ne 0) {
                throw ('Could not build the windowless task host. ' + $compilerOutput.Result + $compilerError.Result)
            }
        } finally { $compileProcess.Dispose() }
    }
    return $hostPath
}

function Start-LoggedProcess($Info, [string]$OutputPath, [string]$ErrorPath) {
    $Info.UseShellExecute = $false
    $Info.CreateNoWindow = $true
    $Info.RedirectStandardOutput = $true
    $Info.RedirectStandardError = $true
    $outputLog = [IO.File]::Open($OutputPath, 'Create', 'Write', 'ReadWrite')
    $errorLog = $null
    $child = $null
    try {
        $errorLog = [IO.File]::Open($ErrorPath, 'Create', 'Write', 'ReadWrite')
        $child = [Diagnostics.Process]::Start($Info)
        return [pscustomobject]@{Process=$child; OutputLog=$outputLog; ErrorLog=$errorLog;
            OutputCopy=$child.StandardOutput.BaseStream.CopyToAsync($outputLog);
            ErrorCopy=$child.StandardError.BaseStream.CopyToAsync($errorLog)}
    } catch {
        if ($child) {
            if (-not $child.HasExited) { $child.Kill() }
            $child.WaitForExit()
            $child.Dispose()
        }
        if ($errorLog) { $errorLog.Dispose() }
        $outputLog.Dispose()
        throw
    }
}

function Wait-LoggedProcess($Run) {
    try {
        $Run.Process.WaitForExit()
        # A descendant may retain the write end after the image has exited.
        # Its lifetime must never hold up rollback or keep the task owner alive.
        $copies = [Threading.Tasks.Task[]]@($Run.OutputCopy, $Run.ErrorCopy)
        if (-not [Threading.Tasks.Task]::WaitAll($copies, 750)) {
            $Run.Process.StandardOutput.Close()
            $Run.Process.StandardError.Close()
        }
        return $Run.Process.ExitCode
    } finally {
        $Run.OutputLog.Dispose()
        $Run.ErrorLog.Dispose()
        $Run.Process.Dispose()
    }
}

function Build-LingerCandidate($State, [string]$CacheKey) {
    $crate = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\src-tauri'))
    # Cargo must never link over the image currently serving the silent session.
    # Reuse this cache across rebuilds, including when the live image is in target/release.
    $target = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot "..\.linger-recon\rebuild-target\$CacheKey"))
    $profile = if ((Split-Path -Leaf (Split-Path -Parent $Executable)) -ieq 'debug') { 'debug' } else { 'release' }
    $info = New-Object Diagnostics.ProcessStartInfo
    $info.FileName = $CargoPath
    $info.WorkingDirectory = $crate
    $info.Arguments = 'build --locked --bin linger --message-format=json-render-diagnostics --target-dir "' + $target + '"'
    if ($profile -eq 'release') { $info.Arguments += ' --release' }
    $State.buildLog = Join-Path (Split-Path -Parent $ReportPath) 'build.log'
    $messages = Join-Path (Split-Path -Parent $ReportPath) 'cargo.jsonl'
    $State.status = 'building'
    Write-LaunchReport $State
    $build = Start-LoggedProcess $info $messages $State.buildLog
    $State.buildExitCode = Wait-LoggedProcess $build
    if ($State.buildExitCode -ne 0) { throw "Cargo exited with code $($State.buildExitCode). See $($State.buildLog)" }
    # Cargo also reports the correct image when .cargo/config selects a target triple.
    foreach ($line in [IO.File]::ReadLines($messages)) {
        if ($line -notmatch '"executable"\s*:\s*"') { continue }
        $artifact = $line | ConvertFrom-Json
        if ($artifact.reason -eq 'compiler-artifact' -and $artifact.target.name -ceq 'linger' -and
            $artifact.target.kind -contains 'bin' -and [IO.Path]::GetFileName($artifact.executable) -ieq 'linger.exe') {
            return $artifact.executable
        }
    }
    throw 'Cargo did not report a Windows linger.exe artifact.'
}

function Test-BridgePid([int]$Port, [int]$ExpectedPid, [int]$TimeoutMs) {
    if ($Port -lt 1 -or $Port -gt 65535 -or $TimeoutMs -le 0) { return $false }
    $probe = [Diagnostics.Stopwatch]::StartNew()
    $client = New-Object Net.Sockets.TcpClient
    try {
        if (-not $client.ConnectAsync([Net.IPAddress]::Loopback, $Port).Wait([Math]::Min(1000, $TimeoutMs))) { return $false }
        $stream = $client.GetStream()
        $remaining = $TimeoutMs - [int]$probe.ElapsedMilliseconds
        if ($remaining -le 0) { return $false }
        $stream.WriteTimeout = [Math]::Min(1000, $remaining)
        $ping = [Text.Encoding]::ASCII.GetBytes('{"type":"ping"}' + "`n")
        $stream.Write($ping, 0, $ping.Length)
        $reader = New-Object IO.StreamReader($stream)
        $reply = $reader.ReadLineAsync()
        $remaining = $TimeoutMs - [int]$probe.ElapsedMilliseconds
        if ($remaining -le 0 -or -not $reply.Wait($remaining)) { return $false }
        $frame = $reply.Result | ConvertFrom-Json
        if ($frame.type -cne 'pong') { return $false }
        # Match the two pong envelopes accepted by bridge::probe_bridge.
        $identity = if ($null -ne $frame.payload) { $frame.payload } else { $frame }
        return ($identity.pid -eq $ExpectedPid)
    } catch { return $false }
    finally { $client.Dispose() }
}

function Get-ReadyBridgePort([int]$ExpectedPid, [Diagnostics.Stopwatch]$Clock) {
    # A different debug/release instance can own the shared discovery file.
    # The per-profile records contain the PID and port recorded by Linger itself.
    $dataDir = Join-Path ([Environment]::GetFolderPath('ApplicationData')) 'com.linger.app'
    $ports = @(
        foreach ($profileName in 'release', 'debug') {
            $recordPath = Join-Path $dataDir "instance-$profileName.json"
            if ([IO.File]::Exists($recordPath)) {
                try {
                    $record = [IO.File]::ReadAllText($recordPath) | ConvertFrom-Json
                    if ($record.pid -eq $ExpectedPid) { [int]$record.port }
                } catch { } # The instance may still be writing its record.
            }
        }
    )
    # Only a deliberately configured discovery file is a fallback for clients
    # without a PID record. The shared default can belong to a different app.
    if ($ports.Count -eq 0 -and $BridgePortFile -and [IO.File]::Exists($BridgePortFile)) {
        try { $ports = @([int]([IO.File]::ReadAllText($BridgePortFile).Trim())) } catch { }
    }
    foreach ($port in ($ports | Select-Object -Unique)) {
        # Bridge startup can publish a full state snapshot before reading its
        # first frame. Give that one connection time to finish before retrying.
        $budget = [Math]::Min(60000, [int]($StartupTimeoutSeconds * 1000 - $Clock.ElapsedMilliseconds))
        if ($budget -le 0) { return }
        if (Test-BridgePid $port $ExpectedPid $budget) { return $port }
    }
}

function Start-LingerImage([string]$LogPrefix = '') {
    $logDirectory = Split-Path -Parent $ReportPath
    $info = New-Object Diagnostics.ProcessStartInfo
    $info.FileName = $Executable
    $info.WorkingDirectory = Split-Path -Parent $Executable
    $info.WindowStyle = [Diagnostics.ProcessWindowStyle]::Hidden
    $info.EnvironmentVariables['WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS'] = "--remote-debugging-port=$DebugPort"
    $info.EnvironmentVariables['LINGER_INDEPENDENT_LAUNCH'] = 'task-scheduler'
    if ($BridgePortFile) { $info.EnvironmentVariables['LINGER_BRIDGE_PORT_FILE'] = $BridgePortFile }
    $started = Start-LoggedProcess $info (Join-Path $logDirectory "${LogPrefix}stdout.log") (Join-Path $logDirectory "${LogPrefix}stderr.log")
    if ($Rebuild) {
        $clock = [Diagnostics.Stopwatch]::StartNew()
        try {
            do {
                if ($started.Process.HasExited) { break }
                $port = Get-ReadyBridgePort $started.Process.Id $clock
                if ($port -and -not $started.Process.HasExited) {
                    $started | Add-Member -NotePropertyName BridgePort -NotePropertyValue $port
                    return $started
                }
                $remaining = [int]($StartupTimeoutSeconds * 1000 - $clock.ElapsedMilliseconds)
                if ($remaining -le 0 -or $started.Process.WaitForExit([Math]::Min(1000, $remaining))) { break }
            } while ($clock.Elapsed.TotalSeconds -lt $StartupTimeoutSeconds)
            if (-not $started.Process.HasExited) { throw "Linger bridge did not confirm PID $($started.Process.Id) within $StartupTimeoutSeconds seconds." }
            throw "Linger exited during startup (exit $($started.Process.ExitCode)). See ${LogPrefix}stderr.log."
        } catch {
            $startupFailure = $_
            if (-not $started.Process.HasExited) {
                try { $started.Process.Kill() } catch { if (-not $started.Process.HasExited) { throw } }
            }
            $null = Wait-LoggedProcess $started
            throw $startupFailure
        }
    }
    if ($started.Process.WaitForExit(1500)) {
        $code = Wait-LoggedProcess $started
        throw "Linger exited during startup (exit $code). See ${LogPrefix}stderr.log."
    }
    return $started
}

if ($RunWorker) {
    $state = [ordered]@{status='starting'; taskName=$TaskName; workerPid=$PID;
        executable=$Executable; debugPort=$DebugPort; independent=$true}
    $started = $null
    $switching = $false
    $replaced = $false
    $hadRunning = $false
    $incoming = "$Executable.$TaskName.new"
    $backup = "$Executable.$TaskName.bak"
    $mutex = $null
    $held = $false
    try {
        Assert-LaunchTarget
        $key = Get-PathKey $Executable
        $mutex = New-Object Threading.Mutex($false, "Local\Linger.Launch.$key")
        try { $held = $mutex.WaitOne(0) } catch [Threading.AbandonedMutexException] { $held = $true }
        if (-not $held) { throw 'A launch or rebuild for this executable is already in progress.' }
        if ($Rebuild) {
            $state.previousSha256 = (Get-FileHash -LiteralPath $Executable).Hash
            $candidate = Build-LingerCandidate $state $key.Substring(0, 16)
            [IO.File]::Copy($candidate, $incoming)
            $state.candidateSha256 = (Get-FileHash -LiteralPath $incoming).Hash
            if ((Get-FileHash -LiteralPath $Executable).Hash -ne $state.previousSha256) {
                throw 'The live executable changed during compilation.'
            }
        }
        # Windows may change the reported image name after a running binary is
        # replaced by a build. The verified executable path is the identity.
        $existing = @(Get-CimInstance Win32_Process |
            Where-Object { $_.ExecutablePath -ieq $Executable })
        if ($existing.Count -and -not $Restart) { throw 'Linger is running; use -Restart to replace it.' }
        if ($Rebuild) {
            $state.status = 'installing'
            $state.previousPids = @($existing | ForEach-Object { $_.ProcessId })
            Write-LaunchReport $state
        }
        $hadRunning = $existing.Count -gt 0
        foreach ($entry in $existing) {
            $previous = Get-Process -Id $entry.ProcessId -ErrorAction SilentlyContinue
            if ($previous -and $previous.Path -ieq $Executable) {
                $null = $previous.Handle
                try {
                    $previous.Kill()
                    if (-not $previous.WaitForExit(10000)) { throw 'Previous Linger did not exit.' }
                } finally { $previous.Dispose() }
            }
        }
        if ($Rebuild) {
            $switching = $true
            [IO.File]::Replace($incoming, $Executable, $backup)
            $replaced = $true
            $state.executableSha256 = (Get-FileHash -LiteralPath $Executable).Hash
            if ($state.executableSha256 -ne $state.candidateSha256) { throw 'Installed executable hash mismatch.' }
        }
        $started = Start-LingerImage
        $state.status = 'running'
        $state.pid = $started.Process.Id
        if ($Rebuild) { $state.bridgePort = $started.BridgePort }
    } catch {
        $state.status = 'failed'
        $state.error = $_.Exception.Message
        if ($switching) {
            try {
                if ($replaced) { [IO.File]::Replace($backup, $Executable, $incoming) }
                $state.executableSha256 = (Get-FileHash -LiteralPath $Executable).Hash
                if ($state.executableSha256 -ne $state.previousSha256) { throw 'Previous executable hash mismatch.' }
                if ($hadRunning) {
                    $started = Start-LingerImage 'rollback-'
                    $state.pid = $started.Process.Id
                    $state.bridgePort = $started.BridgePort
                    $state.status = 'rolled_back'
                }
            } catch { $state.rollbackError = $_.Exception.Message; $state.backup = $backup }
        }
    } finally {
        try {
            $state.checkedAt = [DateTimeOffset]::Now.ToString('o')
            Write-LaunchReport $state
        } finally {
            if ($held) { $mutex.ReleaseMutex() }
            if ($mutex) { $mutex.Dispose() }
            if ($Rebuild) {
                Remove-Item -LiteralPath $incoming -Force -ErrorAction SilentlyContinue
                if ($state.status -eq 'running') { Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue }
            }
            # Removing the registration does not stop this running task.
            try {
                $scheduler = New-Object -ComObject Schedule.Service
                $scheduler.Connect()
                $scheduler.GetFolder('\').DeleteTask($TaskName, 0)
            } finally {
                # The task must own the client until exit, including after rollback.
                if ($started) { $null = Wait-LoggedProcess $started }
            }
        }
    }
    if ($state.status -ne 'running') { throw $state.error }
    return
}

function Submit-Launch([string]$ReportPath) {
    $TaskName = 'Linger.OneShot.' + [Guid]::NewGuid().ToString('N')
    if ([IO.File]::Exists($ReportPath)) {
        try {
            $prior = [IO.File]::ReadAllText($ReportPath) | ConvertFrom-Json
            $reserved = $prior.status -in 'dispatched','starting','building','installing'
        } catch { $reserved = $true } # Preserve a locked or incomplete earlier receipt.
        if ($reserved) {
            # Keep the first operation's status and logs addressable, even if its
            # worker was interrupted. The retry receives its own actual reportPath.
            $dir = Join-Path (Split-Path -Parent $ReportPath) $TaskName
            $ReportPath = Join-Path $dir (Split-Path -Leaf $ReportPath)
        }
    }
    $dir = Split-Path -Parent $ReportPath
    [IO.Directory]::CreateDirectory($dir) | Out-Null
    $registered = $null
    try {
        $scheduler = New-Object -ComObject Schedule.Service
        $scheduler.Connect()
        $task = $scheduler.NewTask(0)
        $task.RegistrationInfo.Description = 'One-shot Linger startup independent of the coding host.'
        $task.Principal.UserId = [Security.Principal.WindowsIdentity]::GetCurrent().Name
        $task.Principal.LogonType = 3
        $task.Principal.RunLevel = 0
        $task.Settings.Hidden = $true
        $task.Settings.ExecutionTimeLimit = 'PT0S'
        $task.Settings.DisallowStartIfOnBatteries = $false
        $task.Settings.StopIfGoingOnBatteries = $false
        $task.Settings.AllowHardTerminate = $false
        $action = $task.Actions.Create(0)
        $action.Path = Get-HiddenWorkerHost $dir
        $action.Arguments = '-NoProfile -NonInteractive -WindowStyle Hidden -File "' + $PSCommandPath +
            '" -RunWorker -Executable "' + $Executable + '" -ReportPath "' + $ReportPath +
            '" -DebugPort ' + $DebugPort + ' -TaskName "' + $TaskName + '"'
        if ($Restart) { $action.Arguments += ' -Restart' }
        if ($Rebuild) { $action.Arguments += ' -Rebuild -CargoPath "' + $CargoPath + '" -StartupTimeoutSeconds ' + $StartupTimeoutSeconds }
        if ($BridgePortFile) { $action.Arguments += ' -BridgePortFile "' + $BridgePortFile + '"' }
        $folder = $scheduler.GetFolder('\')
        $registered = $folder.RegisterTaskDefinition($TaskName,$task,6,$null,$null,3)
        Write-LaunchReport ([ordered]@{status='dispatched'; taskName=$TaskName})
        $null = $registered.Run($null)
    } catch {
        $failure = $_
        if ($registered) { $folder.DeleteTask($TaskName, 0) }
        Write-LaunchReport ([ordered]@{status='failed'; taskName=$TaskName; error=$failure.Exception.Message})
        throw $failure
    }
    [pscustomobject]@{status='dispatched';taskName=$TaskName;reportPath=$ReportPath} | ConvertTo-Json
}

Assert-LaunchTarget
if ($Rebuild) { $CargoPath = (Get-Command cargo.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source }
# Two dispatchers must not both claim an empty (or completed) report before
# either has published its task. The worker locks the executable separately.
$reportMutex = New-Object Threading.Mutex($false, ("Local\Linger.Report." + (Get-PathKey $ReportPath)))
$reportHeld = $false
try {
    try { $reportHeld = $reportMutex.WaitOne(30000) } catch [Threading.AbandonedMutexException] { $reportHeld = $true }
    if (-not $reportHeld) { throw "Timed out reserving $ReportPath." }
    Submit-Launch $ReportPath
} finally {
    if ($reportHeld) { $reportMutex.ReleaseMutex() }
    $reportMutex.Dispose()
}
