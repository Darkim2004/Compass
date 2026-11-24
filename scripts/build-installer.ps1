# Build the Compass setup program: an NSIS installer holding the service, the
# CLI and the launcher, written to <TargetDir>\release\bundle\nsis\.
#
# Needs the MSVC toolchain (a GNU build would need WebView2Loader.dll beside
# the launcher) and the page's dependencies (`npm ci` in ui\). Tauri's CLI
# downloads NSIS and its plugins on first use. -Version checks that a release
# tag names the workspace's version; -TargetDir keeps the build away from a
# launcher running from target\release.
#
# -UpdaterArtifacts also signs the setup for the launcher's updater
# (`<setup>.sig`, from which update-feed.ps1 writes the feed), with the key in
# TAURI_SIGNING_PRIVATE_KEY and TAURI_SIGNING_PRIVATE_KEY_PASSWORD: the
# release job's secrets. -Config merges more Tauri configuration files last,
# for test builds (another updater key, a local feed).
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
        # A release tag must name the workspace's version.
        $manifest = Get-Content -Raw (Join-Path $workspace 'Cargo.toml')
        $declared = [regex]::Match($manifest, '\[workspace\.package\]\s+version = "([^"]+)"').Groups[1].Value
        if ($declared -ne $Version) {
            throw "the version to release is $Version, but Cargo.toml declares $declared"
        }
    }
    # Cargo does not rebuild a crate whose version alone changed: after a
    # setup of another version in the same target directory, it would bundle
    # that version's CLI and service (seen 2026-11-24). Rebuild the three
    # programs whenever the version differs from the last one built here.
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
    # Tauri's externalBin: each program under binaries\ with the target triple
    # in its name, installed as compass.exe and compass-service.exe.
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
    # The bundled CLI must say the version the setup is named after.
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
