$ErrorActionPreference = "Stop"
if ($env:GITHUB_ACTIONS -ne "true" -or $env:ORQELLA_HOME) { throw "Needs a fresh hosted runner" }
$link = 'orqella://module/sample?hub=shortcut-test&node=local'
if ($IsWindows) {
  $cfg = "$env:APPDATA/orqella"
  $data = "$env:LOCALAPPDATA/orqella"
  $core = "$PWD/orqella.exe"
  $shortcut = "$env:RUNNER_TEMP/Sample.url"
  Set-Content -LiteralPath $shortcut -Value "[InternetShortcut]`r`nURL=$link`r`n" -Encoding ascii -NoNewline
} else {
  $cfg = $data = "$HOME/Library/Application Support/orqella"
  $core = "$PWD/orqella"
  $shortcut = "$env:RUNNER_TEMP/Sample.inetloc"
  $escaped = $link.Replace('&','&amp;')
  Set-Content -LiteralPath $shortcut -Value "<?xml version=`"1.0`" encoding=`"UTF-8`"?>`n<plist version=`"1.0`"><dict><key>URL</key><string>$escaped</string></dict></plist>" -Encoding utf8NoBOM
}
if ((Test-Path $cfg) -or (Test-Path $data) -or !(Test-Path $shortcut)) { throw "Wrong initial state" }
New-Item -ItemType Directory $cfg, sample | Out-Null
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
<!doctype html><p>Shortcut target</p><label>Draft <input id="draft"></label>
<button id="inspect">Inspect fixture draft</button>
<script>
window.orqella.ready(async context => {
  const draft = document.querySelector("#draft");
  draft.value = "Unsent fixture note";
  // Start in the editor, as a user composing the note would. Do this
  // once, never when returning from Settings or activating the window.
  draft.focus();
  // Report only the comparison. No code restores an input or stores its value.
  const inspect = document.querySelector("#inspect");
  let checks = 0;
  inspect.onclick = () => {
    ++checks;
    const ok = draft.value === "Unsent fixture note" && draft.isConnected;
    inspect.textContent = (ok ? "Draft intact " : "Draft changed ") + checks;
    window.orqella.call("storage.set", { key: "checked", value: ok ? checks : -1 });
  };
  // Store only a page-load marker. The draft has no save or restore code.
  await window.orqella.call("storage.set",{key:"load",value:Math.random().toString(36)});
  window.orqella.call("storage.set",{key:"target",value:context.client+":"+context.surface+":"+context.node.id});
});
</script>
'@ | Set-Content sample/index.html
& $core module install "$PWD/sample"
if ($LASTEXITCODE) { throw "Module install failed" }
$archive = "$PWD/orqella-shell-0.2.1.tar.gz"
$review = & $core shell install $archive | ConvertFrom-Json
if ($review.manifest.product.id -ne "io.orqella.focus") { throw "Unexpected product" }
$result = & $core shell install $archive --approve $review.digest --reviewed-connect $review.manifest.connect_report.tree_sha256 | ConvertFrom-Json
if (!$result.installed) { throw "Focus installation failed" }
if ($IsWindows) {
  $exe = Resolve-Path "client/target/debug/bundle/nsis/*0.7.3*setup.exe"
  # Packaging patches the bundle marker. Compare against the executable
  # inside this exact installer, before any installed app is launched.
  $unpacked = "$env:RUNNER_TEMP\reviewed-nsis"
  & 7z x "-o$unpacked" $exe.Path orqella-desktop.exe
  if ($LASTEXITCODE) { throw "Could not inspect the NSIS package" }
  $expected = (Get-FileHash "$unpacked\orqella-desktop.exe").Hash
  $install = Start-Process -FilePath $exe -ArgumentList "/S" -Wait -PassThru
  if ($install.ExitCode) { throw "Installer failed" }
  $installed = "$env:LOCALAPPDATA\Orqella Desktop\orqella-desktop.exe"
  if ((Get-FileHash $installed).Hash -ne $expected) { throw "Unexpected test executable" }
  Get-FileHash $installed
  (Get-Item 'Registry::HKEY_CURRENT_USER\Software\Classes\orqella\shell\open\command').GetValue('')
} else {
  $app = "$PWD/client/target/debug/bundle/macos/Orqella Desktop.app"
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
  if (!$health.ok -or $health.version -ne "0.29.0" -or $health.commit -ne "b345129") { throw "Unexpected hub" }
  if ($IsWindows) { Invoke-Item $shortcut } else {
    & /usr/bin/open $shortcut
    if ($LASTEXITCODE) { throw "Failed to open shortcut" }
  }
  $receipt = "$data/module-data/sample.json"
  for ($i=0; $i -lt 120; $i++) {
    if ((Test-Path $receipt) -and (Get-Content $receipt -Raw | ConvertFrom-Json).target) {
      $target = (Get-Content $receipt -Raw | ConvertFrom-Json).target
      if ($target -ne "desktop:page:local") { throw "Unexpected view $target" }
      if ((& $core shell list | ConvertFrom-Json).default -ne "embedded") { throw "Default changed" }
      Write-Host "Native shortcut opened $target with the embedded default intact"
      if ($IsWindows) {
        $client = Get-Process -Name orqella-desktop | Where-Object { $_.Path -eq $installed }
        if (@($client).Count -ne 1) { throw "Expected one installed Desktop" }
        & powershell.exe -NoProfile -NonInteractive -File tests/shortcut-dialog-071.ps1 -AppId $client.Id
        if ($LASTEXITCODE) { throw "Shortcut UI check failed" }
        $created = @(Get-ChildItem ([Environment]::GetFolderPath('DesktopDirectory')) -Filter 'Orqella - *.url')
        if ($created.Count -ne 1 -or (Get-Content -Raw -LiteralPath $created[0].FullName) -cne (Get-Content -Raw -LiteralPath $shortcut)) {
          throw "Created shortcut does not match the expected module, computer and hub"
        }
        $client.Kill($true)
        $client.WaitForExit()
        Remove-Item -LiteralPath $receipt
        Invoke-Item -LiteralPath $created[0].FullName
        for ($n=0; $n -lt 60; $n++) {
          Start-Sleep -Milliseconds 500
          if ((Test-Path $receipt) -and (Get-Content $receipt -Raw | ConvertFrom-Json).target) { break }
        }
        if ((Get-Content $receipt -Raw | ConvertFrom-Json).target -ne "desktop:page:local") { throw "Wrong destination" }
        if ((& $core shell list | ConvertFrom-Json).default -ne "embedded") { throw "Default changed" }
        Write-Host "Created shortcut passed a cold start with the original default"
        $before = (Get-Content $receipt -Raw | ConvertFrom-Json).load
        $live = @(Get-Process -Name orqella-desktop | Where-Object { $_.Path -eq $installed })
        if ($live.Count -ne 1 -or !$before) { throw "Expected a single live page" }
        function Inspect-Draft([string]$mode,[int]$expected) {
          & powershell.exe -NoProfile -NonInteractive -File tests/shortcut-dialog-071.ps1 -AppId $live[0].Id -Mode $mode
          $exit = $LASTEXITCODE
          $record = Get-Content $receipt -Raw | ConvertFrom-Json
          if ($record.load -cne $before) { throw "Module loaded again: $mode" }
          Write-Host "Unchanged page marker: $mode. Draft comparison: $($record.checked)"
          if ($exit) { throw "Windows controls check failed: $mode" }
          if ($record.checked -ne $expected) { throw "Unconfirmed input value: $mode" }
        }
        Inspect-Draft Before 1
        Start-Process $installed -ArgumentList '--settings'
        Inspect-Draft Stay 2
        if ((& $core shell list | ConvertFrom-Json).default -ne "embedded") { throw "Default changed" }
        Write-Host "Stay retained the live page, draft and default"
        foreach ($mode in 'Mismatch','Offline') {
          $client = @(Get-Process -Name orqella-desktop | Where-Object { $_.Path -eq $installed })
          if ($client.Count -ne 1) { throw "Expected one test client" }
          $client[0].Kill($true)
          $client[0].WaitForExit()
          if ($mode -eq 'Mismatch') {
            Remove-Item -LiteralPath $receipt
            $wrong = "$env:RUNNER_TEMP/Other.url"
            (Get-Content -Raw $shortcut).Replace('hub=shortcut-test','hub=other-test') | Set-Content -LiteralPath $wrong -Encoding ascii -NoNewline
            Invoke-Item -LiteralPath $wrong
          } else {
            $hub.Kill($true)
            $hub.WaitForExit()
            Invoke-Item -LiteralPath $shortcut
          }
          for ($n=0; $n -lt 30; $n++) {
            Start-Sleep -Milliseconds 350
            $next = @(Get-Process -Name orqella-desktop -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $installed })
            if ($next.Count -eq 1) { break }
          }
          if ($next.Count -ne 1) { throw "Expected a new installed client" }
          & powershell.exe -NoProfile -NonInteractive -File tests/shortcut-dialog-071.ps1 -AppId $next[0].Id -Mode $mode
          if ($LASTEXITCODE -or (Test-Path $receipt)) { throw "Unexpected $mode result" }
          if ((& $core shell list | ConvertFrom-Json).default -ne "embedded") { throw "Default changed" }
          Write-Host "$mode did not open the module or change the default"
        }
      } else {
        function Check-Mac([string]$mode) {
          & swift tests/shortcut-dialog-071.swift $app $mode
          if ($LASTEXITCODE) { throw "macOS $mode failed: $LASTEXITCODE" }
          if ((& $core shell list | ConvertFrom-Json).default -ne "embedded") { throw "Default changed" }
        }
        Check-Mac Create
        $created = @(Get-ChildItem "$HOME/Desktop" -Filter 'Orqella - *.inetloc')
        if ($created.Count -ne 1 -or (Get-Content -Raw -LiteralPath $created[0].FullName) -cne (Get-Content -Raw -LiteralPath $shortcut)) {
          throw "Created shortcut does not match the expected module, computer and hub"
        }
        Remove-Item -LiteralPath $receipt
        & /usr/bin/open $created[0].FullName
        if ($LASTEXITCODE) { throw "Created file did not open" }
        for ($n=0; $n -lt 60; $n++) {
          Start-Sleep -Milliseconds 500
          if ((Test-Path $receipt) -and (Get-Content $receipt -Raw | ConvertFrom-Json).target) { break }
        }
        if ((Get-Content $receipt -Raw | ConvertFrom-Json).target -ne "desktop:page:local") { throw "Wrong destination" }
        $before = (Get-Content $receipt -Raw | ConvertFrom-Json).load
        if (!$before) { throw "Expected a live page" }
        & /usr/bin/open -a $app 'orqella://settings'
        if ($LASTEXITCODE) { throw "Settings did not open" }
        Check-Mac Stay
        if ((Get-Content $receipt -Raw | ConvertFrom-Json).load -cne $before) { throw "Page changed after Stay" }
        Write-Host "Stay retained the live page, draft and default"
        Write-Host "Created shortcut passed a cold start with the original default"
        Remove-Item -LiteralPath $receipt
        foreach ($attempt in 1..12) {
          Write-Host "Cold launch $attempt, wrong hub"
          $wrong = "$env:RUNNER_TEMP/Other-$attempt.inetloc"
          (Get-Content -Raw $shortcut).Replace('hub=shortcut-test','hub=other-test') | Set-Content -LiteralPath $wrong -Encoding utf8NoBOM -NoNewline
          & /usr/bin/open $wrong
          if ($LASTEXITCODE) { throw "Cannot open alternate link" }
          try { Check-Mac Mismatch } finally {
            $alternate = & plutil -extract URL raw -o - $wrong
            if ($LASTEXITCODE -or $alternate -cne 'orqella://module/sample?hub=other-test&node=local') { throw 'Unexpected alternate link' }
            if (Test-Path $receipt) { throw "Wrong hub launched module" }
            if ((& $core shell list | ConvertFrom-Json).default -ne "embedded") { throw "Default changed" }
            Write-Host "No module receipt and unchanged default on wrong hub"
          }
          Write-Host "Cold launch $attempt, original hub"
          & /usr/bin/open $created[0].FullName
          if ($LASTEXITCODE) { throw "Cannot open created link" }
          Check-Mac Correct
          $result = Get-Content $receipt -Raw | ConvertFrom-Json
          if ($result.target -cne "desktop:page:local" -or !$result.load -or $result.load -ceq $before) { throw "Wrong cold launch target" }
          $before = $result.load
          Remove-Item -LiteralPath $receipt
        }
        $hub.Kill($true)
        $hub.WaitForExit()
        & /usr/bin/open $shortcut
        if ($LASTEXITCODE) { throw "Cannot open offline link" }
        Check-Mac Offline
        if (Test-Path $receipt) { throw "Offline launch reached module" }
      }
      return
    }
    Start-Sleep -Milliseconds 500
  }
  Get-Process -Name 'orqella*' -ErrorAction SilentlyContinue | Select-Object ProcessName,Id | Out-Host
  throw "Target never loaded"
} finally {
  if (!$hub.HasExited) { $hub.Kill($true); $hub.WaitForExit() }
}
