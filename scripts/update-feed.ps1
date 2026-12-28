param(
    [Parameter(Mandatory)][string]$Setup,
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$Out,
    # A folder with the signed .deb and .rpm of the same version.
    [string]$Packages,
    [string]$BaseUrl = 'https://github.com/Darkim2004/Compass/releases/download',
    [string]$Notes = ''
)
$ErrorActionPreference = 'Stop'
function Get-Platform([IO.FileInfo]$File) {
    [ordered]@{
        signature = (Get-Content -Raw "$($File.FullName).sig").Trim()
        url       = "$($BaseUrl.TrimEnd('/'))/v$Version/$($File.Name)"
    }
}
$platforms = [ordered]@{ 'windows-x86_64' = Get-Platform (Get-Item $Setup) }
if ($Packages) {
    foreach ($format in 'deb', 'rpm') {
        $found = @(Get-ChildItem $Packages -Filter "*.$format")
        if ($found.Count -ne 1) { throw "expected one .$format in $Packages, found $($found.Count)" }
        $platforms["linux-x86_64-$format"] = Get-Platform $found[0]
    }
}
$feed = [ordered]@{
    version   = $Version
    notes     = $Notes
    pub_date  = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    platforms = $platforms
}
# A BOM makes some JSON parsers refuse the feed.
[IO.File]::WriteAllText(
    $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out),
    ($feed | ConvertTo-Json -Depth 4),
    [Text.UTF8Encoding]::new($false))
