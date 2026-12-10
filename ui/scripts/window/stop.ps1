$test = Join-Path (Resolve-Path "$PSScriptRoot\..\..\..").Path '.tools\ui-test'
foreach ($name in 'ui.pid', 'host.pid') {
    $file = Join-Path $test $name
    if (Test-Path $file) {
        $id = [int](Get-Content $file)
        $process = Get-Process -Id $id -ErrorAction SilentlyContinue
        # The id may have been reused since.
        if ($process -and $process.ProcessName -in 'compass-ui', 'compass-service') {
            Stop-Process -Id $id -Force
            if (-not $process.WaitForExit(10000)) { Write-Error "$($process.ProcessName) ($id) did not exit within 10 s" }
        }
        Remove-Item $file
    }
}
