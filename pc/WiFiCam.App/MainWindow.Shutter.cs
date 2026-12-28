using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;
using WiFiCam.Models;
using WiFiCam.Services;

namespace WiFiCam;

// Приватная шторка (экран шторки в виртуальную камеру: чёрный кадр, надпись, таймер, фон),
// глобальная горячая клавиша Ctrl+Alt+S и снимок текущего кадра в буфер обмена.
public partial class MainWindow
{
    private const int WmHotkey = 0x0312;
    private const int HotkeyId = 0x5743; // 'WC'
    private const uint ModAlt = 0x0001;
    private const uint ModControl = 0x0002;
    private const uint ModShift = 0x0004;
    private const uint ModNoRepeat = 0x4000;
    private const uint VkS = 0x53;

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool RegisterHotKey(IntPtr hWnd, int id, uint fsModifiers, uint vk);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool UnregisterHotKey(IntPtr hWnd, int id);

    private IntPtr _hotkeyHwnd = IntPtr.Zero;
    private bool _hotkeyRegistered;
    private string _shutterHotkeyText = "Ctrl+Alt+S";
    private DispatcherTimer? _snapshotFeedbackTimer;
    private readonly MicrophoneMeter _micMeter = new();

    /// <summary>Захват микрофона ПК для сигналограммы голоса на экране шторки (и в предпросмотре настроек).</summary>
    internal MicrophoneMeter MicrophoneMeter => _micMeter;

    /// <summary>Подготовка шторки и регистрация глобальной горячей клавиши после создания окна.</summary>
    private void InitShutter()
    {
        UpdateShutterUi();
        SourceInitialized += (_, _) =>
        {
            _hotkeyHwnd = new WindowInteropHelper(this).Handle;
            var source = HwndSource.FromHwnd(_hotkeyHwnd);
            source?.AddHook(WndProc);

            // Основная комбинация Ctrl+Alt+S; если занята другой программой — пробуем Ctrl+Alt+Shift+S.
            if (RegisterHotKey(_hotkeyHwnd, HotkeyId, ModControl | ModAlt | ModNoRepeat, VkS))
            {
                _hotkeyRegistered = true;
                _shutterHotkeyText = "Ctrl+Alt+S";
            }
            else if (RegisterHotKey(_hotkeyHwnd, HotkeyId, ModControl | ModAlt | ModShift | ModNoRepeat, VkS))
            {
                _hotkeyRegistered = true;
                _shutterHotkeyText = "Ctrl+Alt+Shift+S";
            }
            else
            {
                Log.Write("Hotkey Ctrl+Alt+S не зарегистрирована (занята другой программой)");
            }
            UpdateShutterUi();
        };
    }

    private void UninitShutter()
    {
        if (_hotkeyRegistered && _hotkeyHwnd != IntPtr.Zero)
        {
            try { UnregisterHotKey(_hotkeyHwnd, HotkeyId); } catch { }
            _hotkeyRegistered = false;
        }
    }

    private IntPtr WndProc(IntPtr hwnd, int msg, IntPtr wParam, IntPtr lParam, ref bool handled)
    {
        if (msg == WmHotkey && wParam.ToInt32() == HotkeyId)
        {
            ToggleShutter();
            handled = true;
        }
        return IntPtr.Zero;
    }

    private void ToggleShutter()
    {
        SetShutter(!_pipeline.Shutter);
    }

    private void SetShutter(bool enabled)
    {
        _pipeline.Shutter = enabled;
        Log.Write($"Shutter {(enabled ? "ON" : "OFF")}");
        UpdateShutterUi();
    }

    private void BtnShutter_Click(object sender, RoutedEventArgs e)
    {
        SetShutter(BtnShutter.IsChecked == true);
    }

    /// <summary>Содержимое экрана шторки (из окна настроек): сохранить и сразу применить к потоку.</summary>
    internal void ApplyShutterSettings(ShutterSettings settings)
    {
        _settings.Shutter = settings.Clone();
        _settingsService.Save(_settings);
        _pipeline.SetShutterSettings(_settings.Shutter);
        UpdateMicrophoneMeters();
        UpdateShutterUi();
    }

    /// <summary>Захват микрофонов нужен только при включённых сигналограммах (шторки и/или поверх видео).</summary>
    private void UpdateMicrophoneMeters()
    {
        try
        {
            if (_settings.Shutter.ShowSignalgram)
                _micMeter.Start(_settings.Shutter.MicDeviceName);
            else
                _micMeter.Stop();

            if (_settings.Signalgram.Enabled)
                _overlayMicMeter.Start(_settings.Signalgram.MicDeviceName);
            else
                _overlayMicMeter.Stop();
        }
        catch (Exception ex)
        {
            Log.Write("Microphone meter error: " + ex.Message);
        }
    }

    /// <summary>Сколько времени прошло с открытия шторки (для таймера в предпросмотре настроек).</summary>
    internal TimeSpan ShutterElapsed => _pipeline.ShutterElapsed;

    internal bool IsShutterOn => _pipeline.Shutter;

    /// <summary>Синхронизирует кнопку, оверлей на превью и пункт меню трея с состоянием шторки.</summary>
    private void UpdateShutterUi()
    {
        if (BtnShutter == null) return;
        bool on = _pipeline.Shutter;
        if (BtnShutter.IsChecked != on) BtnShutter.IsChecked = on;

        if (ShutterOverlay != null)
        {
            // Если у шторки задана своя надпись/таймер/фон, бейдж не показываем — в превью виден сам экран шторки.
            bool custom = _settings.Shutter.HasContent;
            ShutterOverlay.Visibility = on && !custom ? Visibility.Visible : Visibility.Collapsed;
            if (on && !custom && ShutterOverlay.Child is StackPanel sp && sp.Children.Count > 1 &&
                sp.Children[1] is TextBlock tb)
            {
                string hotkey = _hotkeyRegistered ? _shutterHotkeyText : Loc.T("горячая клавиша занята");
                string text = "  ·  " + hotkey;
                if (tb.Text != text) tb.Text = text;
            }
        }

        BtnShutter.ToolTip = _hotkeyRegistered
            ? Loc.F("Приватная шторка: экран-заглушка в виртуальную камеру ({0}). Надпись, таймер и фон — в «Настройки… → Шторка».", _shutterHotkeyText)
            : Loc.T("Приватная шторка: экран-заглушка в виртуальную камеру. Надпись, таймер и фон — в «Настройки… → Шторка».");
        UpdateTrayShutterItem();
    }

    // --------------------------------------------------------------- снимок кадра

    private void BtnSnapshot_Click(object sender, RoutedEventArgs e)
    {
        TakeSnapshot();
    }

    /// <summary>Копирует текущий кадр (как в превью, с зеркалом/поворотом/шторкой) в буфер обмена.</summary>
    private void TakeSnapshot()
    {
        if (!_pipeline.TryGetSnapshot(out byte[] bgra, out int w, out int h) || bgra.Length == 0)
        {
            ShowSnapshotFeedback(Loc.T("Нет кадра"));
            return;
        }
        try
        {
            var bmp = BitmapSource.Create(w, h, 96, 96, PixelFormats.Bgra32, null, bgra, w * 4);
            bmp.Freeze();
            bool copied = false;
            for (int attempt = 0; attempt < 5 && !copied; attempt++)
            {
                try
                {
                    System.Windows.Clipboard.SetImage(bmp);
                    copied = true;
                }
                catch (COMException)
                {
                    Thread.Sleep(60); // буфер обмена занят другим приложением — пробуем ещё раз
                }
            }
            if (copied)
            {
                Log.Write($"Snapshot {w}x{h} -> clipboard");
                ShowSnapshotFeedback(Loc.T("Скопировано ✓"));
            }
            else
            {
                ShowSnapshotFeedback(Loc.T("Буфер занят"));
            }
        }
        catch (Exception ex)
        {
            Log.Write("Snapshot error: " + ex.Message);
            ShowSnapshotFeedback(Loc.T("Ошибка"));
        }
    }

    /// <summary>Кратковременная надпись на кнопке «Снимок в буфер».</summary>
    private void ShowSnapshotFeedback(string buttonText)
    {
        if (BtnSnapshot == null) return;
        BtnSnapshot.Content = buttonText;
        var timer = _snapshotFeedbackTimer;
        if (timer == null)
        {
            timer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(1600) };
            timer.Tick += (_, _) =>
            {
                timer.Stop();
                if (BtnSnapshot != null) BtnSnapshot.Content = Loc.T("Снимок в буфер");
            };
            _snapshotFeedbackTimer = timer;
        }
        timer.Stop();
        timer.Start();
    }
}
