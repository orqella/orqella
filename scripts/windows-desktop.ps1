# Run from the release checkout. Review this pair before creating the daemon
# tag; never derive the trusted digest from the release being downloaded.
param(
    [Parameter(Mandatory)][string]$Version,
    [switch]$Check
)
$ErrorActionPreference = "Stop"
if ($Version -cnotmatch '\A[0-9]+\.[0-9]+\.[0-9]+(?:[-+][A-Za-z0-9.+-]+)?\z') {
    throw "Invalid daemon version"
}
$pin = "release/windows-desktop/$Version.sha256"
if (!(Test-Path -LiteralPath $pin -PathType Leaf)) {
    throw "No reviewed Desktop setup for daemon $Version. See docs/WINDOWS_SIGNING.md."
}
$line = Get-Content -LiteralPath $pin -Raw
if (!$line -or $line -cnotmatch '\A([0-9a-f]{64})  (Orqella\.Desktop_([0-9]+\.[0-9]+\.[0-9]+)_x64-setup\.exe)\r?\n?\z') {
    throw "Expected a single reviewed Desktop SHA-256 and filename in $pin"
}
$digest, $name, $tag = $Matches[1], $Matches[2], "desktop-v$($Matches[3])"
Write-Host "Daemon $Version requires $tag ($digest)"
if ($Check) { return }

$repo = $env:GITHUB_REPOSITORY
$metadata = gh api "repos/$repo/releases/tags/$tag"
if ($LASTEXITCODE -ne 0) { throw "Cannot read $tag" }
$release = $metadata | ConvertFrom-Json
if ($release.tag_name -cne $tag -or $release.draft -isnot [bool] -or $release.draft -or
    $release.prerelease -isnot [bool] -or $release.prerelease) {
    throw "Expected the published stable release $tag"
}
$dir = "dist/desktop"
New-Item -ItemType Directory -Path $dir | Out-Null
foreach ($asset in @($name, "SHA256SUMS.txt")) {
    gh release download $tag --repo $repo --pattern $asset --dir $dir
    if ($LASTEXITCODE -ne 0) { throw "Cannot download $asset from $tag" }
}
$entries = @(Get-Content -LiteralPath "$dir/SHA256SUMS.txt" |
    Where-Object { $_ -match ('\s\*?' + [regex]::Escape($name) + '$') })
if ($entries.Count -ne 1 -or $entries[0] -cne "$digest  $name") {
    throw "Missing, ambiguous or changed Desktop checksum"
}
$setup = Get-Item -LiteralPath "$dir/$name"
if ($setup.Name -cne $name -or !$setup.Length -or
    (Get-FileHash -LiteralPath $setup.FullName -Algorithm SHA256).Hash.ToLowerInvariant() -cne $digest) {
    throw "Desktop setup differs from the reviewed bytes"
}
$signature = Get-AuthenticodeSignature -FilePath $setup.FullName
if ($signature.Status -ne "Valid" -or !$signature.TimeStamperCertificate) {
    throw "Desktop setup requires a valid timestamped Authenticode signature"
}
"desktop_setup=$($setup.FullName)" >> $env:GITHUB_OUTPUT
