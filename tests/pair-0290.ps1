$ErrorActionPreference = "Stop"
if ($env:RUNNER_OS -ne "Windows" -or $env:GITHUB_ACTIONS -ne "true") { throw "Disposable Windows runner required" }
$env:ORQELLA_HOME = Join-Path $env:RUNNER_TEMP "test-hub"
if ($env:TEST_RUNNER -ne "github-hosted" -or $env:ORQELLA_OPENCODE) { throw "Clean hosted runner required" }
if (Get-Process -Name orqella,orqella-desktop -ErrorAction SilentlyContinue) { throw "Unexpected running installation" }
$core = "$env:LOCALAPPDATA\Programs\Orqella\bin\orqella.exe"
$setup = Resolve-Path "Orqella-Setup-0.29.0-windows-x86_64.exe"
if ((Test-Path $core) -or (Test-Path "$env:LOCALAPPDATA\Orqella Desktop") -or (Test-Path $env:ORQELLA_HOME)) {
  throw "Expected an unused machine"
}
# The installer starts a persistent daemon. Wait only for setup itself.
$install = Start-Process -FilePath $setup -ArgumentList "/S" -PassThru
if (!$install.WaitForExit(180000) -or $install.ExitCode) { throw "Combined setup failed" }
if ((Get-FileHash $core).Hash -ne (Get-FileHash "target\release\orqella.exe").Hash) { throw "Installed Core mismatch" }
$startup = & $core service status
if ($LASTEXITCODE -or !($startup -like "*`"$core`" serve*")) { throw "Expected installed startup command" }
if (!(Test-Path "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Orqella\Orqella Dashboard.lnk")) { throw "Dashboard link missing" }
$started = $null
for ($i=0; $i -lt 50; $i++) {
  try { $started = Invoke-RestMethod "http://127.0.0.1:9477/healthz"; break } catch { Start-Sleep -Milliseconds 300 }
}
if (!$started.ok -or $started.version -ne "0.29.0" -or $started.commit -ne $env:ORQELLA_BUILD_COMMIT) { throw "Installer did not start the reviewed daemon" }
$launched = @(Get-Process -Name orqella | Where-Object { $_.Path -eq $core })
if ($launched.Count -ne 1) { throw "Expected one installed service" }
$launched[0].Kill($true)
$launched[0].WaitForExit()
Write-Host "Verified combined setup, installed CLI, startup command, Start link and running version"
if (Test-Path "$env:ORQELLA_HOME\data\modules\agent-harness") { throw "Unexpected optional module" }
$env:ORQELLA_HOME = Join-Path $env:RUNNER_TEMP "pair-exercise"
$desktop = "$env:LOCALAPPDATA\Orqella Desktop\orqella-desktop.exe"
if (!(Test-Path $desktop)) { throw "Installed executable missing" }
$sig = Get-AuthenticodeSignature $desktop
if ($sig.Status -ne "Valid" -or !$sig.TimeStamperCertificate -or $sig.SignerCertificate.Subject -notmatch 'Griffin ONeill') { throw "Invalid installed executable" }
Get-FileHash $desktop
New-Item -Type Directory "$env:ORQELLA_HOME\config", sample, atlas, atlas\web, atlas\web\runtime | Out-Null
@'
config_version = 3
machine_id = "windows-test"
[tailnet]
enabled = false
auto_serve = false
fleet = false
[shell]
auto_check = false
auto_apply = false
[onboarding]
completed = true
'@ | Set-Content "$env:ORQELLA_HOME\config\config.toml"
@'
schema=1
id="sample"
name="Sample"
api_version="1"
version="1.0.0"
entry="index.html"
overview="index.html"
overview_default=true
permissions=["storage"]
'@ | Set-Content sample\module.toml
@'
<!doctype html><p>Windows WebView test</p>
<script>
window.orqella.ready(context => {
  window.orqella.call("storage.set",{key:"view",value:context.client+":"+context.surface});
});
</script>
'@ | Set-Content sample\index.html
& $core module install "$PWD\sample"
if ($LASTEXITCODE) { throw "Sample install failed" }
Copy-Item examples\atlas\shell.json atlas
Copy-Item examples\atlas\site\* atlas\web -Recurse
foreach ($name in "kit","surfaces","broker","origins","recording","apps","workspace","admin") {
  Copy-Item "shell-kit\$name.js" atlas\web\runtime
}
& $core shell pack "$PWD\atlas" | Out-Null
if ($LASTEXITCODE) { throw "Atlas packaging failed" }
function Activate($archive,$expected) {
  $review = & $core shell install $archive --activate | ConvertFrom-Json
  if ($review.manifest.product.id -ne $expected) { throw "Unexpected dashboard" }
  $extra = @()
  if ($review.manifest.connect_report) { $extra = @("--reviewed-connect",$review.manifest.connect_report.tree_sha256) }
  $result = & $core shell install $archive --activate --approve $review.digest @extra | ConvertFrom-Json
  if (!$result.installed) { throw "Dashboard activation failed" }
}
function Exercise($name, $surface) {
  $receipt = "$env:ORQELLA_HOME\data\module-data\sample.json"
  if (Test-Path $receipt) { Remove-Item $receipt }
  $hub = Start-Process $core -ArgumentList "serve" -PassThru -NoNewWindow
  try {
    for ($i=0; $i -lt 50; $i++) {
      if ($hub.HasExited) { throw "Hub exited" }
      try { $health = Invoke-RestMethod "http://127.0.0.1:9477/healthz"; break } catch { Start-Sleep -Milliseconds 300 }
    }
    if (!$health.ok -or $health.version -ne "0.29.0" -or $health.commit -ne $env:ORQELLA_BUILD_COMMIT) { throw "Wrong hub" }
    $app = Start-Process $desktop -PassThru
    try {
      if ($surface -eq "page") {
        # Both official builds start on Home. Open the sample via the
        # installed WebView's own controls, scoped to this runner window.
        $select = {
          param($appId)
          $ErrorActionPreference = "Stop"
          Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
          $buttons = [System.Windows.Automation.PropertyCondition]::new(
            [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
            [System.Windows.Automation.ControlType]::Button)
          for ($n=0; $n -lt 60; $n++) {
            Start-Sleep -Milliseconds 500
            $handle = (Get-Process -Id $appId).MainWindowHandle
            if ($handle -eq [IntPtr]::Zero) { continue }
            $window = [System.Windows.Automation.AutomationElement]::FromHandle($handle)
            $items = $window.FindAll([System.Windows.Automation.TreeScope]::Descendants,$buttons)
            foreach ($item in $items) {
              if ($item.Current.Name -notmatch '^(?:\W\s*)?Sample$|^Open Sample on |Open Sample \W|Sample is installed on ') { continue }
              $invoke = $null
              if ($item.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern,[ref]$invoke)) {
                $invoke.Invoke()
                Write-Host "Selected Sample in Desktop via UI Automation"
                return
              }
            }
          }
          throw "Sample action missing from WebView ($($items.Count) buttons)"
        }
        & powershell.exe -NoProfile -NonInteractive -Command $select -Args $app.Id
        if ($LASTEXITCODE) { throw "Failed to open Sample in $name" }
      }
      for ($i=0; $i -lt 120; $i++) {
        if ($app.HasExited) { throw "Desktop exited" }
        if (Test-Path $receipt) {
          $view = (Get-Content $receipt -Raw | ConvertFrom-Json).view
          if ($view -ne "desktop:$surface") { throw "Unexpected view $view" }
          Write-Host "$name loaded the sample in the installed Desktop WebView: $view"
          return
        }
        Start-Sleep -Milliseconds 500
      }
      throw "$name did not mount the sample"
    } finally {
      if (!$app.HasExited) { $app.Kill($true); $app.WaitForExit() }
    }
  } finally {
    if (!$hub.HasExited) { $hub.Kill($true); $hub.WaitForExit() }
  }
}
Activate "$PWD\atlas\dist\orqella-shell-0.1.6.tar.gz" "io.orqella.examples.atlas"
Exercise "Atlas" "overview"
Activate "$PWD\orqella-shell-0.10.2.tar.gz" "io.orqella.shell"
Exercise "Dashboard 0.10.2" "page"
& $core shell reset | Out-Null
if ($LASTEXITCODE) { throw "Offline reset failed" }
Exercise "Embedded recovery" "page"
