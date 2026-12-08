param(
    [ValidateRange(1024,65535)][int]$Port=9334,
    [switch]$CheckOnly,
    [switch]$WaitForExit,
    [ValidateRange(1,3600)][int]$WaitTimeoutSeconds=1800
)
$ErrorActionPreference='Stop'
if (-not (Get-Command Sync-ChatgptWindowIdentity -CommandType Function -ErrorAction SilentlyContinue) -or
    -not (Get-Command Start-ChatgptRegisteredApplication -CommandType Function -ErrorAction SilentlyContinue)) {
    . (Join-Path $PSScriptRoot 'chatgpt-window-identity.ps1')
}
# Reuse the current account/profile. Never kill/restart an existing window.
function Get-TeamDesktopEndpoint {
    foreach($teamHost in @('127.0.0.1','[::1]')) {
        try {
            $teamAllPages=Invoke-RestMethod -Uri "http://${teamHost}:$Port/json/list" -TimeoutSec 1
            $teamPages=@($teamAllPages | Where-Object {$_.type -eq 'page' -and $_.url -eq 'app://-/index.html'})
            if($teamPages.Count -eq 1){return $true}
        } catch {}
    }
    return $false
}
$teamPackage=Get-AppxPackage -Name 'OpenAI.Codex' | Select-Object -First 1
if(-not $teamPackage){throw 'Registered desktop client not found.'}
$teamExecutable=Join-Path $teamPackage.InstallLocation 'app\ChatGPT.exe'
if(-not (Test-Path -LiteralPath $teamExecutable -PathType Leaf)){throw 'Registered desktop executable missing.'}
$teamProcesses=@(Get-CimInstance Win32_Process -Filter "Name = 'ChatGPT.exe'" | Where-Object {$_.CommandLine -notmatch ' --type='} | Select-Object ProcessId,CreationDate)
$teamReady=Get-TeamDesktopEndpoint
$teamState=@{port=$Port;endpointAvailable=$teamReady;runningMainProcesses=$teamProcesses;registeredVersion=$teamPackage.Version.ToString();executable=$teamExecutable;usesExistingAccount=$true;automaticRestart=$false;modelPromptsSent=0}
if($teamReady){$teamState.status='control_endpoint_observed';$teamState|ConvertTo-Json -Depth 4;return}
if($teamProcesses.Count){
    $teamState.status='manual_close_required'
    $teamState|ConvertTo-Json -Depth 4
    if($CheckOnly){return}
    if(-not $WaitForExit){throw 'Save work and close the desktop client yourself, then run this script again with -WaitForExit. No existing window was stopped.'}
    # A repair can be armed from inside the affected client. Wait for the user
    # to quit it; never terminate an active chat or bypass the single-instance lock.
    $teamExitDeadline=(Get-Date).AddSeconds($WaitTimeoutSeconds)
    do {
        if(Get-TeamDesktopEndpoint){$teamState.status='control_endpoint_observed';$teamState.endpointAvailable=$true;$teamState|ConvertTo-Json -Depth 4;return}
        if((Get-Date)-ge $teamExitDeadline){throw 'Timed out waiting for the desktop client to exit. No existing window was stopped.'}
        Start-Sleep -Milliseconds 500
        # Wait for all children too, so the profile and single-instance lock
        # are released before launching the same registered account again.
        $teamRemaining=@(Get-CimInstance Win32_Process -Filter "Name = 'ChatGPT.exe'")
    } while($teamRemaining.Count)
    # The Store may have updated the app while it was running.
    $teamPackage=Get-AppxPackage -Name 'OpenAI.Codex' | Select-Object -First 1
    if(-not $teamPackage){throw 'Registered desktop client not found after exit.'}
    $teamExecutable=Join-Path $teamPackage.InstallLocation 'app\ChatGPT.exe'
    if(-not (Test-Path -LiteralPath $teamExecutable -PathType Leaf)){throw 'Registered desktop executable missing after exit.'}
    $teamState.executable=$teamExecutable
    $teamState.registeredVersion=$teamPackage.Version.ToString()
    $teamState.runningMainProcesses=@()
}
if($CheckOnly){$teamState.status='ready_for_user_initiated_launch';$teamState|ConvertTo-Json -Depth 4;return}
if (-not $teamPackage.PackageFamilyName) { throw 'Registered desktop application identity missing; no unpackaged fallback was launched.' }
$teamStarted=Start-ChatgptRegisteredApplication -AppUserModelId ($teamPackage.PackageFamilyName + '!App') `
    -Arguments "--remote-debugging-address=127.0.0.1 --remote-debugging-port=$Port"
$teamState.launchMethod=$teamStarted.launchMethod
$teamDeadline=(Get-Date).AddSeconds(30)
do {
    if(Get-TeamDesktopEndpoint){
        $teamState.windowIdentity=Sync-ChatgptWindowIdentity -ClientProcessId $teamStarted.Id
        $teamState.status='started_control_endpoint_observed';$teamState.launcherPid=$teamStarted.Id;$teamState.endpointAvailable=$true
        $teamState|ConvertTo-Json -Depth 6;return
    }
    Start-Sleep -Milliseconds 500
}while((Get-Date)-lt $teamDeadline)
throw 'Desktop was launched but its unique control endpoint was not observed. No model task was sent.'
