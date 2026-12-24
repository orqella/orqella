param([Parameter(Mandatory)][int]$AppId, [ValidateSet('Create','Mismatch','Offline','Stay')][string]$Mode='Create')
$ErrorActionPreference = "Stop"
if ($env:GITHUB_ACTIONS -ne "true" -or $env:RUNNER_OS -ne "Windows") { throw "Disposable runner required" }
Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes,System.Windows.Forms
$desktop = [Environment]::GetFolderPath("DesktopDirectory")
if ($Mode -eq 'Create' -and (!$desktop -or (Get-ChildItem $desktop -Filter 'Orqella - *.url'))) { throw "Needs a clean Desktop" }
$owner = [System.Windows.Automation.PropertyCondition]::new(
  [System.Windows.Automation.AutomationElement]::ProcessIdProperty, $AppId)
$buttons = [System.Windows.Automation.PropertyCondition]::new(
  [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
  [System.Windows.Automation.ControlType]::Button)
function Select-Action([string]$name, [switch]$Dialog) {
  for ($n=0; $n -lt 60; $n++) {
    Start-Sleep -Milliseconds 350
    $roots = [System.Windows.Automation.AutomationElement]::RootElement.FindAll(
      [System.Windows.Automation.TreeScope]::Children, $owner)
    $seen = @()
    foreach ($window in $roots) {
      if ($Dialog -and $window.Current.Name -ne "Orqella Desktop") { continue }
      $items = $window.FindAll([System.Windows.Automation.TreeScope]::Descendants,$buttons)
      foreach ($item in $items) {
        $seen += $item.Current.Name
        if ($item.Current.Name.Trim() -ne $name -or !$item.Current.IsEnabled) { continue }
        if ($name -eq 'Shortcuts') {
          # WebView2 exposes the popup trigger as an expandable control.
          $popup = $null
          if (!$item.TryGetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern,[ref]$popup)) {
            throw "Unexpected patterns: $(($item.GetSupportedPatterns() | ForEach-Object { $_.ProgrammaticName }) -join ',')"
          }
          $popup.Expand()
          Write-Host "Selected Shortcuts via Expand"
          return
        }
        $invoke = $null
        if ($item.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern,[ref]$invoke)) {
          $invoke.Invoke()
          Write-Host "Selected $name"
          return
        }
      }
    }
  }
  throw "No $name in the installed Desktop. Fixture controls: $($seen -join ', ')"
}
if ($Mode -eq 'Stay') {
  Select-Action 'Reconnect local service'
  $all = [System.Windows.Automation.Condition]::TrueCondition
  for ($n=0; $n -lt 30; $n++) {
    Start-Sleep -Milliseconds 350
    $roots = [System.Windows.Automation.AutomationElement]::RootElement.FindAll(
      [System.Windows.Automation.TreeScope]::Children, $owner)
    $names = @($roots | ForEach-Object {
      $_.FindAll([System.Windows.Automation.TreeScope]::Descendants,$all) | ForEach-Object { $_.Current.Name }
    }) -join ' '
    if ($names.Contains('Open a new dashboard session on this computer?') -and $names.Contains('Unsaved drafts')) { break }
  }
  if ($n -eq 30) { throw 'Missing reconnect warning' }
  Select-Action 'Stay'
  Select-Action 'Close settings'
  for ($n=0; $n -lt 30; $n++) {
    Start-Sleep -Milliseconds 350
    $roots = [System.Windows.Automation.AutomationElement]::RootElement.FindAll(
      [System.Windows.Automation.TreeScope]::Children, $owner)
    foreach ($window in $roots) {
      foreach ($item in $window.FindAll([System.Windows.Automation.TreeScope]::Descendants,$all)) {
        if ($item.Current.ControlType -ne [System.Windows.Automation.ControlType]::Edit) { continue }
        $value = $null
        if ($item.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern,[ref]$value) -and
            $value.Current.Value -ceq 'Unsent fixture note') { Write-Host 'Verified draft'; exit 0 }
      }
    }
  }
  throw 'Missing draft after Stay'
}
if ($Mode -ne 'Create') {
  if ($Mode -eq 'Offline') { Select-Action 'Use Local Service' }
  $expected = if ($Mode -eq 'Mismatch') { 'Could not open Focus.*hub identity' } else { 'service is stopped or unreachable' }
  $all = [System.Windows.Automation.Condition]::TrueCondition
  for ($n=0; $n -lt 70; $n++) {
    Start-Sleep -Milliseconds 400
    $roots = [System.Windows.Automation.AutomationElement]::RootElement.FindAll(
      [System.Windows.Automation.TreeScope]::Children, $owner)
    foreach ($window in $roots) {
      $items = $window.FindAll([System.Windows.Automation.TreeScope]::Descendants,$all)
      $names = @($items | ForEach-Object { $_.Current.Name })
      if (($names -join ' ') -match $expected) {
        Write-Host "Verified recovery message: $Mode"
        exit 0
      }
    }
  }
  throw "Missing $Mode guidance. Available fixture controls: $(($names | Where-Object { $_ -match '^[a-zA-Z ]{3,45}$' }) -join ', ')"
}
Select-Action 'Shortcuts'
Select-Action 'Create desktop shortcut'
Select-Action 'Cancel' -Dialog
if (Get-ChildItem $desktop -Filter 'Orqella - *.url') { throw "Cancel wrote a file" }
Select-Action 'Create desktop shortcut'
Select-Action 'OK' -Dialog
for ($n=0; $n -lt 30; $n++) {
  if (Get-ChildItem $desktop -Filter 'Orqella - *.url') { Write-Host "Cancel and create passed"; exit 0 }
  Start-Sleep -Milliseconds 300
}
throw "Missing approved shortcut"
