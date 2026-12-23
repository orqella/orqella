$ErrorActionPreference = "Stop"
if ($env:GITHUB_ACTIONS -ne "true" -or $env:ORQELLA_HOME) { throw "Needs a fresh hosted runner" }
if ($IsWindows) {
  $cfg = "$env:APPDATA/orqella"
  $data = "$env:LOCALAPPDATA/orqella"
  $core = "$PWD/orqella.exe"
  $shortcut = "$env:RUNNER_TEMP/Sample.url"
} else {
  $cfg = $data = "$HOME/Library/Application Support/orqella"
  $core = "$PWD/orqella"
  $shortcut = "$env:RUNNER_TEMP/Sample.inetloc"
}
if ((Test-Path $cfg) -or (Test-Path $data) -or !(Test-Path $shortcut)) { throw "Wrong initial state" }
New-Item -ItemType Directory $cfg, sample | Out-Null
New-Item -ItemType File "$HOME/shortcut-ci-stages" | Out-Null
@'
config_version = 3
machine_id = "shortcut-test"
[tailnet]
enabled = false
auto_serve = false
fleet = false
[shell]
auto_check = false
auto_apply = false
[onboarding]
completed = true
'@ | Set-Content "$cfg/config.toml"
@'
schema=1
id="sample"
name="Sample"
api_version="1"
version="1.0.0"
entry="index.html"
permissions=["storage"]
'@ | Set-Content sample/module.toml
@'
<!doctype html><p>Shortcut target</p>
<script>
window.orqella.ready(context => {
  window.orqella.call("storage.set",{key:"target",value:context.client+":"+context.surface+":"+context.node.id});
});
</script>
'@ | Set-Content sample/index.html
& $core module install "$PWD/sample"
if ($LASTEXITCODE) { throw "Module install failed" }
$archive = "$PWD/orqella-shell-0.2.0.tar.gz"
$review = & $core shell install $archive | ConvertFrom-Json
if ($review.manifest.product.id -ne "io.orqella.focus") { throw "Unexpected product" }
$result = & $core shell install $archive --approve $review.digest --reviewed-connect $review.manifest.connect_report.tree_sha256 | ConvertFrom-Json
if (!$result.installed) { throw "Focus installation failed" }
$bundle = "$PWD/client/target/debug/bundle"
if ($IsWindows) {
  $exe = Resolve-Path "$bundle/nsis/*setup.exe"
  $install = Start-Process -FilePath $exe -ArgumentList "/S" -Wait -PassThru
  if ($install.ExitCode) { throw "Installer failed" }
  (Get-Item 'Registry::HKEY_CURRENT_USER\Software\Classes\orqella\shell\open\command').GetValue('')
} else {
  $app = "$bundle/macos/Orqella Desktop.app"
  & /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f $app
  if ($LASTEXITCODE) { throw "App registration failed" }
  plutil -lint $shortcut
  if ($LASTEXITCODE) { throw "Invalid shortcut" }
  plutil -extract CFBundleURLTypes json -o - "$app/Contents/Info.plist"
  if ($LASTEXITCODE) { throw "Missing scheme registration" }
}
$hub = Start-Process $core -ArgumentList "serve" -PassThru -NoNewWindow
try {
  for ($i=0; $i -lt 50; $i++) {
    if ($hub.HasExited) { throw "Daemon exited" }
    try { $health = Invoke-RestMethod "http://127.0.0.1:9477/healthz"; break } catch { Start-Sleep -Milliseconds 300 }
  }
  if (!$health.ok -or $health.version -ne "0.28.0") { throw "Unexpected hub" }
  if ($IsWindows) { Invoke-Item $shortcut } else {
    & /usr/bin/open $shortcut
    if ($LASTEXITCODE) { throw "Failed to open shortcut" }
  }
  $receipt = "$data/module-data/sample.json"
  for ($i=0; $i -lt 120; $i++) {
    if (Test-Path $receipt) {
      $target = (Get-Content $receipt -Raw | ConvertFrom-Json).target
      if ($target -ne "desktop:page:local") { throw "Unexpected view $target" }
      if ((& $core shell list | ConvertFrom-Json).default -ne "embedded") { throw "Default changed" }
      Write-Host "Native shortcut opened $target with the embedded default intact"
      return
    }
    Start-Sleep -Milliseconds 500
  }
  Get-Process -Name 'orqella*' -ErrorAction SilentlyContinue | Select-Object ProcessName,Id | Out-Host
  if ($IsMacOS -and !(Get-Content "$HOME/shortcut-ci-stages")) {
    Write-Host "No startup from file. Checking scheme registration independently."
    & /usr/bin/open "orqella://module/sample?hub=shortcut-test&node=local"
    Start-Sleep -Seconds 10
    Write-Host "Direct URI receipt: $(Test-Path $receipt)"
  }
  throw "Target never loaded"
} finally {
  Get-Content "$HOME/shortcut-ci-stages"
  if (!$hub.HasExited) { $hub.Kill($true); $hub.WaitForExit() }
}
