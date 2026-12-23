param(
    [string]$Pipe = '',
    [int]$Port = 9333,
    [switch]$RealCatalog,
    [switch]$Hidden
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..\..\..").Path
$test = Join-Path $root '.tools\ui-test'
$fixture = Join-Path $test 'fixture'
& "$PSScriptRoot\stop.ps1"

function Get-PortListeners([int]$Port) {
    try {
        Get-NetTCPConnection -State Listen -LocalPort $Port -ErrorAction Stop |
            Where-Object { $_.LocalAddress -in '127.0.0.1', '0.0.0.0', '::' } |
            ForEach-Object { $_.OwningProcess } | Sort-Object -Unique
    } catch {
        if ($_.FullyQualifiedErrorId -notlike 'CmdletizationQuery_NotFound*') { throw }
    }
}

function Format-Processes([int[]]$Ids) {
    ($Ids | ForEach-Object {
        $process = Get-Process -Id $_ -ErrorAction SilentlyContinue
        "$(if ($process) { $process.ProcessName } else { 'a process' }) ($_)"
    }) -join ', '
}

# A launcher just stopped leaves its WebView2 processes closing for a moment.
$clock = [Diagnostics.Stopwatch]::StartNew()
while ($busy = Get-PortListeners $Port) {
    if ($clock.Elapsed.TotalSeconds -ge 10) {
        throw "port $Port is still in use after 10 s, by $(Format-Processes $busy): close it or choose another -Port"
    }
    Start-Sleep -Milliseconds 200
}

if (-not (Test-Path $fixture)) {
    $folders = 'Documents', 'Projects\alpha\src', 'Projects\node_modules\pkg', 'Start Menu\Programs'
    $folders | ForEach-Object { New-Item -ItemType Directory -Force (Join-Path $fixture $_) | Out-Null }
    $files = 'Documents\notes.txt', 'Documents\report.pdf', 'Documents\Q3 report.docx', 'Documents\photo.png',
        'Documents\archive.zip', 'Documents\hidden-notes.txt', 'Projects\alpha\Cargo.toml',
        'Projects\alpha\package.json', 'Projects\alpha\src\main.rs', 'Projects\alpha\src\index.ts',
        'Projects\alpha\src\types.d.ts', 'Projects\node_modules\pkg\index.js'
    $files += 1..60 | ForEach-Object { "Documents\note-$_.txt" }
    $files | ForEach-Object { Set-Content -LiteralPath (Join-Path $fixture $_) -Value 'x' }
    (Get-Item -LiteralPath (Join-Path $fixture 'Documents\hidden-notes.txt')).Attributes = 'Hidden'
    Copy-Item "$env:SystemRoot\System32\notepad.exe" (Join-Path $fixture 'Projects\alpha\notepad-copy.exe')
    $shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path $fixture 'Start Menu\Programs\Notepad Copy.lnk'))
    $shortcut.TargetPath = Join-Path $fixture 'Projects\alpha\notepad-copy.exe'
    $shortcut.Save()
}
function Get-SettingXml([string]$Font, [int]$Glyph, [string]$Nodes, [string]$Name, [string]$Words) {
    "<SearchableContent><ApplicationInformation><FontFamily>$Font</FontFamily><Glyph>$([char]$Glyph)</Glyph></ApplicationInformation>" +
    "<SettingIdentity><SettingPaths><Path>$Nodes</Path></SettingPaths></SettingIdentity>" +
    "<SettingInformation><Description>$Name</Description><HighKeywords>$Words</HighKeywords></SettingInformation></SearchableContent>"
}
$page = '<Node Type="Page">SettingsPagePCSystemDisplay</Node>'
$xml = '<PCSettings>' +
    (Get-SettingXml 'Settings Fluent Icons' 0xE770 $page 'Lamp settings' 'brightness') +
    (Get-SettingXml 'Segoe Fluent Icons' 0xE793 "$page<Node Type=""Setting"">Fixture_Lamp</Node>" 'Lamp colour' 'warmth;dusk') +
    '</PCSettings>'
[IO.File]::WriteAllText((Join-Path $fixture 'Start Menu\Programs\AllSystemSettings_fixture.xml'), $xml)
New-Item -ItemType Directory -Force (Join-Path $test 'data'), (Join-Path $test 'bin') | Out-Null

$env:COMPASS_UI_CATALOG_FOLDER = ''
if ($Pipe -eq '' -and -not $RealCatalog) {
    $env:COMPASS_UI_CATALOG_FOLDER = Join-Path $fixture 'Start Menu\Programs'
}
function Get-Body([string]$Url, [int]$Milliseconds) {
    Add-Type -AssemblyName System.Net.Http
    $handler = New-Object System.Net.Http.HttpClientHandler
    $handler.UseProxy = $false
    $client = New-Object System.Net.Http.HttpClient $handler
    try {
        # Invoke-RestMethod's -TimeoutSec stops counting once the headers are in.
        $request = $client.GetStringAsync($Url)
        if (-not $request.Wait($Milliseconds)) { throw "$Url did not answer within $Milliseconds ms" }
        $request.Result
    } finally {
        $client.Dispose()
    }
}

function Wait-DevToolsPage([System.Diagnostics.Process]$Launcher, [int]$Port, [int]$Seconds) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    for (;;) {
        if ($Launcher.HasExited) {
            throw "the launcher exited at once (exit $($Launcher.ExitCode)): is another launcher running? Quit it first"
        }
        $left = $Seconds - $clock.Elapsed.TotalSeconds
        if ($left -le 0) { throw "the launcher's DevTools page did not appear on port $Port within $Seconds s" }
        $listeners = @(Get-PortListeners $Port)
        if ($listeners.Count -gt 0) {
            $foreign = @($listeners | Where-Object {
                (Get-CimInstance Win32_Process -Filter "ProcessId = $_" -ErrorAction SilentlyContinue).ParentProcessId -ne $Launcher.Id
            })
            if ($foreign.Count -gt 0) {
                throw "port $Port is served by $(Format-Processes $foreign), not by the launcher started now ($($Launcher.Id))"
            }
            $left = $Seconds - $clock.Elapsed.TotalSeconds
            if ($left -le 0) { continue }
            try {
                $targets = ConvertFrom-Json (Get-Body "http://127.0.0.1:$Port/json" ([int][Math]::Ceiling($left * 1000)))
                $inTime = $clock.Elapsed.TotalSeconds -lt $Seconds
                if ($inTime -and @($targets | Where-Object { $_.type -eq 'page' }).Count -gt 0) { return }
            } catch {
            }
        }
        Start-Sleep -Milliseconds 200
    }
}

$release = Join-Path $root 'target\release\compass-ui.exe'
$image = [IO.File]::ReadAllBytes($release)
# A launcher built before the variable existed would use, and Clear history would delete, the developer's own history.
if (-not [Text.Encoding]::ASCII.GetString($image).Contains('COMPASS_UI_HISTORY_FILE')) {
    throw "$release does not know COMPASS_UI_HISTORY_FILE, so it would use your own history: rebuild it"
}

$started = [ordered]@{}
try {
    if ($Pipe -eq '') {
        $Pipe = '\\.\pipe\Compass.UiTest'
        $env:COMPASS_DATA_DIR = Join-Path $test 'data'
        $env:COMPASS_ROOTS = $fixture
        $env:COMPASS_PIPE_NAME = $Pipe
        $started['host'] = Start-Process -FilePath (Join-Path $root 'target\release\compass-service.exe') -ArgumentList '--foreground' `
            -WindowStyle Hidden -PassThru -RedirectStandardOutput "$test\host-out.log" -RedirectStandardError "$test\host-err.log"
        Set-Content -LiteralPath "$test\host.pid" -Value $started['host'].Id -Encoding ascii
    }
    # A copy, so that a rebuild can replace the executable while it runs: the bytes checked above, not the file again.
    [IO.File]::WriteAllBytes((Join-Path $test 'bin\compass-ui.exe'), $image)
    Copy-Item (Join-Path $root 'target\release\WebView2Loader.dll') "$test\bin\" -Force -ErrorAction SilentlyContinue
    $env:COMPASS_PIPE_NAME = $Pipe
    $env:COMPASS_UI_STAY_OPEN = '1'
    # WebView2 no longer applies WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS over wry's arguments, so the launcher opens the port itself.
    $env:COMPASS_UI_DEVTOOLS_PORT = "$Port"
    $history = Join-Path $test 'ui-history.json'
    foreach ($file in $history, "$history.opened.json") {
        if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file -Force }
    }
    # Only the launcher gets it: a launcher started later from this session must keep the real history.
    $ownHistory = $env:COMPASS_UI_HISTORY_FILE
    $env:COMPASS_UI_HISTORY_FILE = $history
    try {
        $arguments = @{}
        if ($Hidden) { $arguments.ArgumentList = '--hidden' }
        $launcher = Start-Process -FilePath "$test\bin\compass-ui.exe" -PassThru @arguments
    } finally {
        $env:COMPASS_UI_HISTORY_FILE = $ownHistory
    }
    $started['ui'] = $launcher
    # Windows PowerShell reads the exit code only if the handle was opened while the process ran.
    $null = $launcher.Handle
    Set-Content -LiteralPath "$test\ui.pid" -Value $launcher.Id -Encoding ascii
    Wait-DevToolsPage $launcher $Port 20
} catch {
    $failure = $_
    # By the processes started, not the pid files, whose writing may be what failed. A host given by -Pipe is left running.
    foreach ($name in @($started.Keys)) {
        $process = $started[$name]
        try {
            try { $process.Kill() } catch { if (-not $process.HasExited) { throw } }
            if (-not $process.WaitForExit(10000)) { throw 'it did not exit within 10 s' }
            Remove-Item -LiteralPath "$test\$name.pid" -ErrorAction SilentlyContinue
        } catch {
            Write-Warning "could not stop $name ($($process.Id)): $_"
        }
    }
    throw $failure
}
$catalog = if (-not [string]::IsNullOrEmpty($env:COMPASS_UI_CATALOG_FOLDER)) { 'the fixture catalog' } else { "this machine's catalog" }
"launcher $($launcher.Id) on $Pipe, DevTools port $Port, $catalog, a fresh history"
