# Нажимает элемент управления WiFiCam по его AutomationId (x:Name в XAML) через UI Automation.
param([Parameter(Mandatory = $true)][string]$Id)
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$p = Get-Process WiFiCam -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
if (-not $p) { 'WiFiCam не запущен'; exit 1 }
$root = [System.Windows.Automation.AutomationElement]::FromHandle($p.MainWindowHandle)
$cond = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::AutomationIdProperty, $Id)
$el = $root.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $cond)
if (-not $el) { "элемент не найден: $Id"; exit 2 }
"found: $($el.Current.ControlType.ProgrammaticName) Name='$($el.Current.Name)'"
$pat = $null
if ($el.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$pat)) {
    $pat.Toggle()
    "toggled -> $($pat.Current.ToggleState)"
} elseif ($el.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$pat)) {
    $pat.Invoke()
    'invoked'
} else {
    'no supported pattern'
}
