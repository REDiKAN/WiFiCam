using System.IO;
using System.Runtime.InteropServices;
using System.Windows;
using Microsoft.Win32;
using WiFiCam.Services;

namespace WiFiCam;

// Значок в системном трее, его меню, индикация состояний (запись/шторка/пауза), сворачивание в трей и автозапуск.
public partial class MainWindow
{
    private enum TrayBadge { Normal, Recording, Shutter, Pause }

    private System.Windows.Forms.NotifyIcon? _trayIcon;
    private System.Windows.Forms.ContextMenuStrip? _trayMenu;
    private System.Windows.Forms.ToolStripMenuItem? _trayShutterItem;
    private System.Windows.Forms.ToolStripMenuItem? _trayMirrorItem;
    private System.Windows.Forms.ToolStripMenuItem? _trayRecordItem;
    private readonly Dictionary<TrayBadge, (System.Drawing.Icon Icon, IntPtr Handle)> _trayIcons = new();
    private TrayBadge _lastTrayBadge = TrayBadge.Normal;
    private string _lastTrayTip = "";
    private bool _exiting;
    private bool _trayHintShown;

    [DllImport("user32.dll")]
    private static extern bool DestroyIcon(IntPtr hIcon);

    private void InitTray()
    {
        try
        {
            _trayIcon = new System.Windows.Forms.NotifyIcon
            {
                Icon = GetTrayIcon(TrayBadge.Normal),
                Text = "WiFiCam",
                Visible = true
            };
            _trayIcon.MouseClick += (_, e) =>
            {
                if (e.Button == System.Windows.Forms.MouseButtons.Left) Dispatcher.Invoke(ShowMainWindow);
            };
            _trayIcon.DoubleClick += (_, _) => Dispatcher.Invoke(ShowMainWindow);
            RebuildTrayMenu();
            UpdateTrayIconIfNeeded();
        }
        catch (Exception ex)
        {
            Log.Write("Tray init error: " + ex.Message);
        }

        // Автозапуск: синхронизируем запись в реестре с настройкой (путь к exe мог измениться).
        if (_settings.StartWithWindows) AutoStartService.Apply(true);

        // Запуск с ключом --minimized (автозапуск): окно сразу прячется в трей.
        bool startMinimized = Environment.GetCommandLineArgs()
            .Any(a => a.Equals("--minimized", StringComparison.OrdinalIgnoreCase));
        if (startMinimized)
        {
            Loaded += (_, _) => HideToTray(showHint: false);
        }
    }

    /// <summary>Строит (или перестраивает при смене языка) контекстное меню трея.</summary>
    private void RebuildTrayMenu()
    {
        if (_trayIcon == null) return;
        try
        {
            var menu = new System.Windows.Forms.ContextMenuStrip();

            var openItem = new System.Windows.Forms.ToolStripMenuItem(Loc.T("Открыть WiFiCam"));
            openItem.Font = new System.Drawing.Font(openItem.Font, System.Drawing.FontStyle.Bold);
            openItem.Click += (_, _) => Dispatcher.Invoke(ShowMainWindow);
            menu.Items.Add(openItem);
            menu.Items.Add(new System.Windows.Forms.ToolStripSeparator());

            _trayShutterItem = new System.Windows.Forms.ToolStripMenuItem(Loc.T("Шторка")) { CheckOnClick = false };
            _trayShutterItem.Click += (_, _) => Dispatcher.Invoke(ToggleShutter);
            menu.Items.Add(_trayShutterItem);

            _trayMirrorItem = new System.Windows.Forms.ToolStripMenuItem(Loc.T("Зеркало")) { CheckOnClick = false };
            _trayMirrorItem.Click += (_, _) => Dispatcher.Invoke(() =>
            {
                BtnMirror.IsChecked = !(BtnMirror.IsChecked == true);
                _pipeline.Mirror = BtnMirror.IsChecked == true;
            });
            menu.Items.Add(_trayMirrorItem);

            _trayRecordItem = new System.Windows.Forms.ToolStripMenuItem(Loc.T("Начать запись"));
            _trayRecordItem.Click += (_, _) => Dispatcher.Invoke(ToggleRecording);
            menu.Items.Add(_trayRecordItem);

            var snapshotItem = new System.Windows.Forms.ToolStripMenuItem(Loc.T("Снимок в буфер обмена"));
            snapshotItem.Click += (_, _) => Dispatcher.Invoke(TakeSnapshot);
            menu.Items.Add(snapshotItem);

            var settingsItem = new System.Windows.Forms.ToolStripMenuItem(Loc.T("Настройки…"));
            settingsItem.Click += (_, _) => Dispatcher.Invoke(() =>
            {
                ShowMainWindow();
                OpenSettingsWindow();
            });
            menu.Items.Add(settingsItem);

            menu.Opening += (_, _) =>
            {
                if (_trayShutterItem != null) _trayShutterItem.Checked = _pipeline.Shutter;
                if (_trayMirrorItem != null) _trayMirrorItem.Checked = _pipeline.Mirror;
                if (_trayRecordItem != null)
                    _trayRecordItem.Text = Loc.T(_recorder.IsRecording ? "Остановить запись" : "Начать запись");
            };

            menu.Items.Add(new System.Windows.Forms.ToolStripSeparator());
            var exitItem = new System.Windows.Forms.ToolStripMenuItem(Loc.T("Выход"));
            exitItem.Click += (_, _) => Dispatcher.Invoke(ExitApplication);
            menu.Items.Add(exitItem);

            var old = _trayMenu;
            _trayMenu = menu;
            _trayIcon.ContextMenuStrip = menu;
            try { old?.Dispose(); } catch { }
        }
        catch (Exception ex)
        {
            Log.Write("Tray menu error: " + ex.Message);
        }
    }

    private static System.Drawing.Icon LoadAppIcon()
    {
        try
        {
            string path = Path.Combine(AppContext.BaseDirectory, "app.ico");
            if (File.Exists(path)) return new System.Drawing.Icon(path);
        }
        catch { }
        return System.Drawing.SystemIcons.Application;
    }

    private void UninitTray()
    {
        try
        {
            if (_trayIcon != null)
            {
                _trayIcon.Visible = false;
                _trayIcon.Dispose();
                _trayIcon = null;
            }
            _trayMenu?.Dispose();
            _trayMenu = null;
        }
        catch { }
        foreach (var pair in _trayIcons.Values)
        {
            try { pair.Icon.Dispose(); } catch { }
            try { DestroyIcon(pair.Handle); } catch { }
        }
        _trayIcons.Clear();
    }

    /// <summary>Обновляет значок/подсказку трея при смене состояния: запись > шторка > пауза > обычное.</summary>
    private void UpdateTrayIconIfNeeded()
    {
        if (_trayIcon == null) return;
        bool recording = _recorder.IsRecording;
        bool shutter = _pipeline.Shutter;
        bool pause = _powerMode == PowerMode.Paused || _pausedByPhone;

        TrayBadge badge = recording ? TrayBadge.Recording
            : shutter ? TrayBadge.Shutter
            : pause ? TrayBadge.Pause
            : TrayBadge.Normal;

        if (badge != _lastTrayBadge)
        {
            var icon = GetTrayIcon(badge);
            if (icon != null) _trayIcon.Icon = icon;
            _lastTrayBadge = badge;
            Log.Write($"Tray icon -> {badge}");
        }

        string tip = BuildTrayTooltip(recording, shutter, pause);
        if (tip.Length > 63) tip = tip[..63];
        if (_trayIcon.Text != tip)
        {
            _trayIcon.Text = tip;
            _lastTrayTip = tip;
        }
    }

    private static string BuildTrayTooltip(bool recording, bool shutter, bool pause)
    {
        if (!recording && !shutter && !pause) return "WiFiCam";
        var parts = new List<string>();
        if (recording) parts.Add(Loc.T("запись"));
        if (shutter) parts.Add(Loc.T("шторка"));
        if (pause) parts.Add(Loc.T("пауза"));
        return "WiFiCam — " + string.Join(", ", parts);
    }

    /// <summary>Значок приложения с цветным бейджем состояния в правом нижнем углу (32×32, масштабируется оболочкой).</summary>
    private System.Drawing.Icon? GetTrayIcon(TrayBadge badge)
    {
        if (_trayIcons.TryGetValue(badge, out var cached)) return cached.Icon;
        try
        {
            using var bmp = new System.Drawing.Bitmap(32, 32, System.Drawing.Imaging.PixelFormat.Format32bppArgb);
            using (var g = System.Drawing.Graphics.FromImage(bmp))
            {
                g.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
                g.InterpolationMode = System.Drawing.Drawing2D.InterpolationMode.HighQualityBicubic;
                g.PixelOffsetMode = System.Drawing.Drawing2D.PixelOffsetMode.HighQuality;
                g.Clear(System.Drawing.Color.Transparent);

                bool drewBase = false;
                try
                {
                    string path = Path.Combine(AppContext.BaseDirectory, "app.ico");
                    if (File.Exists(path))
                    {
                        using var baseIcon = new System.Drawing.Icon(path, 32, 32);
                        g.DrawIcon(baseIcon, new System.Drawing.Rectangle(0, 0, 32, 32));
                        drewBase = true;
                    }
                }
                catch { }
                if (!drewBase)
                {
                    using var bg = new System.Drawing.SolidBrush(System.Drawing.Color.FromArgb(255, 59, 123, 255));
                    g.FillEllipse(bg, 1, 1, 30, 30);
                    using var fg = new System.Drawing.SolidBrush(System.Drawing.Color.White);
                    g.FillEllipse(fg, 9, 11, 14, 14);
                    g.FillRectangle(fg, 18, 15, 7, 6);
                }

                if (badge != TrayBadge.Normal)
                {
                    System.Drawing.Color fill = badge switch
                    {
                        TrayBadge.Recording => System.Drawing.Color.FromArgb(229, 72, 77),
                        TrayBadge.Shutter => System.Drawing.Color.FromArgb(31, 41, 55),
                        _ => System.Drawing.Color.FromArgb(240, 180, 60),
                    };
                    var circle = new System.Drawing.RectangleF(11.5f, 11.5f, 20f, 20f);
                    using (var br = new System.Drawing.SolidBrush(fill)) g.FillEllipse(br, circle);
                    using (var pen = new System.Drawing.Pen(System.Drawing.Color.White, 2f)) g.DrawEllipse(pen, circle);

                    if (badge == TrayBadge.Recording)
                    {
                        using var dot = new System.Drawing.SolidBrush(System.Drawing.Color.White);
                        g.FillEllipse(dot, 18.2f, 22.4f, 6.6f, 6.6f);
                    }
                    else if (badge == TrayBadge.Shutter)
                    {
                        using var pen = new System.Drawing.Pen(System.Drawing.Color.White, 2.6f)
                        {
                            StartCap = System.Drawing.Drawing2D.LineCap.Round,
                            EndCap = System.Drawing.Drawing2D.LineCap.Round
                        };
                        g.DrawLine(pen, 17.2f, 17.2f, 26.0f, 26.0f);
                        g.DrawLine(pen, 26.0f, 17.2f, 17.2f, 26.0f);
                    }
                    else // Pause
                    {
                        using var br = new System.Drawing.SolidBrush(System.Drawing.Color.FromArgb(31, 41, 55));
                        g.FillRectangle(br, 17.4f, 17.2f, 3.2f, 9.8f);
                        g.FillRectangle(br, 23.0f, 17.2f, 3.2f, 9.8f);
                    }
                }
            }

            try
            {
                // Тестовый хук: сохранить нарисованные значки состояний в PNG (WIFICAM_DUMP_TRAY_ICONS=<папка>).
                string? dumpDir = Environment.GetEnvironmentVariable("WIFICAM_DUMP_TRAY_ICONS");
                if (!string.IsNullOrEmpty(dumpDir))
                {
                    Directory.CreateDirectory(dumpDir);
                    bmp.Save(Path.Combine(dumpDir, $"tray_{badge}.png"), System.Drawing.Imaging.ImageFormat.Png);
                }
            }
            catch { }

            IntPtr h = bmp.GetHicon();
            var icon = System.Drawing.Icon.FromHandle(h);
            _trayIcons[badge] = (icon, h);
            return icon;
        }
        catch (Exception ex)
        {
            Log.Write("Tray icon draw error: " + ex.Message);
            return null;
        }
    }

    private void UpdateTrayShutterItem()
    {
        if (_trayShutterItem != null) _trayShutterItem.Checked = _pipeline.Shutter;
    }

    /// <summary>Прячет окно в трей (приложение и трансляция продолжают работать).</summary>
    private void HideToTray(bool showHint = true)
    {
        Hide();
        ShowInTaskbar = false;
        if (showHint && !_trayHintShown && _trayIcon != null)
        {
            _trayHintShown = true;
            try
            {
                _trayIcon.ShowBalloonTip(1500, "WiFiCam",
                    Loc.T("Приложение свёрнуто в трей и продолжает работать. Выход — через меню значка в трее."),
                    System.Windows.Forms.ToolTipIcon.Info);
            }
            catch { }
        }
    }

    private void ShowMainWindow()
    {
        if (!IsVisible) Show();
        ShowInTaskbar = true;
        if (WindowState == WindowState.Minimized) WindowState = WindowState.Normal;
        Activate();
        Topmost = true;
        Topmost = false;
        Focus();
    }

    private void ExitApplication()
    {
        _exiting = true;
        Close();
    }
}

/// <summary>Автозапуск WiFiCam при входе в Windows: HKCU\...\Run = "путь\WiFiCam.exe" --minimized.</summary>
public static class AutoStartService
{
    private const string RunKeyPath = @"Software\Microsoft\Windows\CurrentVersion\Run";
    private const string ValueName = "WiFiCam";

    public static void Apply(bool enabled)
    {
        try
        {
            using var key = Registry.CurrentUser.CreateSubKey(RunKeyPath);
            if (key == null) return;
            if (enabled)
            {
                string exe = Environment.ProcessPath ?? "";
                if (exe.Length == 0) return;
                key.SetValue(ValueName, $"\"{exe}\" --minimized");
            }
            else
            {
                key.DeleteValue(ValueName, throwOnMissingValue: false);
            }
        }
        catch
        {
            // реестр может быть недоступен — не критично
        }
    }
}
