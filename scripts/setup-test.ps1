param(
    [Parameter(Mandatory = $true)][string]$Setup,
    [switch]$Disposable
)
$ErrorActionPreference = 'Stop'
$setupPath = (Resolve-Path $Setup).Path
. (Join-Path $PSScriptRoot 'setup-common.ps1')
Assert-CleanMachine 'setup-test.ps1' $Disposable

$fixture = New-Fixture
$probe = Join-Path $fixture 'compass-setup-probe.txt'
try {
    Set-ServiceRoot $fixture

    Step 'Silent install'
    $clock = [Diagnostics.Stopwatch]::StartNew()
    Invoke-Setup $setupPath @('/S')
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
    Assert-ProbeFound $probe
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
    Invoke-Setup $setupPath @('/S')
    $waited = Wait-Restarted 'the service to run again' $before
    Write-Output "   service running again after $waited s"
    Assert (@(Get-LauncherProcess).Count -eq 0) 'the setup left the launcher running'
    Assert ((Get-StartupEntry) -ieq $expected) "the startup entry is now '$(Get-StartupEntry)'"
    $null = Wait-Complete 'the index to be complete again'
    $lines = Get-ServiceLog
    Assert (@($lines | Where-Object { $_ -match $resumedAll }).Count -gt $resumed) "the service did not resume from its saved index: $(($lines | Where-Object { $_ -match 'not resuming' }) -join '; ')"

    Step 'Setup with a file it cannot replace'
    # The entry is set to an older version, which a setup that stops while copying must leave as it is.
    Set-ItemProperty -LiteralPath $uninstallKey -Name DisplayVersion -Value '0.0.0'
    Set-ItemProperty -LiteralPath $uninstallKey -Name CompassVersion -Value '0.0.0'
    $before = (Get-CompassService).ProcessId
    $held = [IO.File]::Open($cli, 'Open', 'Read', 'Read')
    try {
        Invoke-Setup $setupPath @('/S') 2
    }
    finally {
        $held.Dispose()
    }
    Assert ((Get-EntryValue 'DisplayVersion') -eq '0.0.0') "the failed setup recorded version '$(Get-EntryValue 'DisplayVersion')'"
    Assert ((Get-EntryValue 'CompassVersion') -eq '0.0.0') "the failed setup recorded a completed '$(Get-EntryValue 'CompassVersion')'"
    $waited = Wait-Restarted 'the failed setup to start the service again' $before
    Write-Output "   service running again after $waited s"
    $before = (Get-CompassService).ProcessId
    Invoke-Setup $setupPath @('/S')
    Assert ((Get-EntryValue 'DisplayVersion') -eq $version) "the setup after the failed one recorded version '$(Get-EntryValue 'DisplayVersion')'"
    Assert ((Get-EntryValue 'CompassVersion') -eq $version) "the setup after the failed one recorded a completed '$(Get-EntryValue 'CompassVersion')'"
    $null = Wait-Restarted 'the service to run after the setup' $before
    $null = Wait-Complete 'the index to be complete after the setup'

    Step 'Silent uninstall'
    Invoke-Uninstall $fixture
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
    Write-Failure $_
    throw
}
finally {
    Remove-Item -LiteralPath $fixture -Recurse -Force -ErrorAction SilentlyContinue
}
