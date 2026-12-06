param(
    [string]$Version,
    [string]$TargetDir = 'target',
    [switch]$UpdaterArtifacts,
    [string[]]$Config = @()
)
$ErrorActionPreference = 'Stop'
$workspace = (Resolve-Path "$PSScriptRoot\..").Path
Push-Location $workspace
$savedTargetDir = $env:CARGO_TARGET_DIR
try {
    $env:CARGO_TARGET_DIR = [IO.Path]::GetFullPath((Join-Path $workspace $TargetDir))
    $host_triple = (rustc -vV | Select-String '^host: (.+)$').Matches[0].Groups[1].Value
    if ($host_triple -notlike '*-pc-windows-msvc') {
        throw "the installer is built with the MSVC toolchain, not $host_triple"
    }
    if ($Version) {
        $manifest = Get-Content -Raw (Join-Path $workspace 'Cargo.toml')
        $declared = [regex]::Match($manifest, '\[workspace\.package\]\s+version = "([^"]+)"').Groups[1].Value
        if ($declared -ne $Version) {
            throw "the version to release is $Version, but Cargo.toml declares $declared"
        }
    }
    # Cargo does not rebuild a crate whose version alone changed, and would bundle the old CLI and service.
    $manifest = Get-Content -Raw (Join-Path $workspace 'Cargo.toml')
    $workspaceVersion = [regex]::Match($manifest, '\[workspace\.package\]\s+version = "([^"]+)"').Groups[1].Value
    $stamp = Join-Path $env:CARGO_TARGET_DIR 'release\.compass-version'
    $built = if (Test-Path $stamp) { (Get-Content -Raw $stamp).Trim() } else { '' }
    if ($built -ne $workspaceVersion) {
        cargo clean --release -p compass-cli -p compass-service -p compass-ui
        if ($LASTEXITCODE) { throw "cargo clean failed ($LASTEXITCODE)" }
    }
    $configs = @('crates\compass-ui\tauri.installer.conf.json')
    if ($UpdaterArtifacts) {
        if (-not $env:TAURI_SIGNING_PRIVATE_KEY) {
            throw '-UpdaterArtifacts signs the setup for the updater: set TAURI_SIGNING_PRIVATE_KEY (and TAURI_SIGNING_PRIVATE_KEY_PASSWORD)'
        }
        $configs += 'crates\compass-ui\tauri.updater.conf.json'
    }
    $configs += $Config
    cargo build --release -p compass-cli -p compass-service
    if ($LASTEXITCODE) { throw "cargo build failed ($LASTEXITCODE)" }
    # Tauri's externalBin wants the target triple in the file name.
    $binaries = Join-Path $workspace 'crates\compass-ui\binaries'
    New-Item -ItemType Directory -Force $binaries | Out-Null
    foreach ($name in @('compass', 'compass-service')) {
        Copy-Item -Force "$env:CARGO_TARGET_DIR\release\$name.exe" (Join-Path $binaries "$name-$host_triple.exe")
    }
    $arguments = @('build')
    foreach ($file in $configs) { $arguments += @('--config', $file) }
    & (Join-Path $workspace 'ui\node_modules\.bin\tauri.cmd') @arguments
    if ($LASTEXITCODE) { throw "tauri build failed ($LASTEXITCODE)" }
    Set-Content -NoNewline -Encoding ascii $stamp $workspaceVersion
    $cliVersion = & "$env:CARGO_TARGET_DIR\release\compass.exe" --version
    if ($cliVersion -ne "compass $workspaceVersion") {
        throw "the CLI built is '$cliVersion', not version $workspaceVersion"
    }
    Get-ChildItem "$env:CARGO_TARGET_DIR\release\bundle\nsis\*-setup.exe" | ForEach-Object { $_.FullName }
}
finally {
    $env:CARGO_TARGET_DIR = $savedTargetDir
    Pop-Location
}
