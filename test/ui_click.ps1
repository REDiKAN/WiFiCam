# Real mouse click on a WiFiCam control identified by AutomationId (x:Name in XAML).
# If the control is outside the visible part of a ScrollViewer, scrolls it into view first.
param([Parameter(Mandatory = $true)][string]$Id)
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class NativeClick {
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr h);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint idAttach, uint idAttachTo, bool fAttach);
    [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
}
'@
[NativeClick]::SetProcessDPIAware() | Out-Null
$p = Get-Process WiFiCam -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
if (-not $p) { 'WiFiCam not running'; exit 1 }
$h = $p.MainWindowHandle

$ok = $false
for ($i = 0; $i -lt 12; $i++) {
    if ([NativeClick]::GetForegroundWindow() -eq $h) { $ok = $true; break }
    $fg = [NativeClick]::GetForegroundWindow()
    $fgPid = [uint32]0
    $fgThread = [NativeClick]::GetWindowThreadProcessId($fg, [ref]$fgPid)
    $cur = [NativeClick]::GetCurrentThreadId()
    [NativeClick]::AttachThreadInput($cur, $fgThread, $true) | Out-Null
    [NativeClick]::keybd_event(0x12, 0, 0, [UIntPtr]::Zero)
    [NativeClick]::ShowWindow($h, 9) | Out-Null
    [NativeClick]::SetForegroundWindow($h) | Out-Null
    [NativeClick]::BringWindowToTop($h) | Out-Null
    [NativeClick]::keybd_event(0x12, 0, 2, [UIntPtr]::Zero)
    [NativeClick]::AttachThreadInput($cur, $fgThread, $false) | Out-Null
    Start-Sleep -Milliseconds 200
}
if (-not $ok) { "could not bring window to foreground"; exit 3 }

Start-Sleep -Milliseconds 200
$root = [System.Windows.Automation.AutomationElement]::FromHandle($h)
$cond = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::AutomationIdProperty, $Id)
$el = $root.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $cond)
if (-not $el) { "element not found: $Id"; exit 2 }

# Прокрутка ScrollViewer, пока элемент не окажется в видимой области окна.
$scroll = $null
try {
    $sc = $root.FindFirst([System.Windows.Automation.TreeScope]::Descendants,
        (New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::IsScrollPatternAvailableProperty, $true)))
    if ($sc) { $scroll = $sc.GetCurrentPattern([System.Windows.Automation.ScrollPattern]::Pattern) }
} catch { }
$wr = $root.Current.BoundingRectangle
for ($i = 0; $i -lt 25; $i++) {
    $r = $el.Current.BoundingRectangle
    if ($r.Width -le 0 -or $r.Height -le 0) { break }
    $cy = $r.Y + $r.Height / 2
    if ($cy -ge ($wr.Y + 45) -and $cy -le ($wr.Y + $wr.Height - 25)) { break }
    if (-not $scroll -or -not $scroll.Current.VerticallyScrollable) { break }
    $amount = if ($cy -gt $wr.Y) { [System.Windows.Automation.ScrollAmount]::LargeIncrement } else { [System.Windows.Automation.ScrollAmount]::LargeDecrement }
    $scroll.Scroll([System.Windows.Automation.ScrollAmount]::NoAmount, $amount)
    Start-Sleep -Milliseconds 150
}

$r = $el.Current.BoundingRectangle
$x = [int]($r.X + $r.Width / 2)
$y = [int]($r.Y + $r.Height / 2)
[NativeClick]::SetCursorPos($x, $y) | Out-Null
Start-Sleep -Milliseconds 80
[NativeClick]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero)
Start-Sleep -Milliseconds 40
[NativeClick]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
"clicked $Id at $x,$y"
