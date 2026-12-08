# Offline lifecycle regression. Never starts or stops a real desktop process.
$ErrorActionPreference='Stop'
$launcher=Join-Path $PSScriptRoot 'start-chatgpt-team-control.ps1'
function Assert-True($Value,$Message){if(-not $Value){throw $Message}}
function Get-AppxPackage { [pscustomobject]@{InstallLocation='C:\fixture';Version=[version]'1.0';PackageFamilyName='OpenAI.Codex_fixture'} }
function Test-Path {param($LiteralPath,$PathType) return $true}
function Get-CimInstance {
    $global:LingerDebugFixture.reads++
    if($global:LingerDebugFixture.scenario -eq 'closed'){return}
    if($global:LingerDebugFixture.scenario -eq 'wait' -and $global:LingerDebugFixture.reads -ge 3){return}
    [pscustomobject]@{ProcessId=123;CreationDate='fixture';CommandLine= $(if($global:LingerDebugFixture.reads -gt 1){'ChatGPT.exe --type=utility'}else{'ChatGPT.exe'})}
}
function Invoke-RestMethod {
    if($global:LingerDebugFixture.launches -gt 0 -or $global:LingerDebugFixture.scenario -eq 'ready'){
        [pscustomobject]@{type='page';url='app://-/index.html'}
    } else {throw 'fixture endpoint unavailable'}
}
function Start-Sleep {param($Milliseconds) if($global:LingerDebugFixture.scenario -eq 'timeout'){Microsoft.PowerShell.Utility\Start-Sleep -Milliseconds 20}}
function Start-Process { throw 'Must activate the registered package rather than launching its exe directly' }
function Start-ChatgptRegisteredApplication {
    param($AppUserModelId,$Arguments)
    $global:LingerDebugFixture.launches++
    Assert-True ($global:LingerDebugFixture.scenario -eq 'closed' -or $global:LingerDebugFixture.reads -ge 3) 'Must wait for child processes to exit'
    Assert-True ($Arguments -match '--remote-debugging-port=9334(?:\s|$)') 'Launch must enable the requested port'
    Assert-True ($Arguments -match '--remote-debugging-address=127.0.0.1') 'Launch must bind loopback'
    Assert-True ($AppUserModelId -eq 'OpenAI.Codex_fixture!App') 'Launch must preserve registered package identity'
    [pscustomobject]@{Id=456;launchMethod='registered-package-activation'}
}
function Stop-Process {throw 'Must never stop an existing client'}
function Sync-ChatgptWindowIdentity {
    param($ClientProcessId)
    Assert-True ($ClientProcessId -eq 456) 'Only the newly launched client may be regrouped'
    $global:LingerDebugFixture.identities++
    [pscustomobject]@{windowsVerified=$true;appUserModelId='fixture!App'}
}
foreach($case in @('ready','closed','running','check','wait','timeout')){
    $global:LingerDebugFixture=@{scenario=$case;reads=0;launches=0;identities=0}
    $failure=$null;$output=@()
    try {
        $options=@{}
        if($case -in @('wait','timeout')){$options.WaitForExit=$true;$options.WaitTimeoutSeconds=1}
        if($case -eq 'check'){$options.CheckOnly=$true;$options.WaitForExit=$true}
        $output=@(& $launcher @options)
    }catch{$failure=$_.Exception.Message}
    if($case -in @('running','timeout')){
        Assert-True ($null -ne $failure) "Expected actionable failure: $case"
        Assert-True ($global:LingerDebugFixture.launches -eq 0) "Must not launch while running: $case"
        Assert-True ($failure -match $(if($case -eq 'timeout'){'Timed out'}else{'Save work'})) "Unexpected error: $failure"
    } else {
        Assert-True ($null -eq $failure) "Unexpected failure: $failure"
        $state=$output[-1] | ConvertFrom-Json
        Assert-True ($state.modelPromptsSent -eq 0) 'Repair must not send prompts'
        Assert-True ($global:LingerDebugFixture.launches -eq $(if($case -in @('closed','wait')){1}else{0})) "Unexpected launch count: $case"
        Assert-True ($global:LingerDebugFixture.identities -eq $global:LingerDebugFixture.launches) "Only cold launches should change window identity: $case"
        Assert-True ($state.status -eq $(if($case -eq 'check'){'manual_close_required'}elseif($case -in @('closed','wait')){'started_control_endpoint_observed'}else{'control_endpoint_observed'})) "Unexpected status: $case"
    }
    Write-Output "PASS: $case"
}
