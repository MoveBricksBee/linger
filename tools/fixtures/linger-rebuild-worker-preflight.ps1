# Pause at the dispatch/worker boundary by registering the real task action first.
# The isolated image is moved before Run(), so the startup race is deterministic.
param($Launcher, $WorkerHost, $Image, $Report)
$ErrorActionPreference = 'Stop'
$name = 'Linger.OneShot.' + [Guid]::NewGuid().ToString('N')
$service = New-Object -ComObject Schedule.Service
$service.Connect()
$folder = $service.GetFolder('\')
$task = $service.NewTask(0)
$task.Principal.UserId = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$task.Principal.LogonType = 3
$task.Settings.DisallowStartIfOnBatteries = $false
$task.Settings.StopIfGoingOnBatteries = $false
$action = $task.Actions.Create(0)
$action.Path = $WorkerHost
$action.Arguments = '-NoProfile -NonInteractive -File "' + $Launcher + '" -RunWorker -Executable "' +
    $Image + '" -ReportPath "' + $Report + '" -TaskName "' + $name + '" -Restart -Rebuild'
$registered = $folder.RegisterTaskDefinition($name, $task, 2, $null, $null, 3)
$remaining = $registered
try {
    @{status='dispatched'; taskName=$name} | ConvertTo-Json | Set-Content -LiteralPath $Report -Encoding UTF8
    [IO.File]::Move($Image, "$Image.moved")
    $null = $registered.Run($null)
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        try { $remaining = $folder.GetTask($name) }
        catch {
            if ($_.Exception.GetBaseException().HResult -ne -2147024894) { throw }
            $remaining = $null
        }
        if (-not $remaining) { break }
        Start-Sleep -Milliseconds 100
    } while ($clock.Elapsed.TotalSeconds -lt 12)
    if ($remaining) { throw 'Failed preflight left a registered task.' }
} finally {
    if ($remaining) { $folder.DeleteTask($name, 0) }
}
