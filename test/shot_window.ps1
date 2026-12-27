# Снимок окна процесса (через PrintWindow, окно может быть не на переднем плане).
# -Title '' — главное окно WiFiCam; иначе часть заголовка нужного окна (например 'Настройки').
param(
    [string]$Out = (Join-Path $PSScriptRoot 'app_window.png'),
    [string]$ProcName = 'WiFiCam',
    [string]$Title = ''
)
$code = @'
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Text;
public static class WinShot {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT r);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hWnd, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder sb, int max);
    public static List<IntPtr> Windows(uint pid) {
        var list = new List<IntPtr>();
        EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); if (p == pid) list.Add(h); return true; }, IntPtr.Zero);
        return list;
    }
    public static string Title(IntPtr h) { var sb = new StringBuilder(512); GetWindowText(h, sb, 512); return sb.ToString(); }
    public static string Shot(IntPtr h, string path) {
        SetProcessDPIAware();
        RECT r; if (!GetWindowRect(h, out r)) return "no rect";
        int w = r.Right - r.Left, hh = r.Bottom - r.Top;
        using (var bmp = new Bitmap(w, hh)) {
            using (var g = Graphics.FromImage(bmp)) {
                IntPtr hdc = g.GetHdc();
                bool ok = PrintWindow(h, hdc, 2);
                g.ReleaseHdc(hdc);
                if (!ok) return "PrintWindow failed";
            }
            bmp.Save(path, ImageFormat.Png);
        }
        return w + "x" + hh;
    }
}
'@
Add-Type -TypeDefinition $code -ReferencedAssemblies System.Drawing
$p = Get-Process $ProcName -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $p) { 'no process'; exit 1 }
$h = [IntPtr]::Zero
foreach ($w in [WinShot]::Windows([uint32]$p.Id)) {
    if (-not [WinShot]::IsWindowVisible($w)) { continue }
    $t = [WinShot]::Title($w)
    if ($t.Length -eq 0) { continue }
    if ($Title.Length -eq 0) {
        if ($t -eq 'WiFiCam') { $h = $w; break }
    } elseif ($t -like "*$Title*") { $h = $w; break }
}
if ($h -eq [IntPtr]::Zero) { "window not found (title='$Title')"; exit 4 }
"[$([WinShot]::Title($h))] " + [WinShot]::Shot($h, $Out)
