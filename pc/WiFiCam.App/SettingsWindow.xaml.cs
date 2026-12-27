using System.Diagnostics;
using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;
using Microsoft.Win32;
using WiFiCam.Models;

namespace WiFiCam;

/// <summary>Окно настроек с вкладками: Общие, Оверлеи, Экономия батареи, Звук, Обновления, Локализация.</summary>
public partial class SettingsWindow : Window
{
    private const int PreviewW = 384;
    private const int PreviewH = 216;

    private static readonly Brush OkBrush = Freeze(new SolidColorBrush(Color.FromRgb(0x3F, 0xD1, 0x8A)));
    private static readonly Brush WarnBrush = Freeze(new SolidColorBrush(Color.FromRgb(0xF0, 0xB4, 0x3C)));

    private static Brush Freeze(Brush b)
    {
        b.Freeze();
        return b;
    }

    private readonly MainWindow _main;
    private readonly WriteableBitmap _previewBitmap;
    private readonly DispatcherTimer _previewTimer;
    private readonly DispatcherTimer _statusTimer;
    private bool _loading = true;
    private string _framePath = "";
    private string _wmImagePath = "";
    private long _lastPreviewFrameId = -1;
    private bool _noSignalShown;
    private bool _closed;

    private AppSettings S => _main.Settings;

    public SettingsWindow(MainWindow main)
    {
        _main = main;
        InitializeComponent();

        _previewBitmap = new WriteableBitmap(PreviewW, PreviewH, 96, 96, PixelFormats.Bgra32, null);
        PreviewImage.Source = _previewBitmap;

        _main.UpdateStateChanged += OnUpdateStateChanged;

        LoadGeneralFromSettings();
        LoadOverlayFromSettings();
        LoadPowerFromSettings();
        LoadSoundFromSettings();
        LoadUpdatesFromSettings();
        LoadLanguageFromSettings();
        SelectTab("general");
        _loading = false;

        _previewTimer = new DispatcherTimer(DispatcherPriority.Background) { Interval = TimeSpan.FromMilliseconds(66) };
        _previewTimer.Tick += PreviewTimer_Tick;
        _previewTimer.Start();

        _statusTimer = new DispatcherTimer(DispatcherPriority.Background) { Interval = TimeSpan.FromMilliseconds(250) };
        _statusTimer.Tick += StatusTimer_Tick;
        _statusTimer.Start();

        Closed += (_, _) =>
        {
            _closed = true;
            _previewTimer.Stop();
            _statusTimer.Stop();
            _main.UpdateStateChanged -= OnUpdateStateChanged;
        };
    }

    // ============================================================ вкладки

    private void SelectTab(string tab)
    {
        TabGeneral.IsChecked = tab == "general";
        TabOverlay.IsChecked = tab == "overlay";
        TabPower.IsChecked = tab == "power";
        TabSound.IsChecked = tab == "sound";
        TabUpdates.IsChecked = tab == "updates";
        TabLocale.IsChecked = tab == "locale";

        GeneralPanel.Visibility = tab == "general" ? Visibility.Visible : Visibility.Collapsed;
        OverlayPanel.Visibility = tab == "overlay" ? Visibility.Visible : Visibility.Collapsed;
        PowerPanel.Visibility = tab == "power" ? Visibility.Visible : Visibility.Collapsed;
        SoundPanel.Visibility = tab == "sound" ? Visibility.Visible : Visibility.Collapsed;
        UpdatesPanel.Visibility = tab == "updates" ? Visibility.Visible : Visibility.Collapsed;
        LocalePanel.Visibility = tab == "locale" ? Visibility.Visible : Visibility.Collapsed;

        if (tab == "overlay")
        {
            _lastPreviewFrameId = -1;
            RenderPreview();
        }
        else if (tab == "power")
        {
            UpdatePowerMonitorUi();
        }
        else if (tab == "sound")
        {
            UpdateSoundUi();
        }
        else if (tab == "updates")
        {
            RefreshUpdatesUi();
        }
    }

    private void TabGeneral_Click(object sender, RoutedEventArgs e) => SelectTab("general");
    private void TabOverlay_Click(object sender, RoutedEventArgs e) => SelectTab("overlay");
    private void TabPower_Click(object sender, RoutedEventArgs e) => SelectTab("power");
    private void TabSound_Click(object sender, RoutedEventArgs e) => SelectTab("sound");
    private void TabUpdates_Click(object sender, RoutedEventArgs e) => SelectTab("updates");
    private void TabLocale_Click(object sender, RoutedEventArgs e) => SelectTab("locale");
    private void CloseBtn_Click(object sender, RoutedEventArgs e) => Close();

    // ============================================================ вкладка «Общие»

    private void LoadGeneralFromSettings()
    {
        var s = S;
        BtnRes1080.IsChecked = s.Resolution == "1080p";
        BtnRes720.IsChecked = s.Resolution == "720p";
        BtnRes720p60.IsChecked = s.Resolution == "720p60";
        BtnCodecH264.IsChecked = s.Codec != "hevc";
        BtnCodecHevc.IsChecked = s.Codec == "hevc";
        AdaptiveCheck.IsChecked = s.AdaptiveBitrate;
        BtnDefFront.IsChecked = s.DefaultCamera != "back";
        BtnDefBack.IsChecked = s.DefaultCamera == "back";
        MirrorFrontCheck.IsChecked = s.MirrorFront;
        MirrorBackCheck.IsChecked = s.MirrorBack;
        TrayCheck.IsChecked = s.MinimizeToTray;
        AutoStartCheck.IsChecked = s.StartWithWindows;
    }

    private void RefreshGeneral()
    {
        bool prev = _loading;
        _loading = true;
        try { LoadGeneralFromSettings(); }
        finally { _loading = prev; }
    }

    private void BtnRes1080_Click(object sender, RoutedEventArgs e) { _main.UpdateResolutionSetting("1080p"); RefreshGeneral(); }
    private void BtnRes720_Click(object sender, RoutedEventArgs e) { _main.UpdateResolutionSetting("720p"); RefreshGeneral(); }
    private void BtnRes720p60_Click(object sender, RoutedEventArgs e) { _main.UpdateResolutionSetting("720p60"); RefreshGeneral(); }
    private void BtnCodecH264_Click(object sender, RoutedEventArgs e) { _main.UpdateCodecSetting("h264"); RefreshGeneral(); }
    private void BtnCodecHevc_Click(object sender, RoutedEventArgs e) { _main.UpdateCodecSetting("hevc"); RefreshGeneral(); }
    private void AdaptiveCheck_Click(object sender, RoutedEventArgs e) { _main.UpdateAdaptiveSetting(AdaptiveCheck.IsChecked == true); RefreshGeneral(); }
    private void BtnDefFront_Click(object sender, RoutedEventArgs e) { _main.UpdateDefaultCameraSetting("front"); RefreshGeneral(); }
    private void BtnDefBack_Click(object sender, RoutedEventArgs e) { _main.UpdateDefaultCameraSetting("back"); RefreshGeneral(); }
    private void MirrorDefault_Click(object sender, RoutedEventArgs e)
    {
        _main.UpdateMirrorDefaults(MirrorFrontCheck.IsChecked == true, MirrorBackCheck.IsChecked == true);
        RefreshGeneral();
    }
    private void TrayCheck_Click(object sender, RoutedEventArgs e) { _main.UpdateMinimizeToTray(TrayCheck.IsChecked == true); RefreshGeneral(); }
    private void AutoStartCheck_Click(object sender, RoutedEventArgs e) { _main.UpdateAutoStart(AutoStartCheck.IsChecked == true); RefreshGeneral(); }

    // ============================================================ вкладка «Оверлеи»

    private void LoadOverlayFromSettings()
    {
        var o = S.Overlay;
        _framePath = o.CustomFramePath ?? "";
        _wmImagePath = o.WatermarkImagePath ?? "";

        ClockCombo.SelectedIndex = o.ClockMode switch { "time" => 1, "date" => 2, "datetime" => 3, _ => 0 };
        SetSlider(ClockXSlider, o.ClockX);
        SetSlider(ClockYSlider, o.ClockY);

        NameCheck.IsChecked = o.ShowName;
        NameBox.Text = o.NameText;
        SurnameCheck.IsChecked = o.ShowSurname;
        SurnameBox.Text = o.SurnameText;
        TitleCheck.IsChecked = o.ShowTitle;
        TitleBox.Text = o.TitleText;
        SetSlider(NameXSlider, o.NameX);
        SetSlider(NameYSlider, o.NameY);

        FrameCombo.SelectedIndex = o.FrameMode switch { "frame1" => 1, "frame2" => 2, "frame3" => 3, "custom" => 4, _ => 0 };
        FrameFileText.Text = _framePath.Length > 0 ? Path.GetFileName(_framePath) : "файл не выбран";

        WmImageCheck.IsChecked = o.ShowWatermarkImage;
        WmFileText.Text = _wmImagePath.Length > 0 ? Path.GetFileName(_wmImagePath) : "файл не выбран";
        SetSlider(WmImageXSlider, o.WatermarkImageX);
        SetSlider(WmImageYSlider, o.WatermarkImageY);
        SetSlider(WmImageWidthSlider, o.WatermarkImageWidth);

        WmTextCheck.IsChecked = o.ShowWatermarkText;
        WmTextBox.Text = o.WatermarkTextValue;
        SetSlider(WmTextXSlider, o.WatermarkTextX);
        SetSlider(WmTextYSlider, o.WatermarkTextY);

        BwToggle.IsChecked = o.BlackAndWhite;
        UpdateOverlayValueLabels();
    }

    private static void SetSlider(Slider slider, double value)
    {
        if (double.IsNaN(value) || double.IsInfinity(value)) value = slider.Minimum;
        slider.Value = Math.Clamp(value, slider.Minimum, slider.Maximum);
    }

    private void UpdateOverlayValueLabels()
    {
        ClockXVal.Text = $"{ClockXSlider.Value:0}%";
        ClockYVal.Text = $"{ClockYSlider.Value:0}%";
        NameXVal.Text = $"{NameXSlider.Value:0}%";
        NameYVal.Text = $"{NameYSlider.Value:0}%";
        WmImageXVal.Text = $"{WmImageXSlider.Value:0}%";
        WmImageYVal.Text = $"{WmImageYSlider.Value:0}%";
        WmImageWidthVal.Text = $"{WmImageWidthSlider.Value:0}%";
        WmTextXVal.Text = $"{WmTextXSlider.Value:0}%";
        WmTextYVal.Text = $"{WmTextYSlider.Value:0}%";
    }

    /// <summary>Обработчик всех изменений на вкладке «Оверлеи» (Click/ValueChanged/TextChanged/SelectionChanged).</summary>
    private void Overlay_Changed(object sender, RoutedEventArgs e)
    {
        if (_loading) return;
        UpdateOverlayValueLabels();
        ApplyOverlay();
    }

    private OverlaySettings BuildOverlayFromControls()
    {
        var o = new OverlaySettings
        {
            ClockMode = ClockCombo.SelectedIndex switch { 1 => "time", 2 => "date", 3 => "datetime", _ => "off" },
            ClockX = ClockXSlider.Value,
            ClockY = ClockYSlider.Value,
            ShowName = NameCheck.IsChecked == true,
            NameText = NameBox.Text ?? "",
            ShowSurname = SurnameCheck.IsChecked == true,
            SurnameText = SurnameBox.Text ?? "",
            ShowTitle = TitleCheck.IsChecked == true,
            TitleText = TitleBox.Text ?? "",
            NameX = NameXSlider.Value,
            NameY = NameYSlider.Value,
            FrameMode = FrameCombo.SelectedIndex switch { 1 => "frame1", 2 => "frame2", 3 => "frame3", 4 => "custom", _ => "none" },
            CustomFramePath = _framePath,
            ShowWatermarkImage = WmImageCheck.IsChecked == true,
            WatermarkImagePath = _wmImagePath,
            WatermarkImageX = WmImageXSlider.Value,
            WatermarkImageY = WmImageYSlider.Value,
            WatermarkImageWidth = WmImageWidthSlider.Value,
            ShowWatermarkText = WmTextCheck.IsChecked == true,
            WatermarkTextValue = WmTextBox.Text ?? "",
            WatermarkTextX = WmTextXSlider.Value,
            WatermarkTextY = WmTextYSlider.Value,
            BlackAndWhite = BwToggle.IsChecked == true
        };
        o.Normalize();
        return o;
    }

    private void ApplyOverlay()
    {
        _main.ApplyOverlaySettings(BuildOverlayFromControls());
    }

    private void BtnPickFrame_Click(object sender, RoutedEventArgs e)
    {
        var dlg = new OpenFileDialog
        {
            Title = "Выберите PNG-рамку (с прозрачностью)",
            Filter = "PNG изображения (*.png)|*.png"
        };
        if (dlg.ShowDialog(this) != true) return;
        _framePath = dlg.FileName;
        FrameFileText.Text = Path.GetFileName(_framePath);
        bool prev = _loading;
        _loading = true;
        FrameCombo.SelectedIndex = 4;
        _loading = prev;
        ApplyOverlay();
    }

    private void BtnPickWm_Click(object sender, RoutedEventArgs e)
    {
        var dlg = new OpenFileDialog
        {
            Title = "Выберите PNG для водяного знака",
            Filter = "PNG изображения (*.png)|*.png"
        };
        if (dlg.ShowDialog(this) != true) return;
        _wmImagePath = dlg.FileName;
        WmFileText.Text = Path.GetFileName(_wmImagePath);
        bool prev = _loading;
        _loading = true;
        WmImageCheck.IsChecked = true;
        _loading = prev;
        ApplyOverlay();
    }

    // ============================================================ вкладка «Экономия батареи»

    private static string ActionFromCombo(int index) => index switch
    {
        0 => "notify",
        2 => "pause",
        _ => "reduce"
    };

    private static int ComboFromAction(string action) => action switch
    {
        "notify" => 0,
        "pause" => 2,
        _ => 1
    };

    private void LoadPowerFromSettings()
    {
        var s = S;
        PowerEnabledCheck.IsChecked = s.PowerSaverEnabled;
        SetSlider(LowBatterySlider, s.LowBatteryPercent);
        LowBatteryActionCombo.SelectedIndex = ComboFromAction(s.LowBatteryAction);
        IgnoreChargingCheck.IsChecked = s.IgnoreCharging;
        SetSlider(OverheatSlider, s.OverheatTempC);
        OverheatActionCombo.SelectedIndex = ComboFromAction(s.OverheatAction);
        UpdatePowerLabels();
    }

    private void UpdatePowerLabels()
    {
        LowBatteryVal.Text = $"{LowBatterySlider.Value:0}%";
        OverheatVal.Text = $"{OverheatSlider.Value:0} °C";
    }

    private void Power_Changed(object sender, RoutedEventArgs e)
    {
        if (_loading) return;
        UpdatePowerLabels();
        _main.UpdatePowerSaverEnabled(PowerEnabledCheck.IsChecked == true);
        _main.UpdateLowBatterySettings(
            (int)Math.Round(LowBatterySlider.Value),
            ActionFromCombo(LowBatteryActionCombo.SelectedIndex),
            IgnoreChargingCheck.IsChecked == true);
        _main.UpdateOverheatSettings(
            (int)Math.Round(OverheatSlider.Value),
            ActionFromCombo(OverheatActionCombo.SelectedIndex));
        UpdatePowerMonitorUi();
    }

    private void UpdatePowerMonitorUi()
    {
        if (PowerPanel.Visibility != Visibility.Visible) return;
        bool enabled = S.PowerSaverEnabled;
        var info = _main.GetMonitorInfo();
        if (!info.HasStatus || !info.StatusFresh)
        {
            PowerMonitorText.Text = info.HasStatus
                ? (info.AudioConnected ? "Телефон не присылает данные о питании (нужна версия приложения на телефоне 1.4.0)." : "Нет данных: телефон не подключён.")
                : "Нет данных: телефон не подключён.";
            PowerModeText.Text = enabled ? "" : "Экономия батареи выключена.";
            return;
        }

        var parts = new List<string>();
        parts.Add(info.Battery is int b ? $"Заряд: {b}%" : "Заряд: —");
        parts.Add(info.Charging == true ? "на зарядке" : "не заряжается");
        parts.Add(info.BatteryTemp is double t ? $"Температура батареи: {t:0.0} °C" : "Температура: —");
        parts.Add($"Тепловой статус: {MainWindow.ThermalRu(info.Thermal)}");
        PowerMonitorText.Text = string.Join("  ·  ", parts);

        if (!enabled)
        {
            PowerModeText.Text = "Экономия батареи выключена.";
            return;
        }
        string mode = $"Режим: {info.PowerModeText}.";
        if (!string.IsNullOrEmpty(info.PowerNotice)) mode += $"\nПричина: {info.PowerNotice}.";
        if (info.PowerLowActive || info.PowerHotActive)
            mode += "\nПорог сработал: действует правило из настроек выше.";
        PowerModeText.Text = mode;
    }

    // ============================================================ вкладка «Звук»

    private void LoadSoundFromSettings()
    {
        var s = S;
        AudioEnabledCheck.IsChecked = s.AudioEnabled;
        MuteToggle.IsChecked = s.MicMuted;
        AudioSourceCombo.SelectedIndex = s.AudioSource == "mic_system" ? 1 : 0;
        UpdateSoundUi();
    }

    private void Sound_Changed(object sender, RoutedEventArgs e)
    {
        if (_loading) return;
        bool enabled = AudioEnabledCheck.IsChecked == true;
        bool muted = MuteToggle.IsChecked == true;
        string src = AudioSourceCombo.SelectedIndex == 1 ? "mic_system" : "mic";
        _main.UpdateAudioSettings(enabled, muted, src);
        UpdateSoundUi();
    }

    private void UpdateSoundUi()
    {
        if (SoundPanel.Visibility != Visibility.Visible) return;
        bool enabled = S.AudioEnabled;
        bool muted = S.MicMuted;
        var info = _main.GetMonitorInfo();

        double db = _main.Audio.LevelDb;
        double pct = _main.Audio.LevelPercent;
        if (!enabled || muted)
        {
            pct = 0;
            AudioLevelDbText.Text = muted ? "Mute" : "−∞ дБ";
        }
        else
        {
            AudioLevelDbText.Text = db <= -59.5 ? "−∞ дБ" : $"{db:0.0} дБ";
        }
        AudioLevelBar.Value = pct;

        string status;
        if (!enabled)
        {
            status = "Передача звука выключена: телефон не присылает звук, виртуальный микрофон отдаёт тишину.";
        }
        else if (muted)
        {
            status = "Mute включён: микрофон на телефоне выключен, виртуальный микрофон на ПК молчит.";
        }
        else if (!info.AudioConnected)
        {
            status = "Телефон не подключён.";
        }
        else if (info.AudioActive == true)
        {
            string src = info.AudioSource == "mic_system" ? "микрофон + системный звук" : "микрофон";
            status = $"Телефон передаёт звук ({src}). " +
                     (info.AudioHasDecoder ? "AAC-декодер работает, PCM идёт в виртуальный микрофон." : "Ожидание AUDIO_CONFIG…");
        }
        else if (info.AudioSupported == false)
        {
            status = "Телефон не может передавать звук: на телефоне нет разрешения на микрофон или установлена старая версия WiFiCam (нужна 1.4.0).";
        }
        else
        {
            status = "Ожидание звука от телефона…";
        }

        if (!string.IsNullOrEmpty(info.AudioNote) && enabled && !muted)
            status += $"\nТелефон: {info.AudioNote}.";
        if (enabled && !muted && info.AudioConnected && info.AudioActive == true && info.AudioSource != S.AudioSource)
            status += "\nЗапрошенный источник пока недоступен — используется то, что указано в статусе телефона.";

        AudioStatusText.Text = status;

        bool registered = _main.IsVirtualMicRegistered();
        MicRegistrationText.Text = registered
            ? "Виртуальный микрофон зарегистрирован в системе: DirectShow-устройство «WiFiCam Virtual Microphone» (видно ffmpeg и DirectShow-приложениям)."
            : "Виртуальный микрофон не зарегистрирован в системе. Запустите install.cmd из релизного архива (или regsvr32 WiFiCamVirtualMic.dll от администратора).";
        MicRegistrationText.Foreground = registered ? OkBrush : WarnBrush;
    }

    // ============================================================ вкладка «Обновления»

    private void LoadUpdatesFromSettings()
    {
        AutoUpdateCheck.IsChecked = S.AutoUpdate;
        AppVersionText.Text = MainWindow.AppVersionText;
        RefreshUpdatesUi();
    }

    private void RefreshUpdatesUi()
    {
        if (_closed) return;
        UpdateStatusText.Text = _main.UpdateStatusText;
        bool hasLink = _main.UpdateAvailable && !string.IsNullOrEmpty(_main.UpdateUrl);
        UpdateLink.Visibility = hasLink ? Visibility.Visible : Visibility.Collapsed;
        BtnCheckUpdates.IsEnabled = !_main.UpdateBusy;
    }

    private void OnUpdateStateChanged()
    {
        if (_closed) return;
        Dispatcher.BeginInvoke(new Action(RefreshUpdatesUi));
    }

    private void AutoUpdate_Changed(object sender, RoutedEventArgs e)
    {
        if (_loading) return;
        _main.UpdateAutoUpdate(AutoUpdateCheck.IsChecked == true);
        RefreshUpdatesUi();
    }

    private void BtnCheckUpdates_Click(object sender, RoutedEventArgs e)
    {
        _ = _main.CheckUpdatesAsync();
        RefreshUpdatesUi();
    }

    private void UpdateLink_Click(object sender, MouseButtonEventArgs e)
    {
        OpenExternal(_main.UpdateUrl ?? MainWindow.GitHubRepoUrl);
    }

    private void GitHubLink_Click(object sender, MouseButtonEventArgs e)
    {
        OpenExternal(MainWindow.GitHubRepoUrl);
    }

    private void OpenExternal(string url)
    {
        try
        {
            Process.Start(new ProcessStartInfo(url) { UseShellExecute = true });
        }
        catch (Exception ex)
        {
            MessageBox.Show(this, "Не удалось открыть ссылку: " + ex.Message, "WiFiCam", MessageBoxButton.OK, MessageBoxImage.Warning);
        }
    }

    // ============================================================ вкладка «Локализация»

    private void LoadLanguageFromSettings()
    {
        LanguageCombo.SelectedIndex = 0; // доступен только русский
    }

    private void Language_Changed(object sender, SelectionChangedEventArgs e)
    {
        if (_loading) return;
        _main.UpdateLanguage("ru");
    }

    // ============================================================ живой предпросмотр и таймеры

    private void PreviewTimer_Tick(object? sender, EventArgs e)
    {
        if (OverlayPanel.Visibility != Visibility.Visible) return;
        long fid = _main.Pipeline.FrameId;
        if (fid == _lastPreviewFrameId) return;
        _lastPreviewFrameId = fid;
        RenderPreview();
    }

    private void StatusTimer_Tick(object? sender, EventArgs e)
    {
        if (_closed || !IsVisible) return;
        if (PowerPanel.Visibility == Visibility.Visible) UpdatePowerMonitorUi();
        if (SoundPanel.Visibility == Visibility.Visible) UpdateSoundUi();
    }

    private void RenderPreview()
    {
        bool drawn;
        _previewBitmap.Lock();
        try
        {
            drawn = _main.Pipeline.DrawPreview(_previewBitmap.BackBuffer, _previewBitmap.BackBufferStride, PreviewW, PreviewH);
            if (!drawn)
            {
                unsafe
                {
                    var span = new Span<byte>((void*)_previewBitmap.BackBuffer, _previewBitmap.BackBufferStride * PreviewH);
                    span.Clear();
                }
            }
            _previewBitmap.AddDirtyRect(new Int32Rect(0, 0, PreviewW, PreviewH));
        }
        finally
        {
            _previewBitmap.Unlock();
        }

        bool noSignal = !drawn;
        _noSignalShown = noSignal;
        PreviewNoSignal.Visibility = noSignal ? Visibility.Visible : Visibility.Collapsed;
    }
}
