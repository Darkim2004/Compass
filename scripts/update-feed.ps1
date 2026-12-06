param(
    [Parameter(Mandatory)][string]$Setup,
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$Out,
    [string]$BaseUrl = 'https://github.com/Darkim2004/Compass/releases/download',
    [string]$Notes = ''
)
$ErrorActionPreference = 'Stop'
$setupFile = Get-Item $Setup
$signature = (Get-Content -Raw "$($setupFile.FullName).sig").Trim()
$feed = [ordered]@{
    version   = $Version
    notes     = $Notes
    pub_date  = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    platforms = [ordered]@{
        'windows-x86_64' = [ordered]@{
            signature = $signature
            url       = "$($BaseUrl.TrimEnd('/'))/v$Version/$($setupFile.Name)"
        }
    }
}
# A BOM makes some JSON parsers refuse the feed.
[IO.File]::WriteAllText(
    $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out),
    ($feed | ConvertTo-Json -Depth 4),
    [Text.UTF8Encoding]::new($false))
