# Build and install Orqella for the current user on Windows.
#
#   .\install-windows.ps1 [-InstallOpenCode]
#
# AI and remote access are optional first-launch choices. Only explicit
# -InstallOpenCode or ORQELLA_OPENCODE=install requests OpenCode here.
param(
    [switch]$NoAgentHarness, # Deprecated: already skipped.
    [switch]$InstallOpenCode,
    [switch]$NoOpenCode      # Deprecated environment override.
)
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

$OpencodeMode = if ($InstallOpenCode) { "install" } elseif ($NoOpenCode) { "skip" } elseif ($env:ORQELLA_OPENCODE) { $env:ORQELLA_OPENCODE } else { "skip" }
if ($OpencodeMode -in @("1", "yes", "true")) { $OpencodeMode = "install" }
if ($OpencodeMode -in @("ask", "0", "no", "false")) { $OpencodeMode = "skip" }
if ($OpencodeMode -notin @("install", "skip")) {
    throw "ORQELLA_OPENCODE must be install or skip (legacy ask means skip)"
}

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
  throw "cargo was not found. Install Rust from https://rustup.rs and try again."
}

# A running daemon locks orqella.exe on Windows. Stop the managed service and
# any manual daemon before replacing the binary and updating its on-disk state.
$OldOrqella = Join-Path $env:USERPROFILE ".cargo\bin\orqella.exe"
if (Get-Process -Name orqella -ErrorAction SilentlyContinue) {
  if (Test-Path $OldOrqella) {
    & $OldOrqella service uninstall 2>$null | Out-Null
  }
  Stop-Process -Name orqella -Force -ErrorAction SilentlyContinue
  Start-Sleep -Milliseconds 500
}

Write-Host "==> Installing orqella"
cargo install --path . --locked --force
$Orqella = Join-Path $env:USERPROFILE ".cargo\bin\orqella.exe"
if (-not (Test-Path $Orqella)) { throw "expected $Orqella after cargo install" }

if ($OpencodeMode -eq "install") {
    Write-Host "==> Setting up OpenCode"
    $PreviousInstaller = $env:ORQELLA_INSTALLER
    try {
        $env:ORQELLA_INSTALLER = "1"
        & $Orqella setup --install-opencode --no-agent-harness
    } finally {
        $env:ORQELLA_INSTALLER = $PreviousInstaller
    }
    if ($LASTEXITCODE -ne 0) {
        Write-Warning "OpenCode setup did not finish; run 'orqella setup --install-opencode --no-agent-harness' later."
    }
}

$Origin = (& $Orqella open --no-open 2>$null | Select-Object -First 1)
if (-not $Origin) { $Origin = "http://orqella.localhost:9477" }
$Health = "$($Origin.TrimEnd('/'))/healthz"

Write-Host "==> Installing startup entry"
& $Orqella service install
Start-Process -FilePath $Orqella -ArgumentList "serve" -WindowStyle Hidden

Write-Host "==> Waiting for $Health"
for ($i = 0; $i -lt 30; $i++) {
  try {
    Invoke-WebRequest -UseBasicParsing -TimeoutSec 2 $Health | Out-Null
    Write-Host "Orqella is running. Run 'orqella open' to open the dashboard."
    Write-Host "On first launch, you can set up AI tools and Tailscale remote access or skip both."
    exit 0
  } catch {
    Start-Sleep -Milliseconds 500
  }
}
throw "The daemon did not become healthy at $Health"
