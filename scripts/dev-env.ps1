# Dot-source this script to use the optional workspace-local toolchain.
$compassRoot = Split-Path -Parent $PSScriptRoot
if (Test-Path -LiteralPath "$compassRoot\.tools\cargo\bin\cargo.exe") {
    $env:CARGO_HOME = "$compassRoot\.tools\cargo"
    $env:RUSTUP_HOME = "$compassRoot\.tools\rustup"
    $env:PATH = "$compassRoot\.tools\cargo\bin;$compassRoot\.tools\mingw64\bin;$env:PATH"
}
