param(
    [Parameter(Mandatory = $true)][string]$Setup,
    [Parameter(Mandatory = $true)][string]$Previous,
    [switch]$Disposable
)
$ErrorActionPreference = 'Stop'
$setupPath = (Resolve-Path $Setup).Path
$previousPath = (Resolve-Path $Previous).Path
. (Join-Path $PSScriptRoot 'setup-common.ps1')
Assert-CleanMachine 'upgrade-test.ps1' $Disposable
$workspace = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$launcherDirs = @((Join-Path $env:APPDATA 'Compass'), (Join-Path $env:LOCALAPPDATA 'Compass'))
$expectedEntry = "`"$launcher`" --hidden"

function Get-SetupVersion([string]$path) {
    $version = (Get-Item -LiteralPath $path).VersionInfo.ProductVersion
    Assert ([bool]$version) "$path has no product version"
    $version.Trim()
}

function Get-Source([string]$ref, [string]$file) {
    if (-not $ref) { return Get-Content -Raw -LiteralPath (Join-Path $workspace $file) }
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    $text = @(git -C $workspace show "${ref}:$file" 2>$null) -join "`n"
    $code = $LASTEXITCODE
    $ErrorActionPreference = $previous
    Assert ($code -eq 0) "git cannot read $file at $ref; fetch the tag first (git fetch --no-tags --depth 1 origin refs/tags/${ref}:refs/tags/$ref)"
    $text
}

# What a saved index needs to be resumed by another version.
function Get-SavedIndexFormat([string]$ref) {
    $constants = [ordered]@{
        'crates/compass-service/src/windows/scanner.rs' = 'const RESUME_FORMAT: u32 = (\d+);'
        'crates/compass-core/src/store.rs'              = 'pub const SCHEMA_VERSION: i32 = (\d+);'
    }
    $values = foreach ($file in $constants.Keys) {
        $match = [regex]::Match((Get-Source $ref $file), $constants[$file])
        Assert $match.Success "$file has no '$($constants[$file])' at $(if ($ref) { $ref } else { 'the working tree' })"
        $match.Groups[1].Value
    }
    "resume format $($values[0]), schema $($values[1])"
}

function Get-ServiceVersion {
    $started = @(Get-ServiceLog | ForEach-Object { [regex]::Match($_, 'host starting \(version ([^,]+),') } | Where-Object Success)
    if ($started.Count) { $started[-1].Groups[1].Value }
}

function Assert-Installed([string]$version) {
    Assert ((Get-EntryValue 'DisplayVersion') -eq $version) "the Installed apps entry records version '$(Get-EntryValue 'DisplayVersion')', not $version"
    Assert ((Get-EntryValue 'CompassVersion') -eq $version) "the Installed apps entry records a completed '$(Get-EntryValue 'CompassVersion')', not $version"
    $cliVersion = (Invoke-Cli @('--version')).Stdout.Trim()
    Assert ($cliVersion -eq "compass $version") "compass.exe is '$cliVersion', not version $version"
    $uiVersion = (Get-Item -LiteralPath $launcher).VersionInfo.ProductVersion
    Assert ($uiVersion -eq $version) "compass-ui.exe is version '$uiVersion', not $version"
    Assert ((Get-ServiceVersion) -eq $version) "the service last started as version '$(Get-ServiceVersion)', not $version"
}

function Get-LauncherFile {
    foreach ($dir in $launcherDirs) {
        if (Test-Path -LiteralPath $dir) { Get-ChildItem -LiteralPath $dir -Recurse -File | ForEach-Object { $_.FullName } }
    }
}

function Test-HasDesktopShell {
    $session = Get-SessionId
    @(Get-Process explorer -ErrorAction SilentlyContinue | Where-Object { $_.SessionId -eq $session }).Count -gt 0
}

function Get-SessionId {
    [Diagnostics.Process]::GetCurrentProcess().SessionId
}

# A SYSTEM task runs in session 0, where no launcher can run: the launchers it ends belong to another session.
function Invoke-SetupInSessionZero([string]$path, [string[]]$arguments) {
    $name = 'CompassUpgradeTest'
    $notRun = 0x41303
    $busy = 0x41301
    $action = New-ScheduledTaskAction -Execute $path -Argument ($arguments -join ' ')
    $principal = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    Register-ScheduledTask -TaskName $name -Action $action -Principal $principal -Settings $settings -Force | Out-Null
    try {
        Start-ScheduledTask -TaskName $name
        $null = Wait-Until 'the setup to run in session 0' 300 {
            @($notRun, $busy) -notcontains (Get-ScheduledTaskInfo -TaskName $name).LastTaskResult
        }
        $code = (Get-ScheduledTaskInfo -TaskName $name).LastTaskResult
        Assert ($code -eq 0) "the setup run in session 0 exited with code $code"
    }
    finally {
        Unregister-ScheduledTask -TaskName $name -Confirm:$false
    }
}

function Test-Upgrade([string]$route, [string[]]$arguments, [switch]$inSessionZero) {
    Step "Install $oldVersion silently"
    Set-ServiceRoot $fixture
    Invoke-Setup $previousPath @('/S')
    $null = Wait-Until 'the service to run' 60 { (Get-CompassService).State -eq 'Running' }
    $waited = Wait-Complete 'the first scan to complete'
    Write-Output "   index complete after $waited s"
    Assert-Installed $oldVersion
    Assert-ProbeFound $probe

    Step "Start the $oldVersion launcher"
    Start-Process -FilePath $launcher -ArgumentList '--hidden' | Out-Null
    $null = Wait-Until 'the launcher to write its startup entry' 60 { (Get-StartupEntry) -ieq $expectedEntry }
    $running = @(Get-LauncherProcess | ForEach-Object { $_.ProcessId })
    Assert ($running.Count -eq 1) "$($running.Count) launchers are running, not 1"
    $launcherSession = (Get-Process -Id $running[0]).SessionId
    foreach ($dir in $launcherDirs) {
        New-Item -ItemType Directory -Force $dir | Out-Null
        Set-Content -LiteralPath (Join-Path $dir 'upgrade-test.txt') -Value 'Kept by an upgrade'
    }
    $kept = @(Get-LauncherFile)

    $setupSession = if ($inSessionZero) { 0 } else { Get-SessionId }
    Step "Upgrade to $newVersion $route (setup $($arguments -join ' ') in session $setupSession, launcher in session $launcherSession)"
    $resumed = @(Get-ServiceLog | Where-Object { $_ -match $resumedAll }).Count
    $before = (Get-CompassService).ProcessId
    $clock = [Diagnostics.Stopwatch]::StartNew()
    if ($inSessionZero) { Invoke-SetupInSessionZero $setupPath $arguments } else { Invoke-Setup $setupPath $arguments }
    Write-Output "   setup: $([math]::Round($clock.Elapsed.TotalSeconds, 1)) s"
    $null = Wait-Restarted 'the service to run again' $before
    $waited = Wait-Complete 'the index to be complete again'
    Write-Output "   index complete after $waited s"
    Assert-Installed $newVersion
    Assert-ProbeFound $probe
    $lines = Get-ServiceLog
    if ($resumes) {
        Assert (@($lines | Where-Object { $_ -match $resumedAll }).Count -gt $resumed) "the service did not resume from the saved index: $(($lines | Where-Object { $_ -match 'not resuming' }) -join '; ')"
    }
    $left = @(Get-LauncherProcess | Where-Object { $running -contains $_.ProcessId })
    Assert ($left.Count -eq 0) "the setup left the $oldVersion launcher running"
    if ($arguments -contains '/R') {
        if (Test-HasDesktopShell) {
            $waited = Wait-Until 'the setup to start the new launcher' 60 { @(Get-LauncherProcess).Count -eq 1 }
            Write-Output "   launcher started again after $waited s"
        }
        else {
            Write-Output '   not checked: the launcher that /R starts, since no desktop shell runs in this session'
        }
    }
    Assert ((Get-StartupEntry) -ieq $expectedEntry) "the startup entry is now '$(Get-StartupEntry)'"
    $lost = @($kept | Where-Object { -not (Test-Path -LiteralPath $_) })
    Assert ($lost.Count -eq 0) "the upgrade deleted the launcher's $($lost -join ', ')"

    Step 'Uninstall, and delete the data'
    Invoke-Uninstall $fixture
    Remove-Item -LiteralPath $dataDir -Recurse -Force
    foreach ($dir in $launcherDirs) { Remove-Item -LiteralPath (Join-Path $dir 'upgrade-test.txt') -Force }
}

$oldVersion = Get-SetupVersion $previousPath
$newVersion = Get-SetupVersion $setupPath
$oldFormat = Get-SavedIndexFormat "v$oldVersion"
$newFormat = Get-SavedIndexFormat ''
$resumes = $oldFormat -eq $newFormat
Write-Output "Upgrading $oldVersion ($oldFormat) to $newVersion ($newFormat)"
if (-not $resumes) { Write-Output '   the saved index format changed: the upgraded service rebuilds it, and its resume is not checked' }

$fixture = New-Fixture
$probe = Join-Path $fixture 'compass-setup-probe.txt'
try {
    Test-Upgrade 'silently, from session 0' @('/S') -inSessionZero
    Test-Upgrade 'as the updater does' @('/P', '/UPDATE', '/R')
    Write-Output "PASS: upgrades from $oldVersion to $newVersion, silently from session 0 and as the updater runs the setup"
}
catch {
    Write-Failure $_
    throw
}
finally {
    Remove-Item -LiteralPath $fixture -Recurse -Force -ErrorAction SilentlyContinue
}
