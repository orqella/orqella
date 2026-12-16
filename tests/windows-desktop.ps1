# Offline release rehearsal: no GitHub account, signing certificate or installer.
$ErrorActionPreference = "Stop"
$scriptPath = Join-Path $PSScriptRoot "../scripts/windows-desktop.ps1"
$repository, $output = $env:GITHUB_REPOSITORY, $env:GITHUB_OUTPUT
$temp = New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid()))
Push-Location $temp
try {
    $env:GITHUB_REPOSITORY = "test/fixture"
    $env:GITHUB_OUTPUT = Join-Path $temp "output"
    $pin = "release/windows-desktop/2.0.0.sha256"
    $filename = "Orqella.Desktop_1.2.3_x64-setup.exe"
    New-Item -ItemType Directory "release/windows-desktop", "dist" -Force | Out-Null
    Set-Content fixture "reviewed"
    $hash = (Get-FileHash fixture -Algorithm SHA256).Hash.ToLowerInvariant()
    $review = "$hash  $filename"
    function gh {
        $global:LASTEXITCODE = 0
        if ($args[0] -eq "api") {
            if ($args[1] -cne "repos/test/fixture/releases/tags/desktop-v1.2.3") { throw "Unexpected release lookup" }
            return @{ tag_name = if ($case -eq "wrongTag") { "desktop-v1.2.4" } else { "desktop-v1.2.3" }
                draft = $case -eq "draft"; prerelease = $case -eq "prerelease" } | ConvertTo-Json
        }
        $asset = $args[6]
        if (($args -join " ") -cne "release download desktop-v1.2.3 --repo test/fixture --pattern $asset --dir dist/desktop") {
            throw "Unexpected download"
        }
        if ($case -eq "offline") { $global:LASTEXITCODE = 1; return }
        $file = "dist/desktop/$asset"
        if ($asset -ceq $filename) {
            if ($case -in "substitution", "replacedPair") { Set-Content $file "different" }
            else { Copy-Item fixture $file }
        } elseif ($asset -ceq "SHA256SUMS.txt") {
            $lines = switch ($case) {
                "duplicate" { $review; $review }
                "missing" { "$hash  another-$filename" }
                "replacedPair" { "$((Get-FileHash "dist/desktop/$filename").Hash.ToLowerInvariant())  $filename" }
                default { $review }
            }
            Set-Content $file $lines
        } else { throw "Unexpected asset" }
    }
    function Get-AuthenticodeSignature {
        param($FilePath)
        if (!(Test-Path -LiteralPath $FilePath)) { throw "Missing setup" }
        return @{ Status = if ($case -eq "unsigned") { "NotSigned" } else { "Valid" }
            TimeStamperCertificate = $case -ne "untimed" }
    }
    $failures = [ordered]@{
        absent = "No reviewed"; wrongDaemon = "No reviewed"; multiple = "Expected a single"
        draft = "Expected the published"; prerelease = "Expected the published"; wrongTag = "Expected the published"
        offline = "Cannot download"; missing = "Missing, ambiguous"; duplicate = "Missing, ambiguous"
        substitution = "Desktop setup differs"; replacedPair = "Missing, ambiguous"
        unsigned = "Desktop setup requires"; untimed = "Desktop setup requires"; valid = $null
    }
    foreach ($case in $failures.Keys) {
        Remove-Item "dist/desktop", $pin -Recurse -Force -ErrorAction SilentlyContinue
        if ($case -ne "absent") { Set-Content $pin $review }
        if ($case -eq "multiple") { Add-Content $pin $review }
        $version = if ($case -eq "wrongDaemon") { "2.0.1" } else { "2.0.0" }
        try {
            & $scriptPath -Version $version -Check
            if (Test-Path $env:GITHUB_OUTPUT) { throw "Preflight must not publish a setup path" }
            & $scriptPath -Version $version
        } catch {
            if ($case -eq "valid" -or !$_.Exception.Message.StartsWith($failures[$case])) { throw }
            if (Test-Path $env:GITHUB_OUTPUT) { throw "Leaked a setup path for $case" }
            continue
        }
        if ($case -ne "valid") { throw "Accepted $case" }
        if ((Get-Content $env:GITHUB_OUTPUT) -cne "desktop_setup=$((Get-Item "dist/desktop/$filename").FullName)") {
            throw "Incorrect setup path"
        }
    }
    Write-Host "Windows Desktop pair checks passed"
} finally {
    $env:GITHUB_REPOSITORY, $env:GITHUB_OUTPUT = $repository, $output
    Pop-Location
    Remove-Item $temp -Recurse -Force
}
