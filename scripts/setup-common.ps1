$serviceName = 'CompassIndexService'
$installDir = Join-Path $env:ProgramFiles 'Compass'
$dataDir = Join-Path $env:ProgramData 'Compass'
$log = Join-Path $dataDir 'logs\service.log'
$resumedAll = 'resumed (\d+) of \1 volumes from the saved index'
$cli = Join-Path $installDir 'compass.exe'
$launcher = Join-Path $installDir 'compass-ui.exe'
$uninstallKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Compass'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$startupValue = 'dev.compass.launcher'
$programs = Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs'

function Assert-CleanMachine([string]$script, [bool]$disposable) {
    if (-not $disposable) {
        throw "$script installs the Compass service and changes the machine PATH; run it only on a disposable machine, with -Disposable"
    }
    $principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw "$script needs an elevated session"
    }
    if ((Get-Service $serviceName -ErrorAction SilentlyContinue) -or (Test-Path $installDir) -or (Test-Path $dataDir)) {
        throw "Compass is already on this machine ($installDir or $dataDir, or the service); use a clean machine"
    }
}

function Step([string]$text) { Write-Output "-- $text" }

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

$setupTimeout = 300

# Not Start-Process -Wait, which also waits for the launcher that /R starts.
function Invoke-Setup([string]$path, [string[]]$arguments, [int]$expected = 0) {
    $process = Start-Process -FilePath $path -ArgumentList $arguments -PassThru
    # Reading the handle before the exit keeps the exit code readable afterwards.
    $null = $process.Handle
    if (-not $process.WaitForExit($setupTimeout * 1000)) {
        $process.Kill()
        throw "the setup ($($arguments -join ' ')) did not finish in $setupTimeout s; it may be waiting on a question"
    }
    Assert ($process.ExitCode -eq $expected) "the setup exited with code $($process.ExitCode), not $expected"
}

function Get-EntryValue([string]$name) {
    (Get-ItemProperty -LiteralPath $uninstallKey -Name $name -ErrorAction SilentlyContinue).$name
}

function Get-CompassService {
    Get-CimInstance Win32_Service -Filter "Name='$serviceName'"
}

function Wait-Restarted([string]$what, $before) {
    Wait-Until $what 60 {
        $now = Get-CompassService
        $now.State -eq 'Running' -and $now.ProcessId -ne $before
    }
}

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

# Callers wrap it in @(): Windows PowerShell 5.1 gives a single CIM instance no Count.
function Get-LauncherProcess {
    @(Get-CimInstance Win32_Process -Filter "Name='compass-ui.exe'" | Where-Object { $_.ExecutablePath -ieq $launcher })
}

function Get-ServiceLog {
    if (Test-Path -LiteralPath $log) { @(Get-Content -LiteralPath $log) } else { @() }
}

function Wait-Complete([string]$what) {
    Wait-Until $what 300 { (Invoke-Cli @('compass-setup-probe', '--json')).Code -eq 0 }
}

function Assert-ProbeFound([string]$probe) {
    $search = Invoke-Cli @('compass-setup-probe', '--json')
    Assert ($search.Code -eq 0) "the search exited with code $($search.Code): $($search.Output)"
    $paths = @(($search.Stdout | ConvertFrom-Json).entries | ForEach-Object { $_.path })
    Assert ($paths.Count -eq 1 -and $paths[0] -ieq $probe) "the search found '$($paths -join ', ')', not $probe"
}

function Invoke-Diskpart([string[]]$commands) {
    $file = Join-Path ([IO.Path]::GetTempPath()) ('compass-diskpart-' + [guid]::NewGuid().ToString('N'))
    try {
        Set-Content -LiteralPath "$file.txt" -Value $commands -Encoding ascii
        $process = Start-Process diskpart.exe -ArgumentList "/s `"$file.txt`"" -NoNewWindow -PassThru -RedirectStandardOutput "$file.log"
        $null = $process.Handle
        if (-not $process.WaitForExit(120000)) {
            $process.Kill()
            $null = $process.WaitForExit(10000)
            throw 'diskpart did not finish in 120 s'
        }
        Assert ($process.ExitCode -eq 0) "diskpart exited with code $($process.ExitCode): $((Get-Content -LiteralPath "$file.log") -join ' ')"
    }
    finally {
        Remove-Item -LiteralPath "$file.txt", "$file.log" -Force -ErrorAction SilentlyContinue
    }
}

# A first scan reads the whole MFT of its root's volume, a minute on a runner's system drive: the fixture gets a volume of its own.
function New-Fixture {
    $script:fixtureImage = Join-Path ([IO.Path]::GetTempPath()) ('compass-setup-' + [guid]::NewGuid().ToString('N') + '.vhdx')
    Invoke-Diskpart @(
        "create vdisk file=`"$script:fixtureImage`" maximum=64 type=expandable",
        "select vdisk file=`"$script:fixtureImage`"",
        'attach vdisk',
        'create partition primary',
        'format fs=ntfs quick label=CompassTest',
        'assign')
    $volumes = @(Get-DiskImage -ImagePath $script:fixtureImage | Get-Disk | Get-Partition | Get-Volume |
        Where-Object { $_.DriveLetter -and $_.FileSystem -eq 'NTFS' })
    Assert ($volumes.Count -eq 1) "the fixture's disk image has $($volumes.Count) lettered NTFS volumes, not 1"
    $fixture = "$($volumes[0].DriveLetter):\fixture"
    New-Item -ItemType Directory -Force $fixture | Out-Null
    Set-Content -LiteralPath (Join-Path $fixture 'compass-setup-probe.txt') -Value 'Found through the installed service'
    $fixture
}

function Remove-Fixture {
    $image = $script:fixtureImage
    if (-not $image -or -not (Test-Path -LiteralPath $image)) { return }
    try {
        if ((Get-DiskImage -ImagePath $image).Attached) { Dismount-DiskImage -ImagePath $image | Out-Null }
        Remove-Item -LiteralPath $image -Force
    }
    catch {
        Write-Warning "the fixture's disk image $image is left behind: $_"
    }
}

function Set-ServiceRoot([string]$fixture) {
    New-Item -ItemType Directory -Force $dataDir | Out-Null
    @{ roots = @($fixture) } | ConvertTo-Json | Set-Content -Encoding ascii (Join-Path $dataDir 'config.json')
}

# A copy run in place (`_?=`): its exit code is the uninstaller's, and it can delete uninstall.exe.
function Invoke-Uninstall([string]$fixture) {
    $copy = Join-Path $fixture 'uninstall.exe'
    Copy-Item -Force -LiteralPath (Join-Path $installDir 'uninstall.exe') $copy
    $process = Start-Process -FilePath $copy -ArgumentList @('/S', "_?=$installDir") -Wait -PassThru
    Assert ($process.ExitCode -eq 0) "the uninstaller exited with code $($process.ExitCode)"
    $null = Wait-Until 'the service to be deleted' 60 { $null -eq (Get-CompassService) }
    Remove-Item -LiteralPath $copy -Force
}

function Write-Failure($failure) {
    Write-Output "FAIL: $failure"
    if (Test-Path -LiteralPath $log) {
        Write-Output "-- Last lines of $log"
        Get-Content -LiteralPath $log -Tail 40
    }
}
