param([string]$Label)
# Working set and private bytes of the launcher and every process below it
# (the WebView2 browser, renderer, GPU and utility processes).
$root = [int](Get-Content (Join-Path $PSScriptRoot '..\..\..\.tools\ui-test\ui.pid'))
$all = Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId, Name, CommandLine
$ids = New-Object System.Collections.Generic.List[int]
$ids.Add($root)
for ($i = 0; $i -lt $ids.Count; $i++) {
    foreach ($child in $all | Where-Object { $_.ParentProcessId -eq $ids[$i] }) { $ids.Add([int]$child.ProcessId) }
}
$rows = foreach ($id in $ids) {
    $p = Get-Process -Id $id -ErrorAction SilentlyContinue
    if ($p) {
        $cmd = ($all | Where-Object { $_.ProcessId -eq $id }).CommandLine
        $kind = if ($cmd -match '--type=([a-z-]+)') { $Matches[1] } elseif ($p.ProcessName -eq 'compass-ui') { 'launcher' } else { 'browser' }
        if ($cmd -match '--utility-sub-type=([\w.]+)') { $kind = "$kind ($($Matches[1].Split('.')[-1]))" }
        [pscustomobject]@{ Kind = $kind; WorkingSetMB = [math]::Round($p.WorkingSet64 / 1MB, 1); PrivateMB = [math]::Round($p.PrivateMemorySize64 / 1MB, 1) }
    }
}
$ws = ($rows | Measure-Object WorkingSetMB -Sum).Sum
$pb = ($rows | Measure-Object PrivateMB -Sum).Sum
"$Label : $($rows.Count) processes, working set $ws MB, private $pb MB"
$rows | ForEach-Object { "    {0,-28} ws {1,7} MB  private {2,7} MB" -f $_.Kind, $_.WorkingSetMB, $_.PrivateMB }
