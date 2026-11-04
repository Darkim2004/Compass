param([string]$BuildDir = "$PSScriptRoot\..\target\debug")
$ErrorActionPreference = 'Stop'
$cli = (Resolve-Path "$BuildDir\compass.exe").Path
$service = (Resolve-Path "$BuildDir\compass-service.exe").Path
$workspace = (Resolve-Path "$PSScriptRoot\..").Path
$fixture = Join-Path $workspace ('.tools\smoke-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force "$fixture\files\docs", "$fixture\data" | Out-Null
Set-Content -LiteralPath "$fixture\files\docs\report.pdf" -Value 'A sample report'
Set-Content -LiteralPath "$fixture\files\notes.txt" -Value 'Notes'
$saved = @{}
foreach ($key in @('COMPASS_DATA_DIR', 'COMPASS_ROOTS', 'COMPASS_PIPE_NAME')) {
    $saved[$key] = [Environment]::GetEnvironmentVariable($key, 'Process')
}
$env:COMPASS_DATA_DIR = "$fixture\data"
$env:COMPASS_ROOTS = "$fixture\files"
$env:COMPASS_PIPE_NAME = '\\.\pipe\Compass.Smoke.' + [guid]::NewGuid().ToString('N')
$process = $null
function Wait-Result([string]$query, [int]$count) {
    $deadline = [DateTime]::UtcNow.AddSeconds(20)
    do {
        $previousPreference = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        $lines = & $cli $query --json 2>$null
        $ErrorActionPreference = $previousPreference
        if ($lines) {
            $result = $lines | ConvertFrom-Json
            if ($result.complete -and @($result.entries).Count -eq $count) { return $result }
        }
        Start-Sleep -Milliseconds 200
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Timed out waiting for $count result(s) for '$query'. Logs: $fixture"
}
try {
    $process = Start-Process -FilePath $service -ArgumentList '--foreground' -WindowStyle Hidden -PassThru -RedirectStandardOutput "$fixture\stdout.log" -RedirectStandardError "$fixture\stderr.log"
    Start-Sleep -Milliseconds 500
    $result = Wait-Result 'report' 1
    if ($result.entries[0].path -ne "$fixture\files\docs\report.pdf") { throw 'Incorrect absolute path' }
    $fuzzy = (& $cli repotr --fuzzy --json | ConvertFrom-Json)
    if (@($fuzzy.entries).Count -ne 1) { throw 'Fuzzy transposition failed' }
    $filtered = (& $cli '*.pdf' --size '>1B' --under "$fixture\files\docs" --json | ConvertFrom-Json)
    if (@($filtered.entries).Count -ne 1) { throw 'Combined filters failed' }
    Set-Content -LiteralPath "$fixture\files\created.txt" -Value 'Created'
    $null = Wait-Result 'created' 1
    Rename-Item -LiteralPath "$fixture\files\docs" -NewName 'renamed'
    $deadline = [DateTime]::UtcNow.AddSeconds(20)
    do {
        $result = Wait-Result 'report' 1
        if ($result.entries[0].path -eq "$fixture\files\renamed\report.pdf") { break }
        Start-Sleep -Milliseconds 200
    } while ([DateTime]::UtcNow -lt $deadline)
    if ($result.entries[0].path -ne "$fixture\files\renamed\report.pdf") { throw 'Directory rename did not update child path' }
    Remove-Item -LiteralPath "$fixture\files\created.txt"
    $null = Wait-Result 'created' 0
    Stop-Process -Id $process.Id -Force
    $process.WaitForExit()
    Remove-Item -LiteralPath "$fixture\files\notes.txt"
    Set-Content -LiteralPath "$fixture\files\offline.txt" -Value 'Created while stopped'
    $process = Start-Process -FilePath $service -ArgumentList '--foreground' -WindowStyle Hidden -PassThru -RedirectStandardOutput "$fixture\restart-stdout.log" -RedirectStandardError "$fixture\restart-stderr.log"
    $null = Wait-Result 'offline' 1
    $null = Wait-Result 'notes' 0
    $null = Wait-Result 'report' 1
    Write-Output "PASS: search, fuzzy matching, filters, create, directory rename, delete, restart reconciliation. Fixture: $fixture"
} finally {
    if ($process -and -not $process.HasExited) { Stop-Process -Id $process.Id -Force }
    foreach ($key in $saved.Keys) { [Environment]::SetEnvironmentVariable($key, $saved[$key], 'Process') }
}
