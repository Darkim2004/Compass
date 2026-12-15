param(
    [Parameter(Mandatory)][ValidateSet('run', 'start', 'launch', 'wait', 'stop', 'status')][string]$Mode,
    [string]$Option = ''
)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$here = $PSScriptRoot
$task = 'CompassVm-' + ((Split-Path -Leaf $here) -replace '^job-', '')
$exitFile = Join-Path $here 'exit'
$stopFile = Join-Path $here 'stop'
$logFile = Join-Path $here 'out.log'

function ConvertTo-CommandLine([string[]]$Arguments) {
    $quoted = foreach ($argument in $Arguments) {
        if ($argument.Length -and $argument -notmatch '[\s"]') { $argument }
        else { '"' + ($argument -replace '(\\*)"', '$1$1\"' -replace '(\\+)$', '$1$1') + '"' }
    }
    $quoted -join ' '
}

function Start-Payload {
    $target = [IO.File]::ReadAllLines((Join-Path $here 'target'), [Text.Encoding]::UTF8)
    $script = $target[1]
    if (-not [IO.Path]::IsPathRooted($script)) { $script = Join-Path $here $script }
    if (-not [IO.File]::Exists($script)) { throw "No script at $script." }
    $text = [Text.Encoding]::UTF8.GetString([IO.File]::ReadAllBytes((Join-Path $here 'args')))
    $argv = @()
    if ($text.Length) { $argv = $text.Substring(0, $text.Length - 1).Split([char]0) }
    $shell = if ($target[0] -eq 'pwsh') { (Get-Command pwsh.exe).Source }
    else { "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" }
    $start = New-Object Diagnostics.ProcessStartInfo
    $start.FileName = $shell
    $start.Arguments = ConvertTo-CommandLine (@('-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', $script) + $argv)
    $start.WorkingDirectory = Split-Path $script
    $start.UseShellExecute = $false
    [Diagnostics.Process]::Start($start)
}

function Publish-Exit([string]$Result) {
    [IO.File]::WriteAllText("$exitFile.tmp", $Result)
    [IO.File]::Move("$exitFile.tmp", $exitFile)
}

function Exit-WithStatus([int]$Code) {
    if ($Code -lt 0 -or $Code -gt 254) {
        [Console]::Error.WriteLine(('Exit code {0} (0x{0:X8}) is reported as 1.' -f $Code))
        exit 1
    }
    exit $Code
}

function Remove-RunFolder {
    if ((Split-Path $here) -eq 'C:\cw\vm\run') {
        Remove-Item -LiteralPath $here -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Test-TaskEnded {
    $scheduled = Get-ScheduledTask -TaskName $task -ErrorAction SilentlyContinue
    if (-not $scheduled) { return $true }
    $notRunYet = 0x41303
    $scheduled.State -notin 'Running', 'Queued' -and ($scheduled | Get-ScheduledTaskInfo).LastTaskResult -ne $notRunYet
}

function Get-DesktopUser {
    Get-CimInstance Win32_Process -Filter "Name = 'explorer.exe'" | ForEach-Object {
        $owner = Invoke-CimMethod -InputObject $_ -MethodName GetOwner
        "$($owner.Domain)\$($owner.User)"
    } | Sort-Object -Unique
}

$me = [Security.Principal.WindowsIdentity]::GetCurrent().Name

switch ($Mode) {
    'run' {
        try {
            $payload = Start-Payload
            $payload.WaitForExit()
            $code = $payload.ExitCode
        } finally {
            Remove-RunFolder
        }
        Exit-WithStatus $code
    }
    'start' {
        if ($Option -eq 'system') {
            $principal = New-ScheduledTaskPrincipal -UserId 'NT AUTHORITY\SYSTEM' -LogonType ServiceAccount -RunLevel Highest
        } else {
            $desktop = @(Get-DesktopUser)
            if (-not $desktop) { throw 'Nobody is signed in to a desktop.' }
            if ($me -notin $desktop) { throw "$me is not signed in to a desktop; $($desktop -join ', ') is." }
            $level = if ($Option -eq 'elevated') { 'Highest' } else { 'Limited' }
            $principal = New-ScheduledTaskPrincipal -UserId $me -LogonType Interactive -RunLevel $level
        }
        $launcher = '@"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "%~dp0remote.ps1" launch > "%~dp0out.log" 2>&1'
        [IO.File]::WriteAllText((Join-Path $here 'exec.cmd'), "$launcher`r`n", [Text.Encoding]::ASCII)
        $action = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\cmd.exe" -Argument "/d /c `"$here\exec.cmd`""
        $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
        Register-ScheduledTask -TaskName $task -Action $action -Principal $principal -Settings $settings -Force | Out-Null
        Start-ScheduledTask -TaskName $task
        "Started $task ($Option)."
    }
    'launch' {
        $result = 'stopped'
        if (-not (Test-Path $stopFile)) {
            $payload = Start-Payload
            $killed = $false
            while (-not $payload.WaitForExit(500)) {
                if (Test-Path $stopFile) {
                    try { $payload.Kill(); $killed = $true } catch [InvalidOperationException] {}
                    $payload.WaitForExit()
                    break
                }
            }
            if (-not $killed) { $result = "$($payload.ExitCode)" }
        }
        Publish-Exit $result
    }
    'wait' {
        $deadline = (Get-Date).AddSeconds([int]$Option)
        $idleSince = $null
        while (-not (Test-Path $exitFile)) {
            if (-not (Test-TaskEnded)) { $idleSince = $null }
            elseif (-not $idleSince) { $idleSince = Get-Date }
            elseif (((Get-Date) - $idleSince).TotalSeconds -ge 5 -and -not (Test-Path $exitFile)) {
                if (Test-Path $logFile) { Get-Content -Tail 40 -Encoding UTF8 $logFile }
                $info = Get-ScheduledTaskInfo -TaskName $task -ErrorAction SilentlyContinue
                $outcome = if ($info) { 'last result 0x{0:X8}' -f $info.LastTaskResult } else { 'no task registered' }
                [Console]::Error.WriteLine("$task ended without a result ($outcome).")
                exit 125
            }
            if ((Get-Date) -ge $deadline) {
                [Console]::Error.WriteLine("$task is still running.")
                exit 124
            }
            Start-Sleep -Milliseconds 500
        }
        if (Test-Path $logFile) { Get-Content -Tail 40 -Encoding UTF8 $logFile }
        Unregister-ScheduledTask -TaskName $task -Confirm:$false -ErrorAction SilentlyContinue
        $result = (Get-Content -Raw $exitFile).Trim()
        if ($result -eq 'stopped') {
            [Console]::Error.WriteLine("$task was stopped.")
            exit 143
        }
        [Console]::Error.WriteLine("$task exited with $result.")
        Exit-WithStatus ([int]$result)
    }
    'stop' {
        [IO.File]::WriteAllText($stopFile, '')
        $deadline = (Get-Date).AddSeconds(10)
        while (-not (Test-Path $exitFile) -and (Get-Date) -lt $deadline -and -not (Test-TaskEnded)) {
            Start-Sleep -Milliseconds 250
        }
        if (-not (Test-Path $exitFile)) {
            if (Test-TaskEnded) { "$task is not running and left no result." } else { "Stop requested; $task has not ended yet." }
            exit 1
        }
        $result = (Get-Content -Raw $exitFile).Trim()
        if ($result -eq 'stopped') { "Stopped $task." } else { "$task had already exited with $result." }
    }
    'status' {
        $desktop = @(Get-DesktopUser)
        "computer:      $env:COMPUTERNAME"
        "ssh user:      $me"
        if (-not $desktop) { 'desktop user:  nobody signed in' }
        foreach ($user in $desktop) {
            if ($user -eq $me) { "desktop user:  $user (the ssh user)" } else { "desktop user:  $user" }
        }
        foreach ($policy in Get-ExecutionPolicy -List) { 'policy:        {0} {1}' -f $policy.Scope, $policy.ExecutionPolicy }
        foreach ($tool in 'node', 'pwsh', 'git') {
            $command = Get-Command "$tool.exe" -ErrorAction SilentlyContinue
            if ($command) { '{0,-14} {1} ({2})' -f "${tool}:", $command.Version, $command.Source }
            else { '{0,-14} missing' -f "${tool}:" }
        }
        Remove-RunFolder
    }
}
