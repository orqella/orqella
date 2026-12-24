param([Parameter(Mandatory)][int]$AppId)
$ErrorActionPreference = "Stop"
if ($env:GITHUB_ACTIONS -ne "true" -or $env:RUNNER_OS -ne "Windows") { throw "Disposable runner required" }
Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes,System.Windows.Forms
$desktop = [Environment]::GetFolderPath("DesktopDirectory")
if (!$desktop -or (Get-ChildItem $desktop -Filter 'Orqella - *.url')) { throw "Needs a clean Desktop" }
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
          $item.SetFocus()
          if (!$item.Current.HasKeyboardFocus) { throw "Focus did not reach Shortcuts" }
          [System.Windows.Forms.SendKeys]::SendWait('{ENTER}')
          Write-Host "Selected Shortcuts with Enter"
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
