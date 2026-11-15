# Ends the launcher and the fixture host that `start.ps1` started.
$test = Join-Path (Resolve-Path "$PSScriptRoot\..\..\..").Path '.tools\ui-test'
foreach ($name in 'ui.pid', 'host.pid') {
    $file = Join-Path $test $name
    if (Test-Path $file) {
        $id = [int](Get-Content $file)
        $process = Get-Process -Id $id -ErrorAction SilentlyContinue
        # The id may have been reused since: only our own programs are ended.
        if ($process -and $process.ProcessName -in 'compass-ui', 'compass-service') {
            Stop-Process -Id $id -Force
        }
        Remove-Item $file
    }
}
