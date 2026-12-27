# Универсальный помощник для UI-тестов WiFiCam: действия над элементами главного окна
# или окна «Настройки — WiFiCam» по AutomationId (x:Name в XAML).
#   -Action click  — настоящий клик мышью по центру элемента (со скроллом ScrollViewer при необходимости)
#   -Action toggle — TogglePattern.Toggle() (CheckBox/ToggleButton)
#   -Action text   — ValuePattern.SetValue (TextBox)
#   -Action range  — RangeValuePattern.SetValue (Slider)
#   -Action combo  — выбрать пункт выпадающего списка по индексу (0..N) через ExpandCollapse + SelectionItem
#   -Action state  — вывести состояние элемента (Toggle/Range/Value/IsEnabled)
#   -Title ''      — главное окно; иначе часть заголовка нужного окна (например 'Настройки')
param(
    [Parameter(Mandatory = $true)][string]$Id,
    [Parameter(Mandatory = $true)][ValidateSet('click', 'toggle', 'text', 'range', 'combo', 'state')][string]$Action,
    [string]$Value = '',
    [string]$Title = ''
)
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
public static class NativeWin {
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder sb, int max);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr h);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint a, uint b, bool f);
    [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
    public static List<IntPtr> Windows(uint pid) {
        var list = new List<IntPtr>();
        EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); if (p == pid) list.Add(h); return true; }, IntPtr.Zero);
        return list;
    }
    public static string Text(IntPtr h) {
        var sb = new StringBuilder(512); GetWindowText(h, sb, 512); return sb.ToString();
    }
    public static void Focus(IntPtr h) {
        for (int i = 0; i < 12; i++) {
            if (GetForegroundWindow() == h) return;
            IntPtr fg = GetForegroundWindow(); uint fgPid; uint fgT = GetWindowThreadProcessId(fg, out fgPid);
            uint cur = GetCurrentThreadId();
            AttachThreadInput(cur, fgT, true);
            keybd_event(0x12, 0, 0, UIntPtr.Zero);
            ShowWindow(h, 9); SetForegroundWindow(h); BringWindowToTop(h);
            keybd_event(0x12, 0, 2, UIntPtr.Zero);
            AttachThreadInput(cur, fgT, false);
            System.Threading.Thread.Sleep(200);
        }
    }
    public static void Click(int x, int y) {
        SetCursorPos(x, y); System.Threading.Thread.Sleep(80);
        mouse_event(2, 0, 0, 0, UIntPtr.Zero); System.Threading.Thread.Sleep(40);
        mouse_event(4, 0, 0, 0, UIntPtr.Zero);
    }
}
'@
[NativeWin]::SetProcessDPIAware() | Out-Null
$p = Get-Process WiFiCam -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $p) { 'WiFiCam not running'; exit 1 }
$h = [IntPtr]::Zero
foreach ($w in [NativeWin]::Windows([uint32]$p.Id)) {
    $t = [NativeWin]::Text($w)
    if (-not [NativeWin]::IsWindowVisible($w) -or $t.Length -eq 0) { continue }
    if ($Title.Length -eq 0) {
        if ($t -eq 'WiFiCam') { $h = $w; break }
    } elseif ($t -like "*$Title*") { $h = $w; break }
}
if ($h -eq [IntPtr]::Zero) { "window not found (title='$Title')"; exit 4 }
"window: '$([NativeWin]::Text($h))'"

$root = [System.Windows.Automation.AutomationElement]::FromHandle($h)
$cond = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::AutomationIdProperty, $Id)
$el = $root.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $cond)
if (-not $el) { "element not found: $Id"; exit 2 }

function Scroll-IntoView($el) {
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
}

switch ($Action) {
    'click' {
        [NativeWin]::Focus($h) | Out-Null
        Start-Sleep -Milliseconds 200
        Scroll-IntoView $el
        $r = $el.Current.BoundingRectangle
        $x = [int]($r.X + $r.Width / 2); $y = [int]($r.Y + $r.Height / 2)
        [NativeWin]::Click($x, $y)
        "clicked $Id at $x,$y"
    }
    'toggle' {
        $pat = $null
        if (-not $el.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$pat)) { 'no TogglePattern'; exit 3 }
        $pat.Toggle()
        Start-Sleep -Milliseconds 120
        "toggled $Id -> $($pat.Current.ToggleState)"
    }
    'text' {
        $pat = $null
        if (-not $el.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$pat)) { 'no ValuePattern'; exit 3 }
        $pat.SetValue($Value)
        Start-Sleep -Milliseconds 120
        "text $Id = '$($pat.Current.Value)'"
    }
    'range' {
        $pat = $null
        if (-not $el.TryGetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern, [ref]$pat)) { 'no RangeValuePattern'; exit 3 }
        $pat.SetValue([double]$Value)
        Start-Sleep -Milliseconds 120
        "range $Id = $($pat.Current.Value)"
    }
    'combo' {
        [NativeWin]::Focus($h) | Out-Null
        Start-Sleep -Milliseconds 200
        Scroll-IntoView $el
        $ec = $null
        if (-not $el.TryGetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern, [ref]$ec)) { 'no ExpandCollapsePattern'; exit 3 }
        $ec.Expand()
        Start-Sleep -Milliseconds 300
        $idx = [int]$Value
        # Пункты выпадающего списка WPF живут в отдельном popup-окне (дочернее окно процесса)
        $items = $el.FindAll([System.Windows.Automation.TreeScope]::Descendants,
            (New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::ControlTypeProperty, [System.Windows.Automation.ControlType]::ListItem)))
        if ($items.Count -le $idx) {
            # пробуем через popup-окно (RootElement -> окна процесса)
            $items = $null
            foreach ($w in [NativeWin]::Windows([uint32]$p.Id)) {
                if (-not [NativeWin]::IsWindowVisible($w)) { continue }
                $wr = [System.Windows.Automation.AutomationElement]::FromHandle($w)
                if (-not $wr) { continue }
                $found = $wr.FindAll([System.Windows.Automation.TreeScope]::Descendants,
                    (New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::ControlTypeProperty, [System.Windows.Automation.ControlType]::ListItem)))
                if ($found -and $found.Count -gt $idx) { $items = $found; break }
            }
        }
        if (-not $items -or $items.Count -le $idx) { "combo items not found (count=$($items.Count))"; try { $ec.Collapse() } catch { }; exit 5 }
        $item = $items[$idx]
        $sel = $null
        if ($item.TryGetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern, [ref]$sel)) {
            $sel.Select(); "combo $Id -> item[$idx] '$($item.Current.Name)'"
        } else {
            $r = $item.Current.BoundingRectangle
            [NativeWin]::Click([int]($r.X + $r.Width / 2), [int]($r.Y + $r.Height / 2)); "combo $Id -> clicked item[$idx] '$($item.Current.Name)'"
        }
        Start-Sleep -Milliseconds 200
        try { $ec.Collapse() } catch { }
    }
    'state' {
        $out = "id=$Id enabled=$($el.Current.IsEnabled) offscreen=$($el.Current.IsOffscreen)"
        foreach ($pt in @([System.Windows.Automation.TogglePattern]::Pattern, [System.Windows.Automation.RangeValuePattern]::Pattern, [System.Windows.Automation.ValuePattern]::Pattern, [System.Windows.Automation.SelectionPattern]::Pattern)) {
            $pat = $null
            if ($el.TryGetCurrentPattern($pt, [ref]$pat)) {
                if ($pt -eq [System.Windows.Automation.TogglePattern]::Pattern) { $out += " toggle=$($pat.Current.ToggleState)" }
                elseif ($pt -eq [System.Windows.Automation.RangeValuePattern]::Pattern) { $out += " range=$($pat.Current.Value)" }
                elseif ($pt -eq [System.Windows.Automation.ValuePattern]::Pattern) { $out += " value='$($pat.Current.Value)'" }
                elseif ($pt -eq [System.Windows.Automation.SelectionPattern]::Pattern) { $out += " selCount=$($pat.Current.GetSelection().Count)" }
            }
        }
        $out
    }
}
