$ErrorActionPreference = 'Stop'

$tag = [string]$env:GITHUB_REF_NAME
$number = '(?:0|[1-9][0-9]*)'
$identifier = "(?:$number|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
$prerelease = "(?:-(?<prerelease>$identifier(?:\.$identifier)*))?"
$release = [regex]::Match($tag, "\Av(?<version>$number\.$number\.$number$prerelease)\z")
if (-not $release.Success) {
    throw 'Expected a release tag of the form v<version> with no build metadata, for example v1.0.0 or v1.0.0-beta.1.'
}

$version = $release.Groups['version'].Value
$isPrerelease = [int]$release.Groups['prerelease'].Success
$values = [string[]]@(
    "COMPASS_RELEASE_TAG=$tag"
    "COMPASS_RELEASE_VERSION=$version"
    "COMPASS_RELEASE_PRERELEASE=$isPrerelease"
)
[IO.File]::AppendAllLines($env:GITHUB_ENV, $values, [Text.UTF8Encoding]::new($false))
