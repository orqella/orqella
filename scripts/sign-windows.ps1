# Sign a Windows artifact with Azure Artifact Signing (formerly Trusted Signing).
#
# Usage:
#   .\scripts\sign-windows.ps1 -Check
#   .\scripts\sign-windows.ps1 .\path\to\artifact.exe
#
# Required environment:
#   ARTIFACT_SIGNING_ENDPOINT  e.g. https://eus.codesigning.azure.net
#   ARTIFACT_SIGNING_ACCOUNT   Artifact Signing account name
#   ARTIFACT_SIGNING_PROFILE   Public Trust certificate profile name
#
# Optional environment:
#   ARTIFACT_SIGNING_DLIB      path to Azure.CodeSigning.Dlib.dll
#   SIGNTOOL_PATH              path to signtool.exe
#
# Azure authentication comes from `azure/login` (OIDC) or `az login`; the
# Artifact Signing dlib uses DefaultAzureCredential and therefore the Azure CLI
# session. See docs/WINDOWS_SIGNING.md.

param(
    [switch]$Check,
    [Parameter(Position = 0)]
    [string]$File
)

$ErrorActionPreference = "Stop"

function Get-RequiredEnvironmentVariable {
    param([string]$Name)

    $value = [Environment]::GetEnvironmentVariable($Name)
    if ([string]::IsNullOrWhiteSpace($value)) {
        throw "Missing $Name. Configure Windows release signing as described in docs/WINDOWS_SIGNING.md."
    }
    return $value
}

$Endpoint = Get-RequiredEnvironmentVariable "ARTIFACT_SIGNING_ENDPOINT"
$Account = Get-RequiredEnvironmentVariable "ARTIFACT_SIGNING_ACCOUNT"
$Profile = Get-RequiredEnvironmentVariable "ARTIFACT_SIGNING_PROFILE"

if ($Check) {
    Write-Host "Artifact Signing is configured for $Account / $Profile."
    exit 0
}

if ([string]::IsNullOrWhiteSpace($File)) {
    throw "Usage: .\scripts\sign-windows.ps1 <file> (or -Check to validate configuration)"
}
if (-not (Test-Path -LiteralPath $File -PathType Leaf)) {
    throw "Artifact to sign was not found: $File"
}

function Get-SignTool {
    if (-not [string]::IsNullOrWhiteSpace($env:SIGNTOOL_PATH)) {
        if (-not (Test-Path -LiteralPath $env:SIGNTOOL_PATH -PathType Leaf)) {
            throw "SIGNTOOL_PATH does not exist: $($env:SIGNTOOL_PATH)"
        }
        return $env:SIGNTOOL_PATH
    }

    $roots = @()
    if (-not [string]::IsNullOrWhiteSpace(${env:ProgramFiles(x86)})) {
        $roots += Join-Path ${env:ProgramFiles(x86)} "Windows Kits\10\bin"
    }
    if (-not [string]::IsNullOrWhiteSpace($env:ProgramFiles)) {
        $roots += Join-Path $env:ProgramFiles "Windows Kits\10\bin"
    }

    foreach ($root in $roots) {
        if (-not (Test-Path -LiteralPath $root -PathType Container)) {
            continue
        }
        $versions = Get-ChildItem -LiteralPath $root -Directory |
            Where-Object { $_.Name -match '^10\.0\.\d+\.\d+$' } |
            Sort-Object { [version]$_.Name } -Descending
        foreach ($version in $versions) {
            $candidate = Join-Path $version.FullName "x64\signtool.exe"
            if (Test-Path -LiteralPath $candidate -PathType Leaf) {
                return $candidate
            }
        }
    }

    throw "signtool.exe was not found. Install a recent Windows 10/11 SDK; see docs/WINDOWS_SIGNING.md."
}

function Get-ArtifactSigningDlib {
    if (-not [string]::IsNullOrWhiteSpace($env:ARTIFACT_SIGNING_DLIB)) {
        if (-not (Test-Path -LiteralPath $env:ARTIFACT_SIGNING_DLIB -PathType Leaf)) {
            throw "ARTIFACT_SIGNING_DLIB does not exist: $($env:ARTIFACT_SIGNING_DLIB)"
        }
        return $env:ARTIFACT_SIGNING_DLIB
    }

    $packageVersion = "1.0.151"
    $tempRoot = if (-not [string]::IsNullOrWhiteSpace($env:RUNNER_TEMP)) {
        $env:RUNNER_TEMP
    } else {
        [IO.Path]::GetTempPath()
    }
    $clientRoot = Join-Path $tempRoot "orqella-artifact-signing-client-$packageVersion"
    $dlib = Join-Path $clientRoot "bin\x64\Azure.CodeSigning.Dlib.dll"
    if (Test-Path -LiteralPath $dlib -PathType Leaf) {
        return $dlib
    }

    $package = Join-Path $tempRoot "Microsoft.ArtifactSigning.Client.$packageVersion.nupkg"
    if (-not (Test-Path -LiteralPath $package -PathType Leaf)) {
        $url = "https://api.nuget.org/v3-flatcontainer/microsoft.artifactsigning.client/$packageVersion/microsoft.artifactsigning.client.$packageVersion.nupkg"
        Write-Host "Downloading Artifact Signing client $packageVersion."
        Invoke-WebRequest -UseBasicParsing -TimeoutSec 120 -Uri $url -OutFile $package
    }

    if (Test-Path -LiteralPath $clientRoot) {
        Remove-Item -LiteralPath $clientRoot -Recurse -Force
    }
    New-Item -ItemType Directory -Force -Path $clientRoot | Out-Null
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [System.IO.Compression.ZipFile]::ExtractToDirectory($package, $clientRoot)

    if (-not (Test-Path -LiteralPath $dlib -PathType Leaf)) {
        throw "The Artifact Signing client package did not contain $dlib."
    }
    return $dlib
}

$SignTool = Get-SignTool
$Dlib = Get-ArtifactSigningDlib

function Invoke-SignTool {
    param(
        [string]$Tool,
        [string[]]$Arguments,
        [int]$TimeoutSeconds
    )

    $stdoutPath = Join-Path ([IO.Path]::GetTempPath()) "orqella-signtool-$([guid]::NewGuid().ToString('N')).out.log"
    $stderrPath = Join-Path ([IO.Path]::GetTempPath()) "orqella-signtool-$([guid]::NewGuid().ToString('N')).err.log"
    $quotedArguments = $Arguments | ForEach-Object {
        if ($_ -match '[\s"]') {
            '"' + ($_ -replace '"', '\"') + '"'
        } else {
            $_
        }
    }
    $process = Start-Process -FilePath $Tool `
        -ArgumentList ($quotedArguments -join ' ') `
        -PassThru -NoNewWindow `
        -RedirectStandardOutput $stdoutPath `
        -RedirectStandardError $stderrPath

    try {
        $null = $process | Wait-Process -Timeout $TimeoutSeconds -ErrorAction SilentlyContinue
        if (-not $process.HasExited) {
            try { $process.Kill() } catch { }
            $process.WaitForExit()
            $stdout = Get-Content -LiteralPath $stdoutPath -Raw -ErrorAction SilentlyContinue
            $stderr = Get-Content -LiteralPath $stderrPath -Raw -ErrorAction SilentlyContinue
            if ($stdout) { Write-Host $stdout.TrimEnd() }
            if ($stderr) { Write-Host $stderr.TrimEnd() }
            throw "signtool timed out after ${TimeoutSeconds}s on $($Arguments[-1])"
        }

        $stdout = Get-Content -LiteralPath $stdoutPath -Raw -ErrorAction SilentlyContinue
        $stderr = Get-Content -LiteralPath $stderrPath -Raw -ErrorAction SilentlyContinue
        if ($stdout) { Write-Host $stdout.TrimEnd() }
        if ($stderr) { Write-Host $stderr.TrimEnd() }
        if ($process.ExitCode -ne 0) {
            throw "signtool exited $($process.ExitCode) while processing $($Arguments[-1])"
        }
    } finally {
        Remove-Item -LiteralPath $stdoutPath, $stderrPath -Force -ErrorAction SilentlyContinue
    }
}

$metadataPath = Join-Path ([IO.Path]::GetTempPath()) "orqella-artifact-signing-$([guid]::NewGuid().ToString('N')).json"
$metadata = @{
    Endpoint = $Endpoint.TrimEnd('/')
    CodeSigningAccountName = $Account
    CertificateProfileName = $Profile
} | ConvertTo-Json -Compress
$utf8 = New-Object System.Text.UTF8Encoding($false)
[IO.File]::WriteAllText($metadataPath, $metadata, $utf8)

try {
    Write-Host "Signing $File with Azure Artifact Signing."
    Invoke-SignTool -Tool $SignTool -Arguments @(
        "sign", "/v", "/debug", "/fd", "SHA256",
        "/tr", "http://timestamp.acs.microsoft.com", "/td", "SHA256",
        "/dlib", $Dlib, "/dmdf", $metadataPath, "/d", "Orqella", $File
    ) -TimeoutSeconds 300

    Invoke-SignTool -Tool $SignTool -Arguments @("verify", "/pa", "/v", $File) -TimeoutSeconds 120
    Write-Host "Signed and verified $File."
} finally {
    Remove-Item -LiteralPath $metadataPath -Force -ErrorAction SilentlyContinue
}
