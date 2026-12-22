param(
    [Parameter(Mandatory = $true)][string]$Setup,
    [Parameter(Mandatory = $true)][string]$Candidate,
    [Parameter(Mandatory = $true)][string]$Previous,
    [switch]$RequireNewer,
    [switch]$Disposable
)
$ErrorActionPreference = 'Stop'
$setupPath = (Resolve-Path $Setup).Path
$candidateDir = (Resolve-Path $Candidate).Path
$previousPath = (Resolve-Path $Previous).Path
. (Join-Path $PSScriptRoot 'setup-common.ps1')
Assert-CleanMachine 'upgrade-test.ps1' $Disposable
$workspace = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$payload = @('compass.exe', 'compass-service.exe', 'compass-ui.exe')
$launcherDirs = @((Join-Path $env:APPDATA 'Compass'), (Join-Path $env:LOCALAPPDATA 'Compass'))
$sentinelName = 'upgrade-test.txt'
$expectedEntry = "`"$launcher`" --hidden"
$approvedSubKey = 'Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run'
$approvedKey = "HKCU:\$approvedSubKey"

function Get-SetupVersion([string]$path) {
    $version = (Get-Item -LiteralPath $path).VersionInfo.ProductVersion
    Assert ([bool]$version) "$path has no product version"
    $version.Trim()
}

function Test-Newer([string]$candidate, [string]$latest) {
    $pattern = '^(\d+)\.(\d+)\.(\d+)(-[0-9A-Za-z.-]+)?\z'
    $new = [regex]::Match($candidate, $pattern)
    $old = [regex]::Match($latest, $pattern)
    Assert ($new.Success -and $old.Success) "'$candidate' or '$latest' is not a semantic version without build metadata"
    Assert (-not $old.Groups[4].Success) "the latest release, $latest, is a pre-release"
    for ($part = 1; $part -le 3; $part++) {
        $difference = [decimal]$new.Groups[$part].Value - [decimal]$old.Groups[$part].Value
        if ($difference) { return $difference -gt 0 }
    }
    $false
}

function Get-Source([string]$ref, [string[]]$candidates) {
    $names = $candidates -join ' or '
    if (-not $ref) {
        $file = $candidates | Where-Object { Test-Path -LiteralPath (Join-Path $workspace $_) } | Select-Object -First 1
        Assert ([bool]$file) "the working tree has no $names"
        return Get-Content -Raw -LiteralPath (Join-Path $workspace $file)
    }
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    foreach ($file in $candidates) {
        $text = @(git -C $workspace show "${ref}:$file" 2>$null) -join "`n"
        $code = $LASTEXITCODE
        if ($code -eq 0) { break }
    }
    $ErrorActionPreference = $previous
    Assert ($code -eq 0) "git cannot read $names at $ref; fetch the tag first (git fetch --no-tags --depth 1 origin refs/tags/${ref}:refs/tags/$ref)"
    $text
}

function Get-SavedIndexFormat([string]$ref) {
    # Versions up to 1.2.0 have the scanner under windows/.
    $scanner = @('crates/compass-service/src/scanner.rs', 'crates/compass-service/src/windows/scanner.rs')
    $store = @('crates/compass-core/src/store.rs')
    $constants = @(
        @($scanner, 'const RESUME_FORMAT: u32 = (\d+);'),
        @($store, 'pub const SCHEMA_VERSION: i32 = (\d+);')
    )
    $values = foreach ($constant in $constants) {
        $candidates, $pattern = $constant
        $match = [regex]::Match((Get-Source $ref $candidates), $pattern)
        Assert $match.Success "$($candidates -join ' or ') has no '$pattern' at $(if ($ref) { $ref } else { 'the working tree' })"
        $match.Groups[1].Value
    }
    "resume format $($values[0]), schema $($values[1])"
}

function Get-PayloadHash([string]$dir) {
    $hashes = [ordered]@{}
    foreach ($file in $payload) {
        $path = Join-Path $dir $file
        Assert (Test-Path -LiteralPath $path) "$file is not in $dir"
        $hashes[$file] = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash
    }
    $hashes
}

# Tauri packs a copy of the launcher whose bundle type says NSIS; the build's own says unknown.
function Get-BundledLauncherHash([string]$path) {
    $bytes = [IO.File]::ReadAllBytes($path)
    $text = [Text.Encoding]::GetEncoding(28591).GetString($bytes)
    $marker = '__TAURI_BUNDLE_TYPE_VAR_'
    $at = $text.IndexOf($marker, [StringComparison]::Ordinal)
    $unknown = $at -ge 0 -and $text.Substring($at + $marker.Length, 3) -ceq 'UNK'
    Assert ($unknown -and $text.IndexOf($marker, $at + 1, [StringComparison]::Ordinal) -lt 0) "$path does not hold exactly one Tauri bundle type, unknown"
    [Text.Encoding]::ASCII.GetBytes('NSS').CopyTo($bytes, $at + $marker.Length)
    $sha = [Security.Cryptography.SHA256]::Create()
    try { [BitConverter]::ToString($sha.ComputeHash($bytes)).Replace('-', '') } finally { $sha.Dispose() }
}

function Get-CandidateHash {
    $hashes = Get-PayloadHash $candidateDir
    $hashes['compass-ui.exe'] = Get-BundledLauncherHash (Join-Path $candidateDir 'compass-ui.exe')
    $hashes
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

function Get-StartupApproval {
    $value = (Get-ItemProperty -LiteralPath $approvedKey -Name $startupValue -ErrorAction SilentlyContinue).$startupValue
    if ($value) { [BitConverter]::ToString($value) }
}

# What Task Manager writes when the entry is switched off; the launcher never writes it, so a restarted launcher cannot restore it.
function Set-StartupSwitchedOff {
    [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($approvedSubKey).Dispose()
    $disabled = [byte[]](@(3, 0, 0, 0) + [BitConverter]::GetBytes([DateTime]::UtcNow.ToFileTimeUtc()))
    New-ItemProperty -LiteralPath $approvedKey -Name $startupValue -PropertyType Binary -Value $disabled -Force | Out-Null
    Get-StartupApproval
}

function Get-LauncherFile {
    foreach ($dir in $launcherDirs) {
        if (Test-Path -LiteralPath $dir) { Get-ChildItem -LiteralPath $dir -Recurse -File | ForEach-Object { $_.FullName } }
    }
}

function Get-SessionId {
    [Diagnostics.Process]::GetCurrentProcess().SessionId
}

function Test-HasDesktopShell {
    $session = Get-SessionId
    @(Get-Process explorer -ErrorAction SilentlyContinue | Where-Object { $_.SessionId -eq $session }).Count -gt 0
}

# A SYSTEM task runs in session 0, where no launcher can run: the launchers it ends belong to another session.
function Invoke-SetupInSessionZero([string]$path, [string[]]$arguments) {
    $name = 'CompassUpgradeTest-' + [guid]::NewGuid().ToString('N')
    $notRun = 0x41303
    $busy = 0x41301
    $action = New-ScheduledTaskAction -Execute $path -Argument ($arguments -join ' ')
    $principal = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    Register-ScheduledTask -TaskName $name -Action $action -Principal $principal -Settings $settings | Out-Null
    try {
        Start-ScheduledTask -TaskName $name
        $null = Wait-Until "the setup ($($arguments -join ' ')) to finish in session 0" $setupTimeout {
            (Get-ScheduledTask -TaskName $name).State -ne 'Running' -and
            @($notRun, $busy) -notcontains (Get-ScheduledTaskInfo -TaskName $name).LastTaskResult
        }
        $code = (Get-ScheduledTaskInfo -TaskName $name).LastTaskResult
        Assert ($code -eq 0) "the setup run in session 0 exited with code $code"
    }
    finally {
        if ((Get-ScheduledTask -TaskName $name).State -eq 'Running') { Stop-ScheduledTask -TaskName $name }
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
    $previousHashes = Get-PayloadHash $installDir
    $sameFiles = @($payload | Where-Object { $previousHashes[$_] -eq $candidateHashes[$_] })
    if ($sameFiles.Count) { Write-Output "   $($sameFiles -join ', ') of $oldVersion already match the candidate: the upgrade cannot be told apart for them" }

    Step "Start the $oldVersion launcher"
    Start-Process -FilePath $launcher -ArgumentList '--hidden' | Out-Null
    $null = Wait-Until 'the launcher to write its startup entry' 60 { (Get-StartupEntry) -ieq $expectedEntry }
    $running = @(Get-LauncherProcess | ForEach-Object { $_.ProcessId })
    Assert ($running.Count -eq 1) "$($running.Count) launchers are running, not 1"
    $launcherSession = (Get-Process -Id $running[0]).SessionId
    $approval = Set-StartupSwitchedOff
    $sentinel = 'Kept by an upgrade ' + [guid]::NewGuid().ToString('N')
    foreach ($dir in $launcherDirs) {
        New-Item -ItemType Directory -Force $dir | Out-Null
        Set-Content -LiteralPath (Join-Path $dir $sentinelName) -Value $sentinel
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
    $installed = Get-PayloadHash $installDir
    $stale = @($payload | Where-Object { $installed[$_] -ne $candidateHashes[$_] })
    Assert ($stale.Count -eq 0) "the installed $($stale -join ', ') differ from the candidate's"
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
    Assert ((Get-StartupApproval) -eq $approval) "the startup entry's switched-off state is now '$(Get-StartupApproval)', not $approval"
    $lost = @($kept | Where-Object { -not (Test-Path -LiteralPath $_) })
    Assert ($lost.Count -eq 0) "the upgrade deleted the launcher's $($lost -join ', ')"
    foreach ($dir in $launcherDirs) {
        $text = (Get-Content -Raw -LiteralPath (Join-Path $dir $sentinelName)).Trim()
        Assert ($text -eq $sentinel) "the upgrade changed $dir\$sentinelName"
    }

    Step 'Uninstall, and delete the data'
    Invoke-Uninstall $fixture
    Remove-Item -LiteralPath $dataDir -Recurse -Force
    Remove-ItemProperty -LiteralPath $approvedKey -Name $startupValue -ErrorAction SilentlyContinue
    foreach ($dir in $launcherDirs) { Remove-Item -LiteralPath (Join-Path $dir $sentinelName) -Force }
}

$oldVersion = Get-SetupVersion $previousPath
$newVersion = Get-SetupVersion $setupPath
if ($RequireNewer) {
    Assert (Test-Newer $newVersion $oldVersion) "$newVersion is not newer than the latest release, ${oldVersion}: its setup would reinstall or downgrade what installed copies have"
}
$candidateHashes = Get-CandidateHash
$oldFormat = Get-SavedIndexFormat "v$oldVersion"
$newFormat = Get-SavedIndexFormat ''
$resumes = $oldFormat -eq $newFormat
Write-Output "Upgrading $oldVersion ($oldFormat) to $newVersion ($newFormat)"
if ($oldVersion -eq $newVersion) { Write-Output '   the same version: a reinstall over the release, told apart from it by the programs'' hashes' }
if (-not $resumes) { Write-Output '   the saved index format changed: the upgraded service rebuilds it, and its resume is not checked' }

try {
    $fixture = New-Fixture
    $probe = Join-Path $fixture 'compass-setup-probe.txt'
    Test-Upgrade 'silently, from session 0' @('/S') -inSessionZero
    Test-Upgrade 'as the updater does' @('/P', '/UPDATE', '/R')
    Write-Output "PASS: upgrades from $oldVersion to $newVersion, silently from session 0 and as the updater runs the setup"
}
catch {
    Write-Failure $_
    throw
}
finally {
    Remove-Fixture
}
