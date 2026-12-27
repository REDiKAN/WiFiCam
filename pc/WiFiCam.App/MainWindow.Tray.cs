using System.IO;
using System.Windows;
using Microsoft.Win32;
using WiFiCam.Services;

namespace WiFiCam;

// Значок в системном трее, его меню, сворачивание в трей при закрытии окна и автозапуск с Windows.
public partial class MainWindow
{
    private System.Windows.Forms.NotifyIcon? _trayIcon;
    private System.Windows.Forms.ContextMenuStrip? _trayMenu;
    private System.Windows.Forms.ToolStripMenuItem? _trayShutterItem;
    private System.Windows.Forms.ToolStripMenuItem? _trayMirrorItem;
    private bool _exiting;
    private bool _trayHintShown;

    private void InitTray()
    {
        try
        {
            var menu = new System.Windows.Forms.ContextMenuStrip();

            var openItem = new System.Windows.Forms.ToolStripMenuItem("Открыть WiFiCam");
            openItem.Font = new System.Drawing.Font(openItem.Font, System.Drawing.FontStyle.Bold);
            openItem.Click += (_, _) => Dispatcher.Invoke(ShowMainWindow);
            menu.Items.Add(openItem);
            menu.Items.Add(new System.Windows.Forms.ToolStripSeparator());

            _trayShutterItem = new System.Windows.Forms.ToolStripMenuItem("Шторка") { CheckOnClick = false };
            _trayShutterItem.Click += (_, _) => Dispatcher.Invoke(ToggleShutter);
            menu.Items.Add(_trayShutterItem);

            _trayMirrorItem = new System.Windows.Forms.ToolStripMenuItem("Зеркало") { CheckOnClick = false };
            _trayMirrorItem.Click += (_, _) => Dispatcher.Invoke(() =>
            {
                BtnMirror.IsChecked = !(BtnMirror.IsChecked == true);
                _pipeline.Mirror = BtnMirror.IsChecked == true;
            });
            menu.Items.Add(_trayMirrorItem);

            var snapshotItem = new System.Windows.Forms.ToolStripMenuItem("Снимок в буфер обмена");
            snapshotItem.Click += (_, _) => Dispatcher.Invoke(TakeSnapshot);
            menu.Items.Add(snapshotItem);

            menu.Opening += (_, _) =>
            {
                if (_trayShutterItem != null) _trayShutterItem.Checked = _pipeline.Shutter;
                if (_trayMirrorItem != null) _trayMirrorItem.Checked = _pipeline.Mirror;
            };

            menu.Items.Add(new System.Windows.Forms.ToolStripSeparator());
            var exitItem = new System.Windows.Forms.ToolStripMenuItem("Выход");
            exitItem.Click += (_, _) => Dispatcher.Invoke(ExitApplication);
            menu.Items.Add(exitItem);
            _trayMenu = menu;

            _trayIcon = new System.Windows.Forms.NotifyIcon
            {
                Icon = LoadAppIcon(),
                Text = "WiFiCam",
                Visible = true,
                ContextMenuStrip = menu
            };
            _trayIcon.MouseClick += (_, e) =>
            {
                if (e.Button == System.Windows.Forms.MouseButtons.Left) Dispatcher.Invoke(ShowMainWindow);
            };
            _trayIcon.DoubleClick += (_, _) => Dispatcher.Invoke(ShowMainWindow);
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
                    "Приложение свёрнуто в трей и продолжает работать. Выход — через меню значка в трее.",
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

    private void TrayCheck_Click(object sender, RoutedEventArgs e)
    {
        _settings.MinimizeToTray = TrayCheck.IsChecked == true;
        _settingsService.Save(_settings);
    }

    private void AutoStartCheck_Click(object sender, RoutedEventArgs e)
    {
        _settings.StartWithWindows = AutoStartCheck.IsChecked == true;
        _settingsService.Save(_settings);
        AutoStartService.Apply(_settings.StartWithWindows);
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
