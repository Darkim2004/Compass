# Build the Compass setup program: an NSIS installer holding the service, the
# CLI and the launcher, written to <TargetDir>\release\bundle\nsis\.
#
# Needs the MSVC toolchain (a GNU build would need WebView2Loader.dll beside
# the launcher) and the page's dependencies (`npm ci` in ui\). Tauri's CLI
# downloads NSIS and its plugins on first use. -Version checks that a release
# tag names the workspace's version; -TargetDir keeps the build away from a
# launcher running from target\release.
param([string]$Version, [string]$TargetDir = 'target')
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
    cargo build --release -p compass-cli -p compass-service
    if ($LASTEXITCODE) { throw "cargo build failed ($LASTEXITCODE)" }
    # Tauri's externalBin: each program under binaries\ with the target triple
    # in its name, installed as compass.exe and compass-service.exe.
    $binaries = Join-Path $workspace 'crates\compass-ui\binaries'
    New-Item -ItemType Directory -Force $binaries | Out-Null
    foreach ($name in @('compass', 'compass-service')) {
        Copy-Item -Force "$env:CARGO_TARGET_DIR\release\$name.exe" (Join-Path $binaries "$name-$host_triple.exe")
    }
    & (Join-Path $workspace 'ui\node_modules\.bin\tauri.cmd') build --config crates\compass-ui\tauri.installer.conf.json
    if ($LASTEXITCODE) { throw "tauri build failed ($LASTEXITCODE)" }
    Get-ChildItem "$env:CARGO_TARGET_DIR\release\bundle\nsis\*-setup.exe" | ForEach-Object { $_.FullName }
}
finally {
    $env:CARGO_TARGET_DIR = $savedTargetDir
    Pop-Location
}
