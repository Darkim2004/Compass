param(
    [Parameter(Mandatory = $true)][string]$Out
)
$ErrorActionPreference = 'Stop'
$repository = @()
if ($env:GITHUB_REPOSITORY) { $repository = @('--repo', $env:GITHUB_REPOSITORY) }
# Without a tag, gh names the latest release, which is never a draft or a pre-release.
$tag = gh release view @repository --json tagName --jq .tagName
if ($LASTEXITCODE -or -not $tag) { throw "gh could not name the latest release ($LASTEXITCODE)" }
New-Item -ItemType Directory -Force $Out | Out-Null
gh release download $tag @repository --pattern '*-setup.exe' --dir $Out --clobber
if ($LASTEXITCODE) { throw "gh could not download the setup of $tag ($LASTEXITCODE)" }
git fetch --quiet --no-tags --depth 1 origin "refs/tags/${tag}:refs/tags/$tag"
if ($LASTEXITCODE) { throw "git could not fetch $tag ($LASTEXITCODE)" }
$setups = @(Get-ChildItem -LiteralPath $Out -Filter '*-setup.exe')
if ($setups.Count -ne 1) { throw "$tag has $($setups.Count) setup programs, not 1" }
$setups[0].FullName
