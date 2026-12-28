# Выгружает все UIA-имена (тексты/подписи) окна WiFiCam в файл UTF-8 для поиска непереведённых строк.
param([string]$Title = '', [Parameter(Mandatory = $true)][string]$Out)
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
public static class DumpWin {
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder sb, int max);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    public static List<IntPtr> Windows(uint pid) {
        var list = new List<IntPtr>();
        EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); if (p == pid) list.Add(h); return true; }, IntPtr.Zero);
        return list;
    }
    public static string Text(IntPtr h) { var sb = new StringBuilder(512); GetWindowText(h, sb, 512); return sb.ToString(); }
}
'@
$p = Get-Process WiFiCam -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $p) { 'WiFiCam not running'; exit 1 }
$h = [IntPtr]::Zero
foreach ($w in [DumpWin]::Windows([uint32]$p.Id)) {
    if (-not [DumpWin]::IsWindowVisible($w)) { continue }
    $t = [DumpWin]::Text($w)
    if ($t.Length -eq 0) { continue }
    if ($Title.Length -eq 0) { if ($t -eq 'WiFiCam') { $h = $w; break } }
    elseif ($t -like "*$Title*") { $h = $w; break }
}
if ($h -eq [IntPtr]::Zero) { "window not found (title='$Title')"; exit 4 }
$root = [System.Windows.Automation.AutomationElement]::FromHandle($h)
$all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
$names = New-Object System.Collections.Generic.List[string]
foreach ($el in $all) {
    try {
        $n = $el.Current.Name
        if ($n -and $n.Trim().Length -gt 0) { $names.Add($n.Trim()) }
        $ht = $el.Current.HelpText
        if ($ht -and $ht.Trim().Length -gt 0) { $names.Add('[tip] ' + $ht.Trim()) }
    } catch { }
}
$names | Sort-Object -Unique | Set-Content -Path $Out -Encoding UTF8
"dumped $($names.Count) names to $Out"
