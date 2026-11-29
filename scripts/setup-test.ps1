# Install, check and remove the Compass setup program. Only on a disposable
# machine (a CI runner, the test VM), from an elevated session: the setup
# installs a LocalSystem service and changes the machine PATH.
#
#   scripts\setup-test.ps1 -Setup <Compass_<version>_x64-setup.exe> -Disposable
#
# The service indexes a fixture folder only: config.json is written before
# the setup runs, and the setup keeps it. In order:
# - a silent install: the service runs from %ProgramFiles%\Compass and starts
#   automatically, the folder is on the machine PATH, the Installed apps entry
#   and the all-users shortcut (AppUserModelID dev.compass.launcher) exist, the
#   installed CLI finds a fixture file, and `compass service install` and
#   `uninstall` refuse the setup's installation;
# - the installed launcher, started by the installing account, writes its HKCU
#   startup entry;
# - the same setup again (an upgrade's steps): the running launcher is closed,
#   the service resumes from its saved index, the startup entry is kept;
# - the same setup with compass.exe held open: it exits with code 2, records
#   no new version in the Installed apps entry and starts the service again;
#   run again with the file free, it completes;
# - a silent uninstall: the service, the files, the PATH entry, the Installed
#   apps entry, the shortcut and the startup entry are gone, and
#   %ProgramData%\Compass is kept.
param(
    [Parameter(Mandatory = $true)][string]$Setup,
    [switch]$Disposable
)
$ErrorActionPreference = 'Stop'
$setupPath = (Resolve-Path $Setup).Path
$serviceName = 'CompassIndexService'
$installDir = Join-Path $env:ProgramFiles 'Compass'
$dataDir = Join-Path $env:ProgramData 'Compass'
$log = Join-Path $dataDir 'logs\service.log'
# The service's line for a start that resumed every volume it has
# (`resumed 1 of 1 volumes from the saved index ...`).
$resumedAll = 'resumed (\d+) of \1 volumes from the saved index'
$cli = Join-Path $installDir 'compass.exe'
$launcher = Join-Path $installDir 'compass-ui.exe'
$uninstallKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Compass'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$startupValue = 'dev.compass.launcher'
$programs = Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs'

if (-not $Disposable) {
    throw 'setup-test.ps1 installs the Compass service and changes the machine PATH; run it only on a disposable machine, with -Disposable'
}
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'setup-test.ps1 needs an elevated session'
}
if ((Get-Service $serviceName -ErrorAction SilentlyContinue) -or (Test-Path $installDir) -or (Test-Path $dataDir)) {
    throw "Compass is already on this machine ($installDir or $dataDir, or the service); use a clean machine"
}

function Step([string]$text) { Write-Output "-- $text" }

# Polls $condition until it returns a true value; returns the seconds waited.
function Wait-Until([string]$what, [int]$seconds, [scriptblock]$condition) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while (-not (& $condition)) {
        if ($clock.Elapsed.TotalSeconds -ge $seconds) { throw "Timed out after $seconds s waiting for $what" }
        Start-Sleep -Milliseconds 250
    }
    [math]::Round($clock.Elapsed.TotalSeconds, 1)
}

function Assert([bool]$condition, [string]$message) {
    if (-not $condition) { throw $message }
}

function Invoke-Setup([string[]]$arguments, [int]$expected = 0) {
    $process = Start-Process -FilePath $setupPath -ArgumentList $arguments -Wait -PassThru
    Assert ($process.ExitCode -eq $expected) "the setup exited with code $($process.ExitCode), not $expected"
}

# A value of the Installed apps entry, or $null.
function Get-EntryValue([string]$name) {
    (Get-ItemProperty -LiteralPath $uninstallKey -Name $name -ErrorAction SilentlyContinue).$name
}

# Waits for the service to run in a process other than $before.
function Wait-Restarted([string]$what, $before) {
    Wait-Until $what 60 {
        $now = Get-CompassService
        $now.State -eq 'Running' -and $now.ProcessId -ne $before
    }
}

# Runs the installed CLI; returns its exit code, its standard output and
# everything it printed.
function Invoke-Cli([string[]]$arguments) {
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    $lines = @(& $cli @arguments 2>&1)
    $code = $LASTEXITCODE
    $ErrorActionPreference = $previous
    $stdout = $lines | Where-Object { $_ -isnot [Management.Automation.ErrorRecord] } | ForEach-Object { "$_" }
    [pscustomobject]@{
        Code   = $code
        Stdout = ($stdout -join "`n")
        Output = (($lines | ForEach-Object { "$_" }) -join "`n")
    }
}

function Get-CompassService {
    Get-CimInstance Win32_Service -Filter "Name='$serviceName'"
}

function Test-OnMachinePath {
    $entries = [Environment]::GetEnvironmentVariable('Path', 'Machine') -split ';' | ForEach-Object { $_.Trim().TrimEnd('\') }
    @($entries | Where-Object { $_ -ieq $installDir }).Count -gt 0
}

function Get-Shortcut {
    Get-ChildItem -LiteralPath $programs -Recurse -Filter 'Compass.lnk' -ErrorAction SilentlyContinue | Select-Object -First 1
}

function Get-StartupEntry {
    (Get-ItemProperty -LiteralPath $runKey -Name $startupValue -ErrorAction SilentlyContinue).$startupValue
}

# Callers wrap it in @(): a single process comes back as itself, and Windows
# PowerShell 5.1 gives a CIM instance no Count.
function Get-LauncherProcess {
    @(Get-CimInstance Win32_Process -Filter "Name='compass-ui.exe'" | Where-Object { $_.ExecutablePath -ieq $launcher })
}

# The service's log lines, or none before it has written one.
function Get-ServiceLog {
    if (Test-Path -LiteralPath $log) { @(Get-Content -LiteralPath $log) } else { @() }
}

# Exit code 0: a match, and the index is complete.
function Wait-Complete([string]$what) {
    Wait-Until $what 300 { (Invoke-Cli @('compass-setup-probe', '--json')).Code -eq 0 }
}

$fixture = Join-Path ([IO.Path]::GetTempPath()) ('compass-setup-' + [guid]::NewGuid().ToString('N'))
$probe = Join-Path $fixture 'compass-setup-probe.txt'
try {
    New-Item -ItemType Directory -Force $fixture, $dataDir | Out-Null
    Set-Content -LiteralPath $probe -Value 'Found through the installed service'
    @{ roots = @($fixture) } | ConvertTo-Json | Set-Content -Encoding ascii (Join-Path $dataDir 'config.json')

    Step 'Silent install'
    $clock = [Diagnostics.Stopwatch]::StartNew()
    Invoke-Setup @('/S')
    Write-Output "   setup: $([math]::Round($clock.Elapsed.TotalSeconds, 1)) s"
    foreach ($file in @('compass.exe', 'compass-service.exe', 'compass-ui.exe', 'uninstall.exe')) {
        Assert (Test-Path -LiteralPath (Join-Path $installDir $file)) "$file is not in $installDir"
    }
    $service = Get-CompassService
    Assert ($null -ne $service) "the $serviceName service is not installed"
    Assert ($service.StartMode -eq 'Auto') "the service starts '$($service.StartMode)', not automatically"
    Assert ($service.StartName -eq 'LocalSystem') "the service runs as '$($service.StartName)', not LocalSystem"
    Assert ($service.PathName.TrimStart('"') -like "$installDir\compass-service.exe*") "the service runs $($service.PathName)"
    $waited = Wait-Until 'the service to run' 60 { (Get-CompassService).State -eq 'Running' }
    Write-Output "   service running after $waited s"
    Assert (Test-OnMachinePath) "$installDir is not on the machine PATH"
    $location = Get-EntryValue 'InstallLocation'
    Assert ($location -and $location.Trim('"').TrimEnd('\') -ieq $installDir) "the Installed apps entry names '$location'"
    $version = Get-EntryValue 'DisplayVersion'
    Assert ($version -and (Get-EntryValue 'CompassVersion') -eq $version) "the entry records version '$version' and completed '$(Get-EntryValue 'CompassVersion')'"
    $shortcut = Get-Shortcut
    Assert ($null -ne $shortcut) "no Compass shortcut under $programs"
    $aumid = (New-Object -ComObject Shell.Application).Namespace($shortcut.DirectoryName).ParseName($shortcut.Name).ExtendedProperty('System.AppUserModel.ID')
    Assert ($aumid -eq 'dev.compass.launcher') "the shortcut's AppUserModelID is '$aumid'"

    Step 'Installed CLI'
    $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
    $found = (Get-Command compass.exe -ErrorAction SilentlyContinue).Source
    Assert ($found -ieq $cli) "compass.exe on the PATH is '$found', not $cli"
    $status = Invoke-Cli @('status')
    Assert ($status.Code -eq 0 -and $status.Stdout) "``compass status`` exited with code $($status.Code): $($status.Output)"
    $waited = Wait-Complete 'the first scan to complete'
    Write-Output "   index complete after $waited s"
    $search = Invoke-Cli @('compass-setup-probe', '--json')
    Assert ($search.Code -eq 0) "the search exited with code $($search.Code): $($search.Output)"
    $paths = @(($search.Stdout | ConvertFrom-Json).entries | ForEach-Object { $_.path })
    Assert ($paths.Count -eq 1 -and $paths[0] -ieq $probe) "the search found '$($paths -join ', ')', not $probe"
    foreach ($command in @('install', 'uninstall')) {
        $refused = Invoke-Cli @('service', $command)
        Assert ($refused.Code -eq 2 -and $refused.Output -match 'setup program') "``compass service $command`` exited with code $($refused.Code): $($refused.Output)"
    }
    Assert ((Get-CompassService).State -eq 'Running') 'the service stopped after the refused commands'

    Step 'Installed launcher'
    Start-Process -FilePath $launcher -ArgumentList '--hidden' | Out-Null
    $expected = "`"$launcher`" --hidden"
    $waited = Wait-Until 'the launcher to write its startup entry' 60 { (Get-StartupEntry) -ieq $expected }
    Write-Output "   startup entry after $waited s"
    Assert (@(Get-LauncherProcess).Count -eq 1) 'the launcher is not running'

    Step 'Setup over the installation'
    $resumed = @(Get-ServiceLog | Where-Object { $_ -match $resumedAll }).Count
    $before = (Get-CompassService).ProcessId
    Invoke-Setup @('/S')
    $waited = Wait-Restarted 'the service to run again' $before
    Write-Output "   service running again after $waited s"
    Assert (@(Get-LauncherProcess).Count -eq 0) 'the setup left the launcher running'
    Assert ((Get-StartupEntry) -ieq $expected) "the startup entry is now '$(Get-StartupEntry)'"
    $null = Wait-Complete 'the index to be complete again'
    $lines = Get-ServiceLog
    Assert (@($lines | Where-Object { $_ -match $resumedAll }).Count -gt $resumed) "the service did not resume from its saved index: $(($lines | Where-Object { $_ -match 'not resuming' }) -join '; ')"

    Step 'Setup with a file it cannot replace'
    # Another program holds compass.exe open without sharing writes, as a
    # terminal running it or a scan can. The entry is set to an older
    # version, which a setup that stops while copying must leave as it is.
    Set-ItemProperty -LiteralPath $uninstallKey -Name DisplayVersion -Value '0.0.0'
    Set-ItemProperty -LiteralPath $uninstallKey -Name CompassVersion -Value '0.0.0'
    $before = (Get-CompassService).ProcessId
    $held = [IO.File]::Open($cli, 'Open', 'Read', 'Read')
    try {
        Invoke-Setup @('/S') 2
    }
    finally {
        $held.Dispose()
    }
    Assert ((Get-EntryValue 'DisplayVersion') -eq '0.0.0') "the failed setup recorded version '$(Get-EntryValue 'DisplayVersion')'"
    Assert ((Get-EntryValue 'CompassVersion') -eq '0.0.0') "the failed setup recorded a completed '$(Get-EntryValue 'CompassVersion')'"
    $waited = Wait-Restarted 'the failed setup to start the service again' $before
    Write-Output "   service running again after $waited s"
    $before = (Get-CompassService).ProcessId
    Invoke-Setup @('/S')
    Assert ((Get-EntryValue 'DisplayVersion') -eq $version) "the setup after the failed one recorded version '$(Get-EntryValue 'DisplayVersion')'"
    Assert ((Get-EntryValue 'CompassVersion') -eq $version) "the setup after the failed one recorded a completed '$(Get-EntryValue 'CompassVersion')'"
    $null = Wait-Restarted 'the service to run after the setup' $before
    $null = Wait-Complete 'the index to be complete after the setup'

    Step 'Silent uninstall'
    # As the uninstaller does for itself: run a copy outside the folder, in
    # place (`_?=`), so that the exit code is the uninstaller's and the copy
    # can delete uninstall.exe.
    $copy = Join-Path $fixture 'uninstall.exe'
    Copy-Item -LiteralPath (Join-Path $installDir 'uninstall.exe') $copy
    $process = Start-Process -FilePath $copy -ArgumentList @('/S', "_?=$installDir") -Wait -PassThru
    Assert ($process.ExitCode -eq 0) "the uninstaller exited with code $($process.ExitCode)"
    $null = Wait-Until 'the service to be deleted' 60 { $null -eq (Get-CompassService) }
    if (Test-Path -LiteralPath $installDir) {
        throw "$installDir is still there: $((Get-ChildItem -LiteralPath $installDir -Recurse -Name) -join ', ')"
    }
    Assert (-not (Test-OnMachinePath)) "$installDir is still on the machine PATH"
    Assert (-not (Test-Path -LiteralPath $uninstallKey)) 'the Installed apps entry is still there'
    Assert ($null -eq (Get-Shortcut)) 'the Compass shortcut is still there'
    Assert ($null -eq (Get-StartupEntry)) "the launcher's startup entry is still there"
    foreach ($file in @('config.json', 'index.db', 'logs\service.log')) {
        Assert (Test-Path -LiteralPath (Join-Path $dataDir $file)) "the uninstall did not keep $dataDir\$file"
    }
    Write-Output 'PASS: install, CLI and service, launcher startup entry, setup over the installation, setup with a file it cannot replace, uninstall'
}
catch {
    Write-Output "FAIL: $_"
    if (Test-Path -LiteralPath $log) {
        Write-Output "-- Last lines of $log"
        Get-Content -LiteralPath $log -Tail 40
    }
    throw
}
finally {
    Remove-Item -LiteralPath $fixture -Recurse -Force -ErrorAction SilentlyContinue
}
