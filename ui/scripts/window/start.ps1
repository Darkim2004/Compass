# Starts what the window scripts in this folder need, under .tools\ui-test:
# a small fixture tree, a foreground index host on it, and the release
# launcher with its DevTools port open and COMPASS_UI_STAY_OPEN set (the
# window then stays open without the keyboard focus). `stop.ps1` ends both.
#
#   ui\node_modules\.bin\tauri build --no-bundle      (from the repository root)
#   cargo build --release -p compass-service -p compass-cli
#   powershell -ExecutionPolicy Bypass -File ui\scripts\window\start.ps1
#   node ui\scripts\window\check-window.mjs
#
# -Pipe: use a host that is already running on that pipe (a real index, for
# bench.mjs) instead of starting the fixture host.
#
# With the fixture host, the launcher's app catalog is the fixture's Start Menu
# folder alone (COMPASS_UI_CATALOG_FOLDER), so the checks do not depend on the
# applications this machine has installed (#56). -RealCatalog keeps the
# machine's catalog; so does -Pipe, whose real index goes with it.
param(
    [string]$Pipe = '',
    [int]$Port = 9333,
    [switch]$RealCatalog
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..\..\..").Path
$test = Join-Path $root '.tools\ui-test'
$fixture = Join-Path $test 'fixture'
& "$PSScriptRoot\stop.ps1"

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
    # An application and its Start Menu shortcut, for ranking and shell icons.
    Copy-Item "$env:SystemRoot\System32\notepad.exe" (Join-Path $fixture 'Projects\alpha\notepad-copy.exe')
    $shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path $fixture 'Start Menu\Programs\Notepad Copy.lnk'))
    $shortcut.TargetPath = Join-Path $fixture 'Projects\alpha\notepad-copy.exe'
    $shortcut.Save()
}
New-Item -ItemType Directory -Force (Join-Path $test 'data'), (Join-Path $test 'bin') | Out-Null

$env:COMPASS_UI_CATALOG_FOLDER = ''
if ($Pipe -eq '' -and -not $RealCatalog) {
    $env:COMPASS_UI_CATALOG_FOLDER = Join-Path $fixture 'Start Menu\Programs'
}
if ($Pipe -eq '') {
    $Pipe = '\\.\pipe\Compass.UiTest'
    $env:COMPASS_DATA_DIR = Join-Path $test 'data'
    $env:COMPASS_ROOTS = $fixture
    $env:COMPASS_PIPE_NAME = $Pipe
    $hostProcess = Start-Process -FilePath (Join-Path $root 'target\release\compass-service.exe') -ArgumentList '--foreground' `
        -WindowStyle Hidden -PassThru -RedirectStandardOutput "$test\host-out.log" -RedirectStandardError "$test\host-err.log"
    Set-Content -LiteralPath "$test\host.pid" -Value $hostProcess.Id -Encoding ascii
}

# A copy, so that a rebuild can replace the executable while this one runs.
Copy-Item (Join-Path $root 'target\release\compass-ui.exe') "$test\bin\" -Force
Copy-Item (Join-Path $root 'target\release\WebView2Loader.dll') "$test\bin\" -Force -ErrorAction SilentlyContinue
$env:COMPASS_PIPE_NAME = $Pipe
$env:COMPASS_UI_STAY_OPEN = '1'
# The launcher opens the port itself: WebView2 no longer applies
# WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS over the arguments wry passes (#9).
$env:COMPASS_UI_DEVTOOLS_PORT = "$Port"
$launcher = Start-Process -FilePath "$test\bin\compass-ui.exe" -PassThru
Set-Content -LiteralPath "$test\ui.pid" -Value $launcher.Id -Encoding ascii
Start-Sleep -Seconds 3
$catalog = if (-not [string]::IsNullOrEmpty($env:COMPASS_UI_CATALOG_FOLDER)) { 'the fixture catalog' } else { "this machine's catalog" }
"launcher $($launcher.Id) on $Pipe, DevTools port $Port, $catalog"
