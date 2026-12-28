using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;
using Microsoft.Win32;
using WiFiCam.Models;
using WiFiCam.Services;

namespace WiFiCam;

/// <summary>Окно настроек с вкладками: Общие, Оверлеи, Шторка, Сигналограмма, Рисование, Экономия батареи, Звук, Обновления, Локализация, Темы.</summary>
public partial class SettingsWindow : Window
{
    private const int PreviewW = 384;
    private const int PreviewH = 216;

    private static Brush OkBrush => ThemeManager.Brush("SuccessBrush");
    private static Brush WarnBrush => ThemeManager.Brush("WarningBrush");

    private readonly MainWindow _main;
    private readonly WriteableBitmap _previewBitmap;
    private readonly DispatcherTimer _previewTimer;
    private readonly DispatcherTimer _statusTimer;
    private readonly ShutterRenderer _shutterPreview = new();
    private readonly ShutterRenderer _voiceFallbackPreview = new();
    private bool _loading = true;
    private string _framePath = "";
    private string _wmImagePath = "";
    private string _shutterBgPath = "";
    private SignalgramColors _shutterColors = new();
    private SignalgramColors _voiceColors = new();
    private string _drawingColor = DrawingSettings.DefaultColor;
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
        ShutterPreviewImage.Source = _previewBitmap;
        VoicePreviewImage.Source = _previewBitmap;
        DrawingPreviewImage.Source = _previewBitmap;

        Loc.ApplyToWindow(this);
        _main.UpdateStateChanged += OnUpdateStateChanged;
        ThemeManager.ThemeChanged += OnThemeChanged;
        Loc.LanguageChanged += OnLanguageChanged;
        SourceInitialized += (_, _) => ThemeManager.ApplyTitleBar(this);

        LoadGeneralFromSettings();
        LoadSecurityFromSettings();
        LoadOverlayFromSettings();
        LoadShutterFromSettings();
        LoadSignalgramFromSettings();
        LoadDrawingFromSettings();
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
            ThemeManager.ThemeChanged -= OnThemeChanged;
            Loc.LanguageChanged -= OnLanguageChanged;
            try { _shutterPreview.Dispose(); } catch { }
            try { _voiceFallbackPreview.Dispose(); } catch { }
        };
    }

    // ============================================================ вкладки

    private void SelectTab(string tab)
    {
        TabGeneral.IsChecked = tab == "general";
        TabOverlay.IsChecked = tab == "overlay";
        TabShutter.IsChecked = tab == "shutter";
        TabSignalgram.IsChecked = tab == "signalgram";
        TabDrawing.IsChecked = tab == "drawing";
        TabPower.IsChecked = tab == "power";
        TabSound.IsChecked = tab == "sound";
        TabUpdates.IsChecked = tab == "updates";
        TabLocale.IsChecked = tab == "locale";
        TabThemes.IsChecked = tab == "themes";

        GeneralPanel.Visibility = tab == "general" ? Visibility.Visible : Visibility.Collapsed;
        OverlayPanel.Visibility = tab == "overlay" ? Visibility.Visible : Visibility.Collapsed;
        ShutterPanel.Visibility = tab == "shutter" ? Visibility.Visible : Visibility.Collapsed;
        SignalgramPanel.Visibility = tab == "signalgram" ? Visibility.Visible : Visibility.Collapsed;
        DrawingPanel.Visibility = tab == "drawing" ? Visibility.Visible : Visibility.Collapsed;
        PowerPanel.Visibility = tab == "power" ? Visibility.Visible : Visibility.Collapsed;
        SoundPanel.Visibility = tab == "sound" ? Visibility.Visible : Visibility.Collapsed;
        UpdatesPanel.Visibility = tab == "updates" ? Visibility.Visible : Visibility.Collapsed;
        LocalePanel.Visibility = tab == "locale" ? Visibility.Visible : Visibility.Collapsed;
        ThemesPanelScroll.Visibility = tab == "themes" ? Visibility.Visible : Visibility.Collapsed;

        if (tab == "general")
        {
            UpdateSecurityUi();
        }
        else if (tab == "overlay")
        {
            _lastPreviewFrameId = -1;
            RenderPreview();
        }
        else if (tab == "shutter")
        {
            RenderShutterPreview();
        }
        else if (tab == "signalgram")
        {
            RenderSignalgramPreview();
        }
        else if (tab == "drawing")
        {
            bool prev = _loading;
            _loading = true;
            try { LoadDrawingFromSettings(); } finally { _loading = prev; }
            _lastPreviewFrameId = -1;
            RenderPreview();
            UpdateDrawingStatus();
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
        else if (tab == "themes")
        {
            BuildThemeCards();
        }
    }

    private void TabGeneral_Click(object sender, RoutedEventArgs e) => SelectTab("general");
    private void TabOverlay_Click(object sender, RoutedEventArgs e) => SelectTab("overlay");
    private void TabShutter_Click(object sender, RoutedEventArgs e) => SelectTab("shutter");
    private void TabSignalgram_Click(object sender, RoutedEventArgs e) => SelectTab("signalgram");
    private void TabDrawing_Click(object sender, RoutedEventArgs e) => SelectTab("drawing");
    private void TabPower_Click(object sender, RoutedEventArgs e) => SelectTab("power");
    private void TabSound_Click(object sender, RoutedEventArgs e) => SelectTab("sound");
    private void TabUpdates_Click(object sender, RoutedEventArgs e) => SelectTab("updates");
    private void TabLocale_Click(object sender, RoutedEventArgs e) => SelectTab("locale");
    private void TabThemes_Click(object sender, RoutedEventArgs e) => SelectTab("themes");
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

    // ============================================================ защита соединения (шифрование)

    private void LoadSecurityFromSettings()
    {
        var s = S;
        EncryptCheck.IsChecked = s.EncryptStream;
        StreamPasswordBox.Password = s.StreamPassword ?? "";
        StreamPasswordText.Text = s.StreamPassword ?? "";
        ShowPasswordCheck.IsChecked = false;
        UpdatePasswordVisibility();
        UpdateSecurityHint(s.EncryptStream, (s.StreamPassword ?? "").Trim().Length);
        UpdateSecurityUi();
    }

    private void UpdatePasswordVisibility()
    {
        bool show = ShowPasswordCheck.IsChecked == true;
        StreamPasswordBox.Visibility = show ? Visibility.Collapsed : Visibility.Visible;
        StreamPasswordText.Visibility = show ? Visibility.Visible : Visibility.Collapsed;
    }

    private string VisiblePassword =>
        ((ShowPasswordCheck.IsChecked == true ? StreamPasswordText.Text : StreamPasswordBox.Password) ?? "").Trim();

    private void UpdateSecurityHint(bool encrypt, int pwdLen)
    {
        if (encrypt)
            SecurityHintText.Text = Loc.T("Поток видео, звука и команды шифруются (AES-256-GCM), подключение без пароля отклоняется телефоном. Изменения применяются при следующем подключении.");
        else if (pwdLen > 0)
            SecurityHintText.Text = Loc.T("Шифрование выключено — поток передаётся открыто. Пароль сохранён для следующего включения.");
        else
            SecurityHintText.Text = Loc.T("Шифрование выключено. Для общих Wi-Fi сетей задайте пароль (не короче 4 символов), включите защиту и укажите тот же пароль в приложении WiFiCam на телефоне.");
    }

    private void UpdateSecurityUi()
    {
        if (ConnectionSecurityText == null) return;
        ConnectionSecurityText.Text = _main.ConnectionSecurityText;
    }

    /// <summary>Любое изменение пароля/флажка шифрования (Click/PasswordChanged/TextChanged).</summary>
    private void Security_Changed(object sender, RoutedEventArgs e)
    {
        if (_loading) return;
        bool want = EncryptCheck.IsChecked == true;
        string pwd = VisiblePassword;
        bool tooShort = want && pwd.Length < 4;
        if (tooShort)
        {
            bool prev = _loading;
            _loading = true;
            try { EncryptCheck.IsChecked = false; }
            finally { _loading = prev; }
            want = false;
        }
        UpdateSecurityHint(want, pwd.Length);
        if (tooShort) SecurityHintText.Text = Loc.T("Для включения шифрования задайте пароль не короче 4 символов.");
        _main.UpdateSecuritySettings(want, pwd);
        UpdateSecurityUi();
    }

    private void SecurityText_Changed(object sender, TextChangedEventArgs e) => Security_Changed(sender, e);

    /// <summary>Переключатель «Показать»: синхронизирует PasswordBox и TextBox.</summary>
    private void ShowPassword_Click(object sender, RoutedEventArgs e)
    {
        if (_loading) return;
        bool show = ShowPasswordCheck.IsChecked == true;
        bool prev = _loading;
        _loading = true;
        try
        {
            if (show) StreamPasswordText.Text = StreamPasswordBox.Password ?? "";
            else StreamPasswordBox.Password = StreamPasswordText.Text ?? "";
            UpdatePasswordVisibility();
        }
        finally { _loading = prev; }
        Security_Changed(sender, e);
    }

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
        FrameFileText.Text = _framePath.Length > 0 ? Path.GetFileName(_framePath) : Loc.T("файл не выбран");

        WmImageCheck.IsChecked = o.ShowWatermarkImage;
        WmFileText.Text = _wmImagePath.Length > 0 ? Path.GetFileName(_wmImagePath) : Loc.T("файл не выбран");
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
            Title = Loc.T("Выберите PNG-рамку (с прозрачностью)"),
            Filter = Loc.T("PNG изображения (*.png)|*.png")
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
            Title = Loc.T("Выберите PNG для водяного знака"),
            Filter = Loc.T("PNG изображения (*.png)|*.png")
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

    // ============================================================ вкладка «Шторка»

    private void LoadShutterFromSettings()
    {
        var sh = S.Shutter;
        _shutterBgPath = sh.BackgroundPath ?? "";
        ShutterTextBox.Text = sh.Text ?? "";
        ShutterTimerCheck.IsChecked = sh.ShowTimer;
        ShutterBgModeCombo.SelectedIndex = sh.BackgroundMode == "fit" ? 1 : 0;
        ShutterSigCheck.IsChecked = sh.ShowSignalgram;
        ShutterSigBackdropCheck.IsChecked = sh.SignalgramBackdrop;
        SetSlider(SigXSlider, sh.SignalgramX);
        SetSlider(SigYSlider, sh.SignalgramY);
        SetSlider(SigSizeSlider, sh.SignalgramSize);
        SetSlider(SigRotSlider, sh.SignalgramRotation);
        SigPresetBars.IsChecked = sh.SignalgramPreset == "bars";
        SigPresetWave.IsChecked = sh.SignalgramPreset == "wave";
        SigPresetPulse.IsChecked = sh.SignalgramPreset == "pulse";
        _shutterColors = (sh.Colors ?? new SignalgramColors()).Clone();
        RefreshMicList(sh.MicDeviceName);
        UpdateShutterFileText();
        UpdateShutterValueLabels();
        UpdateShutterColorUi();
    }

    private void UpdateShutterValueLabels()
    {
        SigXVal.Text = $"{SigXSlider.Value:0}%";
        SigYVal.Text = $"{SigYSlider.Value:0}%";
        SigSizeVal.Text = $"{SigSizeSlider.Value:0}%";
        SigRotVal.Text = $"{SigRotSlider.Value:0}°";
    }

    /// <summary>Список микрофонов для сигналограммы на экране шторки.</summary>
    private void RefreshMicList(string? wantName) => FillMicCombo(ShutterMicCombo, wantName);

    /// <summary>Список микрофонов для сигналограммы поверх обычного видео.</summary>
    private void RefreshVoiceMicList(string? wantName) => FillMicCombo(VoiceMicCombo, wantName);

    /// <summary>Заполняет выпадающий список микрофонов ПК (waveIn) и выбирает сохранённый или первый доступный.</summary>
    private void FillMicCombo(ComboBox combo, string? wantName)
    {
        var devices = MicrophoneMeter.GetDevices();
        bool prev = _loading;
        _loading = true;
        try
        {
            combo.Items.Clear();
            string wanted = (wantName ?? "").Trim();
            ComboBoxItem? selected = null;
            foreach (var d in devices)
            {
                var item = new ComboBoxItem { Content = d.Name, Tag = d.Name };
                combo.Items.Add(item);
                if (selected == null && wanted.Length > 0 &&
                    string.Equals(d.Name, wanted, StringComparison.OrdinalIgnoreCase))
                    selected = item;
            }
            if (devices.Count == 0)
            {
                combo.Items.Add(new ComboBoxItem { Content = Loc.T("Микрофоны не найдены"), Tag = "", IsEnabled = false });
                combo.SelectedIndex = 0;
            }
            else
            {
                combo.SelectedItem = selected ?? combo.Items[0];
            }
        }
        finally
        {
            _loading = prev;
        }
    }

    private string SelectedMicName =>
        (ShutterMicCombo.SelectedItem as ComboBoxItem)?.Tag as string ?? "";

    // ============================================================ вкладка «Сигналограмма» (поверх обычного видео)

    private void LoadSignalgramFromSettings()
    {
        var sg = S.Signalgram;
        VoiceEnabledCheck.IsChecked = sg.Enabled;
        VoiceBackdropCheck.IsChecked = sg.Backdrop;
        SetSlider(VoiceXSlider, sg.X);
        SetSlider(VoiceYSlider, sg.Y);
        SetSlider(VoiceSizeSlider, sg.Size);
        SetSlider(VoiceRotSlider, sg.Rotation);
        VoicePresetBars.IsChecked = sg.Preset == "bars";
        VoicePresetWave.IsChecked = sg.Preset == "wave";
        VoicePresetPulse.IsChecked = sg.Preset == "pulse";
        _voiceColors = (sg.Colors ?? new SignalgramColors()).Clone();
        RefreshVoiceMicList(sg.MicDeviceName);
        UpdateVoiceValueLabels();
        UpdateVoiceColorUi();
    }

    private void UpdateVoiceValueLabels()
    {
        VoiceXVal.Text = $"{VoiceXSlider.Value:0}%";
        VoiceYVal.Text = $"{VoiceYSlider.Value:0}%";
        VoiceSizeVal.Text = $"{VoiceSizeSlider.Value:0}%";
        VoiceRotVal.Text = $"{VoiceRotSlider.Value:0}°";
    }

    private string SelectedVoiceMicName =>
        (VoiceMicCombo.SelectedItem as ComboBoxItem)?.Tag as string ?? "";

    /// <summary>Обработчик изменений на вкладке «Сигналограмма» (Click/ValueChanged/SelectionChanged).</summary>
    private void Voice_Changed(object sender, RoutedEventArgs e)
    {
        if (_loading) return;
        UpdateVoiceValueLabels();
        ApplySignalgram();
    }

    private void VoicePreset_Click(object sender, RoutedEventArgs e)
    {
        if (_loading) return;
        bool prev = _loading;
        _loading = true;
        try
        {
            VoicePresetBars.IsChecked = ReferenceEquals(sender, VoicePresetBars);
            VoicePresetWave.IsChecked = ReferenceEquals(sender, VoicePresetWave);
            VoicePresetPulse.IsChecked = ReferenceEquals(sender, VoicePresetPulse);
        }
        finally
        {
            _loading = prev;
        }
        UpdateVoiceColorUi();
        ApplySignalgram();
    }

    private void BtnVoiceRefreshMics_Click(object sender, RoutedEventArgs e)
    {
        string current = SelectedVoiceMicName;
        if (current.Length == 0) current = S.Signalgram.MicDeviceName ?? "";
        RefreshVoiceMicList(current);
        ApplySignalgram();
    }

    private void ApplySignalgram()
    {
        if (_loading) return;
        _main.ApplySignalgramSettings(BuildSignalgramFromControls());
    }

    private SignalgramSettings BuildSignalgramFromControls()
    {
        var sg = new SignalgramSettings
        {
            Enabled = VoiceEnabledCheck.IsChecked == true,
            MicDeviceName = SelectedVoiceMicName,
            Preset = VoicePresetWave.IsChecked == true ? "wave" : VoicePresetPulse.IsChecked == true ? "pulse" : "bars",
            X = VoiceXSlider.Value,
            Y = VoiceYSlider.Value,
            Size = VoiceSizeSlider.Value,
            Rotation = VoiceRotSlider.Value,
            Backdrop = VoiceBackdropCheck.IsChecked == true,
            Colors = _voiceColors.Clone()
        };
        sg.Normalize();
        return sg;
    }

    /// <summary>
    /// Предпросмотр сигналограммы поверх видео: при включённой сигналограмме и наличии кадров — живой кадр из
    /// конвейера (с сигналограммой и оверлеями), иначе — сигналограмма на тёмном фоне.
    /// </summary>
    private void RenderSignalgramPreview()
    {
        var cfg = BuildSignalgramFromControls();
        bool live = false;
        bool hasFrame = _main.Pipeline.HasFrame;
        _previewBitmap.Lock();
        try
        {
            if (cfg.Enabled && hasFrame)
            {
                try
                {
                    live = _main.Pipeline.DrawPreview(_previewBitmap.BackBuffer, _previewBitmap.BackBufferStride, PreviewW, PreviewH);
                }
                catch
                {
                    live = false;
                }
            }
            if (!live)
            {
                var sh = new ShutterSettings
                {
                    ShowSignalgram = true,
                    SignalgramPreset = cfg.Preset,
                    SignalgramX = cfg.X,
                    SignalgramY = cfg.Y,
                    SignalgramSize = cfg.Size,
                    SignalgramRotation = cfg.Rotation,
                    SignalgramBackdrop = cfg.Backdrop,
                    Colors = cfg.Colors.Clone()
                };
                sh.Normalize();
                _voiceFallbackPreview.RenderBgra(_previewBitmap.BackBuffer, _previewBitmap.BackBufferStride,
                    PreviewW, PreviewH, sh, TimeSpan.Zero, _main.OverlayMicrophoneMeter);
            }
            _previewBitmap.AddDirtyRect(new Int32Rect(0, 0, PreviewW, PreviewH));
        }
        finally
        {
            _previewBitmap.Unlock();
        }
    }

    private void SigPreset_Click(object sender, RoutedEventArgs e)
    {
        if (_loading) return;
        bool prev = _loading;
        _loading = true;
        try
        {
            SigPresetBars.IsChecked = ReferenceEquals(sender, SigPresetBars);
            SigPresetWave.IsChecked = ReferenceEquals(sender, SigPresetWave);
            SigPresetPulse.IsChecked = ReferenceEquals(sender, SigPresetPulse);
        }
        finally
        {
            _loading = prev;
        }
        UpdateShutterColorUi();
        ApplyShutter();
    }

    private void BtnRefreshMics_Click(object sender, RoutedEventArgs e)
    {
        string current = SelectedMicName;
        if (current.Length == 0) current = S.Shutter.MicDeviceName ?? "";
        RefreshMicList(current);
        ApplyShutter();
    }

    private void UpdateShutterFileText()
    {
        ShutterBgFileText.Text = _shutterBgPath.Length > 0 ? Path.GetFileName(_shutterBgPath) : Loc.T("файл не выбран");
        ShutterBgFileText.ToolTip = _shutterBgPath.Length > 0 ? _shutterBgPath : null;
        ShutterBgClearBtn.IsEnabled = _shutterBgPath.Length > 0;
    }

    /// <summary>Обработчик изменений на вкладке «Шторка» (Click/TextChanged/SelectionChanged).</summary>
    private void Shutter_Changed(object sender, RoutedEventArgs e)
    {
        if (_loading) return;
        UpdateShutterValueLabels();
        ApplyShutter();
    }

    private ShutterSettings BuildShutterFromControls()
    {
        var sh = new ShutterSettings
        {
            Text = ShutterTextBox.Text ?? "",
            ShowTimer = ShutterTimerCheck.IsChecked == true,
            BackgroundPath = _shutterBgPath,
            BackgroundMode = ShutterBgModeCombo.SelectedIndex == 1 ? "fit" : "fill",
            ShowSignalgram = ShutterSigCheck.IsChecked == true,
            MicDeviceName = SelectedMicName,
            SignalgramPreset = SigPresetWave.IsChecked == true ? "wave" : SigPresetPulse.IsChecked == true ? "pulse" : "bars",
            SignalgramX = SigXSlider.Value,
            SignalgramY = SigYSlider.Value,
            SignalgramSize = SigSizeSlider.Value,
            SignalgramRotation = SigRotSlider.Value,
            SignalgramBackdrop = ShutterSigBackdropCheck.IsChecked == true,
            Colors = _shutterColors.Clone()
        };
        sh.Normalize();
        return sh;
    }

    private void ApplyShutter()
    {
        if (_loading) return;
        _main.ApplyShutterSettings(BuildShutterFromControls());
    }

    private void BtnPickShutterBg_Click(object sender, RoutedEventArgs e)
    {
        var dlg = new OpenFileDialog
        {
            Title = Loc.T("Выберите картинку для фона шторки"),
            Filter = Loc.T("Изображения (*.png;*.jpg;*.jpeg;*.bmp;*.gif)|*.png;*.jpg;*.jpeg;*.bmp;*.gif|Все файлы (*.*)|*.*")
        };
        if (dlg.ShowDialog(this) != true) return;
        _shutterBgPath = dlg.FileName;
        UpdateShutterFileText();
        ApplyShutter();
    }

    private void BtnClearShutterBg_Click(object sender, RoutedEventArgs e)
    {
        _shutterBgPath = "";
        UpdateShutterFileText();
        ApplyShutter();
    }

    /// <summary>Предпросмотр экрана шторки в том же формате 384×216, что и предпросмотр оверлеев.</summary>
    private void RenderShutterPreview()
    {
        var cfg = BuildShutterFromControls();
        TimeSpan elapsed = _main.IsShutterOn ? _main.ShutterElapsed : TimeSpan.Zero;
        _previewBitmap.Lock();
        try
        {
            _shutterPreview.RenderBgra(_previewBitmap.BackBuffer, _previewBitmap.BackBufferStride,
                PreviewW, PreviewH, cfg, elapsed, _main.MicrophoneMeter);
            _previewBitmap.AddDirtyRect(new Int32Rect(0, 0, PreviewW, PreviewH));
        }
        finally
        {
            _previewBitmap.Unlock();
        }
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
            PowerMonitorText.Text = info.HasStatus && info.AudioConnected
                ? Loc.T("Телефон не присылает данные о питании (нужна версия приложения на телефоне 1.4.0).")
                : Loc.T("Нет данных: телефон не подключён.");
            PowerModeText.Text = enabled ? "" : Loc.T("Экономия батареи выключена.");
            return;
        }

        var parts = new List<string>();
        parts.Add(info.Battery is int b ? Loc.F("Заряд: {0}%", b) : Loc.T("Заряд: —"));
        parts.Add(Loc.T(info.Charging == true ? "на зарядке" : "не заряжается"));
        parts.Add(info.BatteryTemp is double t ? Loc.F("Температура батареи: {0:0.0} °C", t) : Loc.T("Температура: —"));
        parts.Add(Loc.F("Тепловой статус: {0}", MainWindow.ThermalRu(info.Thermal)));
        PowerMonitorText.Text = string.Join("  ·  ", parts);

        if (!enabled)
        {
            PowerModeText.Text = Loc.T("Экономия батареи выключена.");
            return;
        }
        string mode = Loc.F("Режим: {0}.", info.PowerModeText);
        if (!string.IsNullOrEmpty(info.PowerNotice)) mode += "\n" + Loc.F("Причина: {0}.", info.PowerNotice);
        if (info.PowerLowActive || info.PowerHotActive)
            mode += "\n" + Loc.T("Порог сработал: действует правило из настроек выше.");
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
            AudioLevelDbText.Text = muted ? Loc.T("Mute") : Loc.T("−∞ дБ");
        }
        else
        {
            AudioLevelDbText.Text = db <= -59.5 ? Loc.T("−∞ дБ") : Loc.F("{0:0.0} дБ", db);
        }
        AudioLevelBar.Value = pct;

        string status;
        if (!enabled)
        {
            status = Loc.T("Передача звука выключена: телефон не присылает звук, виртуальный микрофон отдаёт тишину.");
        }
        else if (muted)
        {
            status = Loc.T("Mute включён: микрофон на телефоне выключен, виртуальный микрофон на ПК молчит.");
        }
        else if (!info.AudioConnected)
        {
            status = Loc.T("Телефон не подключён.");
        }
        else if (info.AudioActive == true)
        {
            string src = Loc.T(info.AudioSource == "mic_system" ? "микрофон + системный звук" : "микрофон");
            string tail = info.AudioHasDecoder
                ? Loc.T("AAC-декодер работает, PCM идёт в виртуальный микрофон.")
                : Loc.T("Ожидание AUDIO_CONFIG…");
            status = Loc.F("Телефон передаёт звук ({0}). {1}", src, tail);
        }
        else if (info.AudioSupported == false)
        {
            status = Loc.T("Телефон не может передавать звук: на телефоне нет разрешения на микрофон или установлена старая версия WiFiCam (нужна 1.4.0).");
        }
        else
        {
            status = Loc.T("Ожидание звука от телефона…");
        }

        if (!string.IsNullOrEmpty(info.AudioNote) && enabled && !muted)
            status += "\n" + Loc.F("Телефон: {0}.", Loc.T(info.AudioNote));
        if (enabled && !muted && info.AudioConnected && info.AudioActive == true && info.AudioSource != S.AudioSource)
            status += "\n" + Loc.T("Запрошенный источник пока недоступен — используется то, что указано в статусе телефона.");

        AudioStatusText.Text = status;

        bool registered = _main.IsVirtualMicRegistered();
        MicRegistrationText.Text = registered
            ? Loc.T("Виртуальный микрофон зарегистрирован в системе: DirectShow-устройство «WiFiCam Virtual Microphone» (видно ffmpeg и DirectShow-приложениям).")
            : Loc.T("Виртуальный микрофон не зарегистрирован в системе. Запустите install.cmd из релизного архива (или regsvr32 WiFiCamVirtualMic.dll от администратора).");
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
            MessageBox.Show(this, Loc.F("Не удалось открыть ссылку: {0}", ex.Message), "WiFiCam", MessageBoxButton.OK, MessageBoxImage.Warning);
        }
    }

    // ============================================================ вкладка «Локализация»

    private void LoadLanguageFromSettings()
    {
        LanguageCombo.SelectedIndex = S.Language == Loc.LangEn ? 1 : 0; // 0 — Русский, 1 — English
    }

    private void Language_Changed(object sender, SelectionChangedEventArgs e)
    {
        if (_loading) return;
        _main.UpdateLanguage(LanguageCombo.SelectedIndex == 1 ? Loc.LangEn : Loc.LangRu);
    }

    private void OnLanguageChanged()
    {
        if (_closed) return;
        Dispatcher.BeginInvoke(new Action(() =>
        {
            if (_closed) return;
            Loc.ApplyToWindow(this);
            // Пересинхронизировать отображаемый выбранный пункт списка языков после смены языка.
            int wantLang = S.Language == Loc.LangEn ? 1 : 0;
            if (LanguageCombo.SelectedIndex == wantLang)
            {
                bool prev = _loading;
                _loading = true;
                try
                {
                    LanguageCombo.SelectedIndex = -1;
                    LanguageCombo.SelectedIndex = wantLang;
                }
                finally { _loading = prev; }
            }
            UpdateSecurityUi();
            UpdateSecurityHint(EncryptCheck.IsChecked == true, VisiblePassword.Length);
            UpdatePowerLabels();
            UpdatePowerMonitorUi();
            UpdateSoundUi();
            RefreshUpdatesUi();
            UpdateOverlayValueLabels();
            UpdateShutterFileText();
            UpdateShutterColorUi();
            UpdateVoiceColorUi();
            RefreshMicList(SelectedMicName.Length > 0 ? SelectedMicName : S.Shutter.MicDeviceName);
            RefreshVoiceMicList(SelectedVoiceMicName.Length > 0 ? SelectedVoiceMicName : S.Signalgram.MicDeviceName);
            if (ShutterPanel.Visibility == Visibility.Visible) RenderShutterPreview();
            if (SignalgramPanel.Visibility == Visibility.Visible) RenderSignalgramPreview();
            UpdateDrawingValueLabels();
            UpdateDrawingStatus();
            if (ThemesPanelScroll.Visibility == Visibility.Visible) BuildThemeCards();
        }));
    }

    // ============================================================ вкладка «Темы»

    private void BuildThemeCards()
    {
        ThemesWrap.Children.Clear();
        string current = ThemeManager.Normalize(S.Theme);
        foreach (var t in ThemeManager.Themes)
        {
            bool selected = t.Id == current;
            var btn = new Button
            {
                Style = (Style)FindResource("ThemeCardButton"),
                Tag = t.Id,
                ToolTip = Loc.T(t.Description)
            };
            System.Windows.Automation.AutomationProperties.SetAutomationId(btn, "ThemeCard_" + t.Id);
            System.Windows.Automation.AutomationProperties.SetName(btn, Loc.T(t.Name));
            if (selected)
            {
                btn.BorderBrush = ThemeManager.Brush("AccentBrush");
                btn.BorderThickness = new Thickness(2);
                btn.Padding = new Thickness(11);
            }
            btn.Click += ThemeCard_Click;
            btn.Content = BuildThemeCardContent(t, selected);
            ThemesWrap.Children.Add(btn);
        }
    }

    private void ThemeCard_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button btn && btn.Tag is string id)
            _main.UpdateTheme(id);
    }

    private void OnThemeChanged(string themeId)
    {
        if (_closed) return;
        Dispatcher.BeginInvoke(new Action(() =>
        {
            if (!_closed && ThemesPanelScroll.Visibility == Visibility.Visible)
                BuildThemeCards();
        }));
    }

    private static Color ThemeColor(ThemeInfo t, string key, string fallback)
    {
        string hex = t.Palette.TryGetValue(key, out var h) ? h : fallback;
        try { return (Color)ColorConverter.ConvertFromString(hex)!; }
        catch { return Colors.Gray; }
    }

    private static SolidColorBrush ThemeBrush(ThemeInfo t, string key, string fallback, double opacity = 1.0)
    {
        return new SolidColorBrush(ThemeColor(t, key, fallback)) { Opacity = opacity };
    }

    /// <summary>Мини-превью темы: фон окна, боковая панель-карточка, акцентная кнопка и строки текста.</summary>
    private static UIElement BuildThemeCardContent(ThemeInfo t, bool selected)
    {
        var root = new StackPanel();

        var grid = new Grid();
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(64) });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });

        var sidePanel = new StackPanel { Margin = new Thickness(8, 10, 8, 0) };
        sidePanel.Children.Add(new Border
        {
            Height = 7, Width = 44, CornerRadius = new CornerRadius(3.5), HorizontalAlignment = HorizontalAlignment.Left,
            Background = ThemeBrush(t, "AccentBrush", "#3B7BFF")
        });
        sidePanel.Children.Add(new Border
        {
            Height = 6, Width = 36, CornerRadius = new CornerRadius(3), HorizontalAlignment = HorizontalAlignment.Left,
            Margin = new Thickness(0, 7, 0, 0), Background = ThemeBrush(t, "TextSecondaryBrush", "#B9C3D3", 0.85)
        });
        sidePanel.Children.Add(new Border
        {
            Height = 6, Width = 42, CornerRadius = new CornerRadius(3), HorizontalAlignment = HorizontalAlignment.Left,
            Margin = new Thickness(0, 6, 0, 0), Background = ThemeBrush(t, "MutedBrush", "#8B95A7", 0.75)
        });
        var side = new Border
        {
            Background = ThemeBrush(t, "CardBgBrush", "#161B24"),
            BorderBrush = ThemeBrush(t, "CardBorderBrush", "#242C3A"),
            BorderThickness = new Thickness(0, 0, 1, 0),
            Child = sidePanel
        };
        Grid.SetColumn(side, 0);
        grid.Children.Add(side);

        var main = new Grid { Margin = new Thickness(12, 9, 10, 10) };
        main.Children.Add(new Border
        {
            Height = 19, Width = 86, CornerRadius = new CornerRadius(6),
            HorizontalAlignment = HorizontalAlignment.Right, VerticalAlignment = VerticalAlignment.Top,
            Background = ThemeBrush(t, "AccentBrush", "#3B7BFF")
        });
        var lines = new StackPanel { VerticalAlignment = VerticalAlignment.Bottom };
        lines.Children.Add(new Border
        {
            Height = 8, Width = 128, CornerRadius = new CornerRadius(4), HorizontalAlignment = HorizontalAlignment.Left,
            Background = ThemeBrush(t, "TextPrimaryBrush", "#E8ECF2", 0.9)
        });
        lines.Children.Add(new Border
        {
            Height = 6, Width = 88, CornerRadius = new CornerRadius(3), HorizontalAlignment = HorizontalAlignment.Left,
            Margin = new Thickness(0, 6, 0, 0), Background = ThemeBrush(t, "TextSecondaryBrush", "#B9C3D3", 0.8)
        });
        main.Children.Add(lines);
        Grid.SetColumn(main, 1);
        grid.Children.Add(main);

        var preview = new Border
        {
            Height = 68,
            CornerRadius = new CornerRadius(8),
            Background = ThemeBrush(t, "WindowBgBrush", "#0E1117"),
            BorderBrush = ThemeBrush(t, "CardBorderBrush", "#242C3A"),
            BorderThickness = new Thickness(1),
            ClipToBounds = true,
            Child = grid
        };
        root.Children.Add(preview);

        root.Children.Add(new TextBlock
        {
            Text = Loc.T(t.Name),
            FontSize = 13.5,
            FontWeight = FontWeights.SemiBold,
            Foreground = ThemeManager.Brush("TextPrimaryBrush"),
            Margin = new Thickness(0, 9, 0, 0),
            TextTrimming = TextTrimming.CharacterEllipsis
        });
        root.Children.Add(new TextBlock
        {
            Text = Loc.T(t.Description),
            FontSize = 11.5,
            Foreground = ThemeManager.Brush("MutedBrush"),
            Margin = new Thickness(0, 3, 0, 0),
            TextWrapping = TextWrapping.Wrap,
            LineHeight = 15
        });
        root.Children.Add(new TextBlock
        {
            Text = selected ? Loc.T("✓ Выбрана") : Loc.T("Нажмите, чтобы применить"),
            FontSize = 11.5,
            FontWeight = selected ? FontWeights.SemiBold : FontWeights.Normal,
            Foreground = selected ? ThemeManager.Brush("LinkBrush") : ThemeManager.Brush("MutedBrush"),
            Margin = new Thickness(0, 8, 0, 0)
        });
        return root;
    }

    // ============================================================ цвета сигналограммы (шторка и видео)

    private static string PresetKeyFromToggles(ToggleButton bars, ToggleButton wave, ToggleButton pulse) =>
        wave.IsChecked == true ? "wave" : pulse.IsChecked == true ? "pulse" : "bars";

    private static string GetPresetColor(SignalgramColors c, string preset, bool second) => preset switch
    {
        "wave" => second ? c.WaveGlow : c.WaveLine,
        "pulse" => second ? c.PulseSecondary : c.PulsePrimary,
        _ => second ? c.SpectrumBottom : c.SpectrumTop
    };

    private static void SetPresetColor(SignalgramColors c, string preset, bool second, string hex)
    {
        switch (preset)
        {
            case "wave":
                if (second) c.WaveGlow = hex; else c.WaveLine = hex;
                break;
            case "pulse":
                if (second) c.PulseSecondary = hex; else c.PulsePrimary = hex;
                break;
            default:
                if (second) c.SpectrumBottom = hex; else c.SpectrumTop = hex;
                break;
        }
    }

    private static (string First, string Second) PresetColorLabels(string preset)
    {
        if (preset == "wave") return ("Цвет волны", "Цвет свечения");
        if (preset == "pulse") return ("Цвет 1", "Цвет 2");
        return ("Верхний цвет", "Нижний цвет");
    }

    private static void StyleColorButton(Button btn, string hex)
    {
        string s = (hex ?? "").Trim().TrimStart('#');
        uint v = 0;
        uint.TryParse(s, NumberStyles.HexNumber, CultureInfo.InvariantCulture, out v);
        byte r = (byte)((v >> 16) & 0xFF), g = (byte)((v >> 8) & 0xFF), b = (byte)(v & 0xFF);
        btn.Background = new SolidColorBrush(System.Windows.Media.Color.FromRgb(r, g, b));
        double lum = (0.299 * r + 0.587 * g + 0.114 * b) / 255.0;
        btn.Foreground = new SolidColorBrush(lum > 0.6 ? System.Windows.Media.Colors.Black : System.Windows.Media.Colors.White);
        btn.Content = "#" + s.ToUpperInvariant();
    }

    private void UpdateShutterColorUi()
    {
        if (SigColor1Btn == null) return;
        string preset = PresetKeyFromToggles(SigPresetBars, SigPresetWave, SigPresetPulse);
        var labels = PresetColorLabels(preset);
        SigColor1Label.Text = Loc.T(labels.First);
        SigColor2Label.Text = Loc.T(labels.Second);
        StyleColorButton(SigColor1Btn, GetPresetColor(_shutterColors, preset, false));
        StyleColorButton(SigColor2Btn, GetPresetColor(_shutterColors, preset, true));
    }

    private void UpdateVoiceColorUi()
    {
        if (VoiceColor1Btn == null) return;
        string preset = PresetKeyFromToggles(VoicePresetBars, VoicePresetWave, VoicePresetPulse);
        var labels = PresetColorLabels(preset);
        VoiceColor1Label.Text = Loc.T(labels.First);
        VoiceColor2Label.Text = Loc.T(labels.Second);
        StyleColorButton(VoiceColor1Btn, GetPresetColor(_voiceColors, preset, false));
        StyleColorButton(VoiceColor2Btn, GetPresetColor(_voiceColors, preset, true));
    }

    private static System.Drawing.Color ParseDrawingColor(string? hex)
    {
        string s = (hex ?? "").Trim().TrimStart('#');
        if (s.Length == 6 && uint.TryParse(s, NumberStyles.HexNumber, CultureInfo.InvariantCulture, out uint v))
            return System.Drawing.Color.FromArgb(255, (int)((v >> 16) & 0xFF), (int)((v >> 8) & 0xFF), (int)(v & 0xFF));
        return System.Drawing.Color.FromArgb(255, 176, 150, 255);
    }

    private string? PickColor(string currentHex)
    {
        using var dlg = new System.Windows.Forms.ColorDialog
        {
            FullOpen = true,
            AnyColor = true,
            Color = ParseDrawingColor(currentHex)
        };
        if (dlg.ShowDialog() != System.Windows.Forms.DialogResult.OK) return null;
        return $"#{dlg.Color.R:X2}{dlg.Color.G:X2}{dlg.Color.B:X2}";
    }

    private void BtnSigColor_Click(object sender, RoutedEventArgs e)
    {
        if (_loading) return;
        string preset = PresetKeyFromToggles(SigPresetBars, SigPresetWave, SigPresetPulse);
        bool second = ReferenceEquals(sender, SigColor2Btn);
        string? picked = PickColor(GetPresetColor(_shutterColors, preset, second));
        if (picked == null) return;
        SetPresetColor(_shutterColors, preset, second, picked);
        UpdateShutterColorUi();
        ApplyShutter();
    }

    private void BtnVoiceColor_Click(object sender, RoutedEventArgs e)
    {
        if (_loading) return;
        string preset = PresetKeyFromToggles(VoicePresetBars, VoicePresetWave, VoicePresetPulse);
        bool second = ReferenceEquals(sender, VoiceColor2Btn);
        string? picked = PickColor(GetPresetColor(_voiceColors, preset, second));
        if (picked == null) return;
        SetPresetColor(_voiceColors, preset, second, picked);
        UpdateVoiceColorUi();
        ApplySignalgram();
    }

    // ============================================================ вкладка «Рисование» (жесты)

    private void LoadDrawingFromSettings()
    {
        var d = S.Drawing;
        _drawingColor = d.Color ?? DrawingSettings.DefaultColor;
        DrawingEnabledCheck.IsChecked = d.Enabled;
        bool prev = _loading;
        _loading = true;
        try
        {
            DrawingModeCombo.SelectedIndex = d.Mode == DrawingSettings.ModeDwell ? 1 : 0;
            SetSlider(DrawingDwellSlider, d.DwellTimeMs / 1000.0);
            SetSlider(DrawingThicknessSlider, d.Thickness);
        }
        finally { _loading = prev; }
        UpdateDrawingColorUi();
        UpdateDrawingValueLabels();
        UpdateDrawingStatus();
    }

    private void UpdateDrawingColorUi() => StyleColorButton(DrawingColorBtn, _drawingColor);

    private void UpdateDrawingValueLabels()
    {
        DrawingThicknessVal.Text = $"{DrawingThicknessSlider.Value:0} px";
        DrawingDwellVal.Text = Loc.IsEnglish ? $"{DrawingDwellSlider.Value:0.0} s" : $"{DrawingDwellSlider.Value:0.0} с";
        bool dwell = DrawingModeCombo.SelectedIndex == 1;
        if (DrawingDwellSlider.IsEnabled != dwell) DrawingDwellSlider.IsEnabled = dwell;
    }

    private void Drawing_Changed(object sender, RoutedEventArgs e)
    {
        if (_loading) return;
        UpdateDrawingValueLabels();
        _main.ApplyDrawingSettings(BuildDrawingFromControls());
        UpdateDrawingStatus();
    }

    private DrawingSettings BuildDrawingFromControls()
    {
        var d = new DrawingSettings
        {
            Enabled = DrawingEnabledCheck.IsChecked == true,
            Mode = DrawingModeCombo.SelectedIndex == 1 ? DrawingSettings.ModeDwell : DrawingSettings.ModeFree,
            Color = _drawingColor,
            Thickness = DrawingThicknessSlider.Value,
            DwellTimeMs = (int)Math.Round(DrawingDwellSlider.Value * 1000.0)
        };
        d.Normalize();
        return d;
    }

    private void BtnDrawingColor_Click(object sender, RoutedEventArgs e)
    {
        if (_loading) return;
        string? picked = PickColor(_drawingColor);
        if (picked == null) return;
        _drawingColor = picked;
        UpdateDrawingColorUi();
        _main.ApplyDrawingSettings(BuildDrawingFromControls());
    }

    private void BtnDrawingUndo_Click(object sender, RoutedEventArgs e)
    {
        _main.DrawingUndo();
        UpdateDrawingStatus();
    }

    private void BtnDrawingClear_Click(object sender, RoutedEventArgs e)
    {
        _main.DrawingClear();
        UpdateDrawingStatus();
    }

    private void UpdateDrawingStatus()
    {
        if (DrawingStatusText == null) return;
        string st = _main.DrawingStatus ?? "";
        const string errPrefix = "Ошибка модели распознавания рук: ";
        string text = st.StartsWith(errPrefix, StringComparison.Ordinal)
            ? Loc.T("Ошибка модели распознавания рук") + ": " + st.Substring(errPrefix.Length)
            : Loc.T(st);
        int strokes = _main.DrawingStrokeCount;
        if (strokes > 0) text += "  ·  " + Loc.F("Линий: {0}", strokes);
        if (DrawingStatusText.Text != text) DrawingStatusText.Text = text;
    }

    // ============================================================ живой предпросмотр и таймеры

    private void PreviewTimer_Tick(object? sender, EventArgs e)
    {
        if (OverlayPanel.Visibility == Visibility.Visible || DrawingPanel.Visibility == Visibility.Visible)
        {
            long fid = _main.Pipeline.FrameId;
            if (fid == _lastPreviewFrameId) return;
            _lastPreviewFrameId = fid;
            RenderPreview();
        }
        else if (ShutterPanel.Visibility == Visibility.Visible)
        {
            RenderShutterPreview();
        }
        else if (SignalgramPanel.Visibility == Visibility.Visible)
        {
            RenderSignalgramPreview();
        }
    }

    private void StatusTimer_Tick(object? sender, EventArgs e)
    {
        if (_closed || !IsVisible) return;
        if (GeneralPanel.Visibility == Visibility.Visible) UpdateSecurityUi();
        if (PowerPanel.Visibility == Visibility.Visible) UpdatePowerMonitorUi();
        if (SoundPanel.Visibility == Visibility.Visible) UpdateSoundUi();
        if (DrawingPanel.Visibility == Visibility.Visible) UpdateDrawingStatus();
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
