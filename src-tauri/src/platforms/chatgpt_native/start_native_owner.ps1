param([string]$HostFile, [string]$OwnerDirectory, [string]$Boot, [string]$Node, [string]$Broker, [string]$JobName)
$ErrorActionPreference = 'Stop'
# A coding host may disallow CREATE_BREAKAWAY_FROM_JOB. Task Scheduler creates
# the guardian in the same interactive login outside that host's process tree.
$scheduler = New-Object -ComObject Schedule.Service
$scheduler.Connect()
$folder = $scheduler.GetFolder('\')
$task = $scheduler.NewTask(0)
$task.Principal.UserId = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$task.Principal.LogonType = 3
$task.Principal.RunLevel = 0
$task.Settings.Hidden = $true
$task.Settings.ExecutionTimeLimit = 'PT0S'
$task.Settings.DisallowStartIfOnBatteries = $false
$task.Settings.StopIfGoingOnBatteries = $false
$action = $task.Actions.Create(0)
$action.Path = $HostFile
$action.WorkingDirectory = $OwnerDirectory
$action.Arguments = (@($Boot, $Node, $Broker, $JobName) | ForEach-Object { '"' + $_ + '"' }) -join ' '
$name = 'LingerNativeOwner-' + [IO.Path]::GetFileNameWithoutExtension($Boot)
$registered = $folder.RegisterTaskDefinition($name, $task, 2, $null, $null, 3)
try {
    $null = $registered.Run($null)
    $bootPath = Join-Path $OwnerDirectory $Boot
    $deadline = [DateTime]::UtcNow.AddSeconds(12)
    while ((Test-Path -LiteralPath $bootPath) -and [DateTime]::UtcNow -lt $deadline) { Start-Sleep -Milliseconds 50 }
    if (Test-Path -LiteralPath $bootPath) { throw 'Independent native session guardian did not start.' }
} finally { $folder.DeleteTask($name, 0) }
