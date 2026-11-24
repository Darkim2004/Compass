# Write the launcher's update feed (latest.json) for a setup program built
# with `build-installer.ps1 -UpdaterArtifacts`: the version, the setup's
# download URL and its updater signature (`<setup>.sig`). The release job
# attaches it to the GitHub Release, which makes it the file at
# releases/latest/download/latest.json that installed copies read.
#
# -BaseUrl is where the release's files are downloaded from, followed by
# /v<version>/<setup file name>: GitHub Releases by default, or a local server
# for a test feed (read through COMPASS_UPDATE_FEED).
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
# UTF-8 without a BOM, which a JSON parser may refuse.
[IO.File]::WriteAllText(
    $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out),
    ($feed | ConvertTo-Json -Depth 4),
    [Text.UTF8Encoding]::new($false))
