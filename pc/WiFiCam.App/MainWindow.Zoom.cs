using System.Globalization;
using System.Windows;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Threading;
using WiFiCam.Models;
using WiFiCam.Services;

namespace WiFiCam;

// Зум и выбор объектива на телефоне: пресеты 0.5×/1×/2×/3×, слайдер и колесо мыши над превью.
// Телефон сам выбирает объектив (ультраширик / основной / телевик) и/или цифровой кроп;
// ПК только отправляет итоговый зум относительно основного объектива 1×.
public partial class MainWindow
{
    private const double ZoomDefaultMin = 0.5;
    private const double ZoomDefaultMax = 8.0;
    private const double ZoomPresetTolerance = 0.05; // активная пилюля = текущий зум ±0.05
    private const double ZoomWheelStep = 0.25;
    private const double ZoomSliderStep = 0.1;
    private const int ZoomSendDelayMs = 300; // задержка отправки при движении слайдера/колеса

    private StreamClient? _zoomSessionClient; // клиент, для которого инициализировано состояние зума
    private double _zoom = 1.0;               // отображаемый текущий зум (относительно основного объектива)
    private double _zoomMin = ZoomDefaultMin;
    private double _zoomMax = ZoomDefaultMax;
    private bool _zoomKnown;                  // телефон присылал поля зума (иначе старый протокол — UI выключен)
    private string? _zoomCamera;              // сторона камеры, для которой пришли последние данные
    private bool _zoomUpdatingUi;             // защита от рекурсии при программной установке слайдера
    private DispatcherTimer? _zoomSendTimer;  // отложенная отправка команды set_zoom

    /// <summary>Вызывается из конструктора после InitializeComponent.</summary>
    private void InitZoom()
    {
        _zoomSendTimer = new DispatcherTimer(DispatcherPriority.Input)
        {
            Interval = TimeSpan.FromMilliseconds(ZoomSendDelayMs)
        };
        _zoomSendTimer.Tick += ZoomSendTimer_Tick;
        UpdateZoomUi();
    }

    // Зум доступен только при активном подключении и только если телефон сообщил поля зума.
    private bool CanZoom => !_closing && _client != null && _connected && _zoomKnown;

    /// <summary>Новое подключение (или его закрытие) — состояние зума сбрасывается на 1×.</summary>
    private void SyncZoomSession()
    {
        if (ReferenceEquals(_zoomSessionClient, _client)) return;
        _zoomSessionClient = _client;
        _zoomSendTimer?.Stop();
        _zoom = 1.0;
        _zoomMin = ZoomDefaultMin;
        _zoomMax = ZoomDefaultMax;
        _zoomKnown = false;
        _zoomCamera = null;
    }

    /// <summary>Обработка STATUS от телефона: текущий зум, границы и смена стороны камеры.</summary>
    private void OnZoomStatus(StreamStatusDto st)
    {
        SyncZoomSession();

        // Смена стороны камеры — отображение сбрасывается на 1× (телефон тоже сбрасывает зум).
        string? cam = string.IsNullOrEmpty(st.Camera) ? null : st.Camera;
        if (cam != null)
        {
            if (_zoomCamera != null && cam != _zoomCamera)
            {
                _zoomSendTimer?.Stop();
                _zoom = 1.0;
                _zoomMin = ZoomDefaultMin;
                _zoomMax = ZoomDefaultMax;
            }
            _zoomCamera = cam;
        }

        bool anyZoomField = st.Zoom.HasValue || st.ZoomMin.HasValue || st.ZoomMax.HasValue;

        if (st.ZoomMin.HasValue || st.ZoomMax.HasValue)
        {
            double min = st.ZoomMin ?? ZoomDefaultMin;
            double max = st.ZoomMax ?? ZoomDefaultMax;
            if (min > 0 && max > 0 && min <= max)
            {
                _zoomMin = min;
                _zoomMax = max;
            }
        }
        if (anyZoomField) _zoomKnown = true;

        // Пока пользователь двигает слайдер/колесо (команда ещё не отправлена), значение не дёргаем.
        bool interacting = _zoomSendTimer?.IsEnabled == true;

        if (st.Zoom is double z && !double.IsNaN(z) && !double.IsInfinity(z))
        {
            if (!interacting)
            {
                _zoom = Math.Clamp(z, _zoomMin, _zoomMax);
            }
        }

        _zoom = Math.Clamp(_zoom, _zoomMin, _zoomMax);
        UpdateZoomUi(syncSlider: !interacting);
    }

    /// <summary>
    /// Обновляет доступность, активные пресеты, слайдер и подпись текущего зума.
    /// syncSlider = false — не двигать бегунок (чтобы не мешать перетаскиванию слайдера).
    /// </summary>
    private void UpdateZoomUi(bool syncSlider = true)
    {
        if (_closing || _zoomSendTimer == null) return;
        SyncZoomSession();

        bool can = CanZoom;
        double z = Math.Clamp(_zoom, _zoomMin, _zoomMax);

        UpdateZoomPreset(ZoomBtn05, 0.5, can, z);
        UpdateZoomPreset(ZoomBtn1, 1.0, can, z);
        UpdateZoomPreset(ZoomBtn2, 2.0, can, z);
        UpdateZoomPreset(ZoomBtn3, 3.0, can, z);

        _zoomUpdatingUi = true;
        try
        {
            if (Math.Abs(ZoomSlider.Minimum - _zoomMin) > 1e-9) ZoomSlider.Minimum = _zoomMin;
            if (Math.Abs(ZoomSlider.Maximum - _zoomMax) > 1e-9) ZoomSlider.Maximum = _zoomMax;
            if (syncSlider)
            {
                double sliderValue = Math.Clamp(Math.Round(z, 2), _zoomMin, _zoomMax);
                if (Math.Abs(ZoomSlider.Value - sliderValue) > 1e-6) ZoomSlider.Value = sliderValue;
            }
            if (ZoomSlider.IsEnabled != can) ZoomSlider.IsEnabled = can;
        }
        finally
        {
            _zoomUpdatingUi = false;
        }

        string text = z.ToString("0.0#", CultureInfo.InvariantCulture) + "×";
        if (ZoomValueText.Text != text) ZoomValueText.Text = text;
    }

    private void UpdateZoomPreset(ToggleButton? button, double preset, bool canZoom, double zoom)
    {
        if (button == null) return;
        // пресеты вне [zoomMin, zoomMax] недоступны (например, 0.5× без ультраширика)
        bool available = canZoom && preset >= _zoomMin - 0.001 && preset <= _zoomMax + 0.001;
        bool active = available && Math.Abs(zoom - preset) <= ZoomPresetTolerance;
        if (button.IsEnabled != available) button.IsEnabled = available;
        if (button.IsChecked != active) button.IsChecked = active;
    }

    private void ZoomPreset_Click(object sender, RoutedEventArgs e)
    {
        if (!CanZoom)
        {
            UpdateZoomUi(); // вернуть пилюлю в актуальное состояние
            return;
        }
        if (sender is not ToggleButton tb ||
            tb.Tag is not string tag ||
            !double.TryParse(tag, NumberStyles.Float, CultureInfo.InvariantCulture, out double preset))
        {
            UpdateZoomUi();
            return;
        }
        if (preset < _zoomMin - 0.001 || preset > _zoomMax + 0.001)
        {
            UpdateZoomUi(); // пресет недоступен для текущей камеры
            return;
        }

        _zoomSendTimer?.Stop();
        SendZoom(preset); // оптимистично обновляем UI, телефон подтвердит STATUS
    }

    private void ZoomSlider_ValueChanged(object sender, RoutedPropertyChangedEventArgs<double> e)
    {
        if (_zoomUpdatingUi || _initializing || _closing || ZoomSlider == null) return;
        if (double.IsNaN(e.NewValue) || double.IsInfinity(e.NewValue)) return;

        // шаг 0.1 с зажимом по диапазону
        double raw = Math.Round(e.NewValue / ZoomSliderStep, MidpointRounding.AwayFromZero) * ZoomSliderStep;
        double v = Math.Round(Math.Clamp(raw, _zoomMin, _zoomMax), 2);
        _zoom = v;

        if (CanZoom)
        {
            RestartZoomSendTimer(); // отправим команду после паузы/отпускания, не на каждое движение
        }
        // бегунок не двигаем: значение защёлкнется на шаге 0.1 после отправки/подтверждения STATUS
        UpdateZoomUi(syncSlider: false);
    }

    private void Preview_MouseWheel(object sender, MouseWheelEventArgs e)
    {
        if (!CanZoom) return;

        int steps = e.Delta / 120;
        if (steps == 0) steps = e.Delta > 0 ? 1 : -1;
        double z = Math.Clamp(_zoom + ZoomWheelStep * steps, _zoomMin, _zoomMax);
        z = Math.Round(z * 100.0) / 100.0;
        _zoom = z;

        RestartZoomSendTimer(); // колесо тоже не спамит: отправка после короткой паузы
        UpdateZoomUi();
        e.Handled = true;
    }

    private void RestartZoomSendTimer()
    {
        var timer = _zoomSendTimer;
        if (timer == null) return;
        timer.Stop();
        timer.Start();
    }

    private void ZoomSendTimer_Tick(object? sender, EventArgs e)
    {
        _zoomSendTimer?.Stop();
        if (!CanZoom) return;
        SendZoom(_zoom);
    }

    /// <summary>Отправляет телефону команду set_zoom (значение округляется и зажимается по границам).</summary>
    private void SendZoom(double zoom)
    {
        var client = _client;
        if (client == null || !_connected) return;

        double z = Math.Round(Math.Clamp(zoom, _zoomMin, _zoomMax), 2);
        _zoom = z;
        client.SendZoom(z);
        Log.Write($"SendZoom {z.ToString("0.##", CultureInfo.InvariantCulture)} " +
                  $"bounds=[{_zoomMin.ToString("0.##", CultureInfo.InvariantCulture)}..{_zoomMax.ToString("0.##", CultureInfo.InvariantCulture)}]");
        UpdateZoomUi();
    }
}
