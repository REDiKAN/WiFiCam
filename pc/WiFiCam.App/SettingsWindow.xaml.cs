using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;
using Microsoft.Win32;
using WiFiCam.Models;

namespace WiFiCam;

/// <summary>Окно настроек с вкладками «Общие» и «Оверлеи». Изменения применяются сразу.</summary>
public partial class SettingsWindow : Window
{
    private const int PreviewW = 384;
    private const int PreviewH = 216;

    private readonly MainWindow _main;
    private readonly WriteableBitmap _previewBitmap;
    private readonly DispatcherTimer _previewTimer;
    private bool _loading = true;
    private string _framePath = "";
    private string _wmImagePath = "";
    private long _lastPreviewFrameId = -1;
    private bool _noSignalShown;

    private AppSettings S => _main.Settings;

    public SettingsWindow(MainWindow main)
    {
        _main = main;
        InitializeComponent();

        _previewBitmap = new WriteableBitmap(PreviewW, PreviewH, 96, 96, PixelFormats.Bgra32, null);
        PreviewImage.Source = _previewBitmap;

        LoadGeneralFromSettings();
        LoadOverlayFromSettings();
        SelectTab(false);
        _loading = false;

        _previewTimer = new DispatcherTimer(DispatcherPriority.Background) { Interval = TimeSpan.FromMilliseconds(66) };
        _previewTimer.Tick += PreviewTimer_Tick;
        _previewTimer.Start();
        Closed += (_, _) => _previewTimer.Stop();
    }

    // ============================================================ вкладки

    private void SelectTab(bool overlays)
    {
        TabGeneral.IsChecked = !overlays;
        TabOverlay.IsChecked = overlays;
        GeneralPanel.Visibility = overlays ? Visibility.Collapsed : Visibility.Visible;
        OverlayPanel.Visibility = overlays ? Visibility.Visible : Visibility.Collapsed;
        if (overlays)
        {
            _lastPreviewFrameId = -1;
            RenderPreview();
        }
    }

    private void TabGeneral_Click(object sender, RoutedEventArgs e) => SelectTab(false);
    private void TabOverlay_Click(object sender, RoutedEventArgs e) => SelectTab(true);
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

    // ============================================================ живой предпросмотр

    private void PreviewTimer_Tick(object? sender, EventArgs e)
    {
        if (OverlayPanel.Visibility != Visibility.Visible) return;
        long fid = _main.Pipeline.FrameId;
        if (fid == _lastPreviewFrameId) return;
        _lastPreviewFrameId = fid;
        RenderPreview();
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
