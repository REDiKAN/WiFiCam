using System.Globalization;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Threading;
using WiFiCam.Models;
using WiFiCam.Services;

namespace WiFiCam;

// Тап-фокус, сброс фокуса и компенсация экспозиции (карточка «ФОКУС И ЭКСПОЗИЦИЯ» + клики по превью).
public partial class MainWindow
{
    private static string ExposureUnsupportedText => Loc.T("не поддерживается");
    private const double DefaultExposureStep = 0.1;

    private static Brush ExposureValueBrush => ThemeManager.Brush("TextButtonBrush");

    private bool _exposureSupported;
    private double _exposureMin;
    private double _exposureMax;
    private double _exposure;
    private bool _updatingExposure;

    private DispatcherTimer? _exposureSendTimer;
    private DispatcherTimer? _previewClickTimer;
    private (double Nx, double Ny)? _pendingFocusPoint;

    // --------------------------------------------------- STATUS от телефона

    /// <summary>Применяет поля фокуса/экспозиции из STATUS к UI (нейтральное состояние, если полей нет).</summary>
    private void ApplyFocusExposureStatus(StreamStatusDto st)
    {
        double min = st.ExposureMin ?? 0.0;
        double max = st.ExposureMax ?? 0.0;
        bool hasRange = st.ExposureMin.HasValue && st.ExposureMax.HasValue &&
                        double.IsFinite(min) && double.IsFinite(max);
        if (!hasRange || max <= min)
        {
            // Старый телефон (полей нет) или диапазон 0..0 — компенсация не поддерживается.
            SetExposureUnsupported();
            return;
        }

        double step = DefaultExposureStep;
        if (st.ExposureStep.HasValue && double.IsFinite(st.ExposureStep.Value) && st.ExposureStep.Value > 0.0)
            step = st.ExposureStep.Value;
        double range = max - min;
        if (step > range) step = range;

        _exposureSupported = true;
        _exposureMin = min;
        _exposureMax = max;

        // Пока пользователь двигает слайдер и ждёт отправки, не перебиваем его значение входящим STATUS.
        bool pending = _exposureSendTimer?.IsEnabled == true;
        double shown = pending ? _exposure : Math.Clamp(st.Exposure ?? 0.0, min, max);

        _updatingExposure = true;
        try
        {
            ExposureSlider.IsSnapToTickEnabled = true;
            ExposureSlider.SmallChange = step;
            ExposureSlider.LargeChange = step * 5.0;
            ExposureSlider.TickFrequency = step;
            if (ExposureSlider.Minimum != min) ExposureSlider.Minimum = min;
            if (ExposureSlider.Maximum != max) ExposureSlider.Maximum = max;
            if (!pending)
            {
                ExposureSlider.Value = shown;
                _exposure = ExposureSlider.Value; // с учётом привязки к шагу
            }
            else
            {
                _exposure = Math.Clamp(_exposure, min, max);
            }
        }
        finally
        {
            _updatingExposure = false;
        }

        ExposureValueText.Text = FormatEv(_exposure);
        ExposureValueText.Foreground = ExposureValueBrush;
        UpdateFocusExposureButtons();
    }

    private void SetExposureUnsupported()
    {
        _exposureSupported = false;
        _exposureMin = 0.0;
        _exposureMax = 0.0;
        _exposure = 0.0;
        _exposureSendTimer?.Stop();

        _updatingExposure = true;
        try
        {
            ExposureSlider.IsSnapToTickEnabled = true;
            ExposureSlider.TickFrequency = DefaultExposureStep;
            ExposureSlider.SmallChange = DefaultExposureStep;
            ExposureSlider.LargeChange = DefaultExposureStep * 5.0;
            if (ExposureSlider.Minimum != -2.0) ExposureSlider.Minimum = -2.0;
            if (ExposureSlider.Maximum != 2.0) ExposureSlider.Maximum = 2.0;
            ExposureSlider.Value = 0.0;
        }
        finally
        {
            _updatingExposure = false;
        }

        ExposureValueText.Text = ExposureUnsupportedText;
        ExposureValueText.Foreground = (Brush)FindResource("MutedBrush");
        UpdateFocusExposureButtons();
    }

    /// <summary>Сброс состояния фокуса/экспозиции при отключении или смене камеры.</summary>
    private void ResetFocusExposure()
    {
        _pendingFocusPoint = null;
        _previewClickTimer?.Stop();
        SetExposureUnsupported();
    }

    private void UpdateFocusExposureButtons()
    {
        bool connected = _connected && _client != null;
        if (ResetFocusBtn.IsEnabled != connected) ResetFocusBtn.IsEnabled = connected;
        bool sliderEnabled = connected && _exposureSupported;
        if (ExposureSlider.IsEnabled != sliderEnabled) ExposureSlider.IsEnabled = sliderEnabled;
    }

    // ------------------------------------------------------------- слайдер EV

    private void EnsureFocusExposureTimers()
    {
        if (_exposureSendTimer == null)
        {
            _exposureSendTimer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(150) };
            _exposureSendTimer.Tick += ExposureSendTimer_Tick;
        }
        if (_previewClickTimer == null)
        {
            // Ожидание в пределах системного времени двойного клика, чтобы отличить его от одиночного.
            int doubleClickMs = GetDoubleClickWindowMs();
            _previewClickTimer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(doubleClickMs) };
            _previewClickTimer.Tick += PreviewClickTimer_Tick;
        }
    }

    [DllImport("user32.dll")]
    private static extern uint GetDoubleClickTime();

    private static int GetDoubleClickWindowMs()
    {
        try
        {
            uint ms = GetDoubleClickTime();
            if (ms >= 100 && ms <= 2000) return (int)ms;
        }
        catch
        {
            // при недоступности WinAPI используем значение по умолчанию
        }
        return 500;
    }

    private void ExposureSlider_ValueChanged(object sender, RoutedPropertyChangedEventArgs<double> e)
    {
        if (_updatingExposure || !_exposureSupported || !_connected) return;
        if (!double.IsFinite(e.NewValue)) return;

        _exposure = Math.Clamp(e.NewValue, _exposureMin, _exposureMax);
        ExposureValueText.Text = FormatEv(_exposure);
        ExposureValueText.Foreground = ExposureValueBrush;

        // Debounce: отправляем set_exposure, когда пользователь отпустил слайдер / перестал двигать.
        EnsureFocusExposureTimers();
        _exposureSendTimer!.Stop();
        _exposureSendTimer.Start();
    }

    private void ExposureSendTimer_Tick(object? sender, EventArgs e)
    {
        _exposureSendTimer?.Stop();
        if (!_exposureSupported || !_connected || _client == null) return;
        _client.SendExposure(_exposure);
    }

    private void ResetFocusBtn_Click(object sender, RoutedEventArgs e)
    {
        SendResetFocusCommand();
    }

    private void SendResetFocusCommand()
    {
        if (!_connected || _client == null) return;
        _client.SendResetFocus();
    }

    // ---------------------------------------------------------- клики по превью

    private void PreviewBorder_MouseLeftButtonDown(object sender, MouseButtonEventArgs e)
    {
        double nx = 0.0, ny = 0.0;
        bool inImage = _connected && _streaming && _client != null &&
                       TryGetPreviewPoint(e.GetPosition(PreviewImage), out nx, out ny);

        if (e.ClickCount >= 2)
        {
            // Двойной клик — сброс фокуса; отложенный одиночный клик отменяем.
            _previewClickTimer?.Stop();
            _pendingFocusPoint = null;
            if (inImage)
            {
                SendResetFocusCommand();
                e.Handled = true;
            }
            return;
        }

        if (e.ClickCount == 1 && inImage)
        {
            EnsureFocusExposureTimers();
            _pendingFocusPoint = (nx, ny);
            _previewClickTimer!.Stop();
            _previewClickTimer.Start();
            e.Handled = true;
        }
        // Клики вне отрисованной картинки (чёрные поля) игнорируем.
    }

    private void PreviewClickTimer_Tick(object? sender, EventArgs e)
    {
        _previewClickTimer?.Stop();
        var point = _pendingFocusPoint;
        _pendingFocusPoint = null;
        if (point == null) return;
        if (!_connected || !_streaming || _client == null) return;

        var (rx, ry) = MapDisplayedPointToRaw(point.Value.Nx, point.Value.Ny);
        _client.SendFocusAt(rx, ry);
    }

    /// <summary>Прямоугольник реально отрисованной картинки внутри PreviewImage (Stretch=Uniform).</summary>
    private bool TryGetDisplayedRect(out Rect rect)
    {
        rect = Rect.Empty;
        int fw = _pipeline.Width;
        int fh = _pipeline.Height;
        if (fw <= 0 || fh <= 0) return false;

        int rotation = NormalizeRotation(_pipeline.Rotation);
        double contentW = rotation is 90 or 270 ? fh : fw;
        double contentH = rotation is 90 or 270 ? fw : fh;

        double aw = PreviewImage.ActualWidth;
        double ah = PreviewImage.ActualHeight;
        if (aw <= 1.0 || ah <= 1.0) return false;

        double scale = Math.Min(aw / contentW, ah / contentH);
        if (!double.IsFinite(scale) || scale <= 0.0) return false;

        double w = contentW * scale;
        double h = contentH * scale;
        double x = (aw - w) / 2.0;
        double y = (ah - h) / 2.0;
        rect = new Rect(x, y, w, h);
        return true;
    }

    /// <summary>Точка в координатах PreviewImage → нормированные (0..1) координаты отображённого кадра.</summary>
    private bool TryGetPreviewPoint(Point p, out double nx, out double ny)
    {
        nx = 0.0;
        ny = 0.0;
        if (!_pipeline.HasFrame) return false;
        if (!TryGetDisplayedRect(out Rect rect)) return false;
        if (p.X < rect.Left || p.X > rect.Right || p.Y < rect.Top || p.Y > rect.Bottom) return false;

        nx = Math.Clamp((p.X - rect.Left) / rect.Width, 0.0, 1.0);
        ny = Math.Clamp((p.Y - rect.Top) / rect.Height, 0.0, 1.0);
        return true;
    }

    /// <summary>
    /// Переводит нормированную точку (0..1) из отображённого кадра (уже зеркаленного/повёрнутого)
    /// в нормированные координаты сырого кадра телефона с учётом _pipeline.Mirror и _pipeline.Rotation.
    /// </summary>
    internal (double X, double Y) MapDisplayedPointToRaw(double nx, double ny)
        => MapDisplayedPointToRaw(nx, ny, _pipeline.Mirror, _pipeline.Rotation);

    /// <summary>Чистая функция маппинга: отображённый кадр = поворот (по часовой) + зеркало по горизонтали.</summary>
    internal static (double X, double Y) MapDisplayedPointToRaw(double nx, double ny, bool mirror, int rotation)
    {
        nx = Math.Clamp(nx, 0.0, 1.0);
        ny = Math.Clamp(ny, 0.0, 1.0);

        // Обратное преобразование: сначала снимаем зеркало по горизонтали, затем обратный поворот.
        double dx = mirror ? 1.0 - nx : nx;
        double dy = ny;

        double rx, ry;
        switch (NormalizeRotation(rotation))
        {
            case 90:
                // сырой (x,y) → повёрнутый (1-y, x)
                rx = dy;
                ry = 1.0 - dx;
                break;
            case 180:
                rx = 1.0 - dx;
                ry = 1.0 - dy;
                break;
            case 270:
                // сырой (x,y) → повёрнутый (y, 1-x)
                rx = 1.0 - dy;
                ry = dx;
                break;
            default:
                rx = dx;
                ry = dy;
                break;
        }
        return (Math.Clamp(rx, 0.0, 1.0), Math.Clamp(ry, 0.0, 1.0));
    }

    private static int NormalizeRotation(int rotation)
    {
        int r = ((rotation % 360) + 360) % 360;
        int q = (int)Math.Round(r / 90.0) % 4;
        if (q < 0) q += 4;
        return q * 90;
    }

    private static string FormatEv(double ev)
    {
        if (!double.IsFinite(ev)) ev = 0.0;
        double rounded = Math.Round(ev, 1, MidpointRounding.AwayFromZero);
        if (rounded == 0.0) rounded = 0.0; // убираем "-0.0"
        string text = rounded > 0.0
            ? "+" + rounded.ToString("0.0", CultureInfo.InvariantCulture)
            : rounded.ToString("0.0", CultureInfo.InvariantCulture);
        return text + " EV";
    }
}
