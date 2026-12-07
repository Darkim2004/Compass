$ErrorActionPreference = 'Stop'

$valid = @(
    @{ Tag = 'v1.0.0'; Version = '1.0.0'; Prerelease = 0 }
    @{ Tag = 'v0.0.0'; Version = '0.0.0'; Prerelease = 0 }
    @{ Tag = 'v1.1.0-beta.1'; Version = '1.1.0-beta.1'; Prerelease = 1 }
    @{ Tag = 'v1.1.0-RC.2'; Version = '1.1.0-RC.2'; Prerelease = 1 }
    @{ Tag = 'v1.1.0-x-1.0a'; Version = '1.1.0-x-1.0a'; Prerelease = 1 }
)
$invalid = @(
    '', 'main', '1.0.0', 'V1.0.0', 'vv1.0.0', 'v1.0', 'v01.0.0',
    'v1.0.0-01', 'v1.0.0-beta..1', 'v1.0.0+', 'v1.0.0+build-7', 'v1.1.0-RC.2+build-7',
    "v1.0.0'", "v1.0.0`n", 'v1.0.0;calc'
)

$environmentFile = New-TemporaryFile
$savedTag = $env:GITHUB_REF_NAME
$savedEnvironmentFile = $env:GITHUB_ENV
try {
    $env:GITHUB_ENV = $environmentFile.FullName
    foreach ($case in $valid) {
        [IO.File]::WriteAllText($env:GITHUB_ENV, '')
        $env:GITHUB_REF_NAME = $case.Tag
        & "$PSScriptRoot/release-tag.ps1"
        $expected = @(
            "COMPASS_RELEASE_TAG=$($case.Tag)"
            "COMPASS_RELEASE_VERSION=$($case.Version)"
            "COMPASS_RELEASE_PRERELEASE=$($case.Prerelease)"
        )
        $actual = [IO.File]::ReadAllLines($env:GITHUB_ENV)
        if (($actual -join "`n") -cne ($expected -join "`n")) {
            throw "Unexpected release values for $($case.Tag)."
        }
    }

    [IO.File]::WriteAllText($env:GITHUB_ENV, '')
    foreach ($tag in $invalid) {
        $env:GITHUB_REF_NAME = $tag
        $rejected = $false
        try {
            & "$PSScriptRoot/release-tag.ps1"
        }
        catch {
            $rejected = $true
        }
        if (-not $rejected -or [IO.File]::ReadAllText($env:GITHUB_ENV) -ne '') {
            throw "Expected the invalid release tag '$tag' to be rejected without exporting values."
        }
    }
    Write-Output "Release tag checks passed ($($valid.Count) valid, $($invalid.Count) invalid)."
}
finally {
    $env:GITHUB_REF_NAME = $savedTag
    $env:GITHUB_ENV = $savedEnvironmentFile
    Remove-Item -LiteralPath $environmentFile.FullName
}
