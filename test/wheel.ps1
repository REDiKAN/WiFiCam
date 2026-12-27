# Прокрутка колесом мыши внутри окна процесса WiFiCam (по части заголовка). -Notches: >0 вверх, <0 вниз.
param([string]$Title = 'Настройки', [int]$Notches = -5)
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class WheelNative {
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder sb, int max);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, int dx, int dy, int data, UIntPtr extra);
    public static IntPtr Find(uint pid, string part) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            if (!IsWindowVisible(h)) return true;
            uint p; GetWindowThreadProcessId(h, out p);
            if (p != pid) return true;
            var sb = new StringBuilder(512); GetWindowText(h, sb, 512);
            if (sb.ToString().IndexOf(part, StringComparison.OrdinalIgnoreCase) >= 0) { found = h; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }
}
'@
[WheelNative]::SetProcessDPIAware() | Out-Null
$p = Get-Process WiFiCam -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $p) { 'WiFiCam not running'; exit 1 }
$h = [WheelNative]::Find([uint32]$p.Id, $Title)
if ($h -eq [IntPtr]::Zero) { 'window not found'; exit 2 }
$r = New-Object WheelNative+RECT
[WheelNative]::GetWindowRect($h, [ref]$r) | Out-Null
$x = [int](($r.Left + $r.Right) / 2); $y = [int](($r.Top + $r.Bottom) / 2)
[WheelNative]::SetCursorPos($x, $y) | Out-Null
Start-Sleep -Milliseconds 120
for ($i = 0; $i -lt [Math]::Abs($Notches); $i++) {
    [WheelNative]::mouse_event(0x0800, 0, 0, [int]([Math]::Sign($Notches) * 120), [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 70
}
"scrolled $Notches notches at $x,$y"
