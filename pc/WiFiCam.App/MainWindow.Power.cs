using System.Globalization;
using WiFiCam.Models;
using WiFiCam.Services;

namespace WiFiCam;

// Экономия батареи: мониторинг заряда/температуры/теплового статуса телефона и автоматические действия
// (только уведомление, снижение качества 720p30 H.264 или приостановка трансляции командой set_paused).
public partial class MainWindow
{
    internal enum PowerMode { Normal, Reduced, Paused }

    private const int MinReducedBitrate = 2_500_000;
    private const int BatteryRecoverDelta = 5;   // гистерезис восстановления, %
    private const double OverheatRecoverDelta = 3.0; // гистерезис восстановления, °C

    private PowerMode _powerMode = PowerMode.Normal;
    private bool _sessionReducedConfig; // текущее соединение установлено с облегчёнными параметрами
    private bool _powerLowActive;
    private bool _powerHotActive;
    private string? _powerNotice;
    private bool _pausedByPhone;

    // Последние полученные от телефона данные питания/тепла.
    private int? _phoneBattery;
    private bool? _phoneCharging;
    private double? _phoneBatteryTemp;
    private string? _phoneThermal;
    private DateTime _phonePowerStatusUtc = DateTime.MinValue;

    // Последние данные STATUS о звуке.
    private bool? _phoneAudioActive;
    private string? _phoneAudioSource;
    private bool? _phoneAudioSupported;
    private string? _phoneAudioNote;

    internal PowerMode CurrentPowerMode => _powerMode;

    /// <summary>Фактические параметры видео с учётом режима экономии батареи.</summary>
    private (int Width, int Height, int Fps, int Bitrate, string Codec) GetEffectiveVideoConfig()
    {
        if (_powerMode == PowerMode.Reduced)
            return (1280, 720, 30, MinReducedBitrate, "h264");
        var (w, h, fps, bitrate) = _settings.GetVideoParams();
        return (w, h, fps, bitrate, _settings.Codec);
    }

    /// <summary>Сохранённые данные STATUS о питании/температуре (обновляются в OnPhoneStatus).</summary>
    private void StorePhonePowerStatus(StreamStatusDto st)
    {
        _phoneBattery = st.Battery;
        _phoneCharging = st.Charging;
        _phoneBatteryTemp = st.BatteryTemp;
        _phoneThermal = st.Thermal;
        _phonePowerStatusUtc = DateTime.UtcNow;

        _phoneAudioActive = st.AudioActive;
        _phoneAudioSource = st.AudioSource;
        _phoneAudioSupported = st.AudioSupported;
        _phoneAudioNote = st.AudioNote;
    }

    private void ClearPhoneStatusInfo()
    {
        _phoneBattery = null;
        _phoneCharging = null;
        _phoneBatteryTemp = null;
        _phoneThermal = null;
        _phonePowerStatusUtc = DateTime.MinValue;
        _phoneAudioActive = null;
        _phoneAudioSource = null;
        _phoneAudioSupported = null;
        _phoneAudioNote = null;
    }

    private static int ThermalSeverity(string? thermal) => thermal switch
    {
        "light" => 1,
        "moderate" => 2,
        "severe" => 3,
        "critical" => 4,
        "emergency" => 5,
        "shutdown" => 6,
        _ => 0
    };

    internal static string ThermalRu(string? thermal) => thermal switch
    {
        "light" => Loc.T("лёгкий нагрев"),
        "moderate" => Loc.T("умеренный нагрев"),
        "severe" => Loc.T("сильный перегрев"),
        "critical" => Loc.T("критический перегрев"),
        "emergency" => Loc.T("аварийный перегрев"),
        "shutdown" => Loc.T("отключение из-за перегрева"),
        _ => Loc.T("норма")
    };

    /// <summary>Пересчитывает условия низкого заряда/перегрева и применяет выбранные действия.</summary>
    private void EvaluatePowerPolicy()
    {
        bool enabled = _settings.PowerSaverEnabled;
        if (!enabled || _client == null || !_connected)
        {
            if (!enabled)
            {
                _powerLowActive = false;
                _powerHotActive = false;
                _powerNotice = null;
                ApplyPowerMode(PowerMode.Normal);
            }
            return;
        }

        // Низкий заряд.
        bool chargingIgnore = _settings.IgnoreCharging && _phoneCharging == true;
        if (_phoneBattery is int b)
        {
            if (_powerLowActive)
            {
                if (chargingIgnore || b >= _settings.LowBatteryPercent + BatteryRecoverDelta)
                    _powerLowActive = false;
            }
            else if (!chargingIgnore && b <= _settings.LowBatteryPercent)
            {
                _powerLowActive = true;
            }
        }
        else
        {
            _powerLowActive = false;
        }

        // Перегрев: температура батареи или тяжёлый тепловой статус Android (severe и выше).
        double? temp = _phoneBatteryTemp;
        int sev = ThermalSeverity(_phoneThermal);
        if (_powerHotActive)
        {
            bool tempRecovered = temp == null || temp <= _settings.OverheatTempC - OverheatRecoverDelta;
            if (tempRecovered && sev < 3) _powerHotActive = false;
        }
        else if ((temp != null && temp >= _settings.OverheatTempC) || sev >= 3)
        {
            _powerHotActive = true;
        }

        var reasons = new List<string>();
        string? action = null; // pause > reduce > notify
        if (_powerLowActive)
        {
            string a = _settings.LowBatteryAction;
            reasons.Add(Loc.F("Низкий заряд: {0}% (порог {1}%)", _phoneBattery, _settings.LowBatteryPercent));
            action = MergeAction(action, a);
        }
        if (_powerHotActive)
        {
            string a = _settings.OverheatAction;
            string tempText = temp?.ToString("0.0", CultureInfo.InvariantCulture) ?? "";
            if (temp != null && temp >= _settings.OverheatTempC)
                reasons.Add(Loc.F("Перегрев: {0} °C (порог {1} °C)", tempText, _settings.OverheatTempC));
            else if (temp != null)
                reasons.Add(Loc.F("Перегрев: {0} °C, {1}", tempText, ThermalRu(_phoneThermal)));
            else
                reasons.Add(Loc.F("Перегрев: {0}", ThermalRu(_phoneThermal)));
            action = MergeAction(action, a);
        }

        _powerNotice = reasons.Count > 0 ? string.Join("; ", reasons) : null;

        PowerMode newMode = PowerMode.Normal;
        if (_powerLowActive || _powerHotActive)
        {
            if (action == "pause") newMode = PowerMode.Paused;
            else if (action == "reduce") newMode = PowerMode.Reduced;
        }
        ApplyPowerMode(newMode);
    }

    private static string MergeAction(string? current, string next)
    {
        if (current == "pause" || next == "pause") return "pause";
        if (current == "reduce" || next == "reduce") return "reduce";
        return "notify";
    }

    private void ApplyPowerMode(PowerMode newMode)
    {
        var old = _powerMode;
        if (newMode == old) return;
        _powerMode = newMode;
        Log.Write($"Power mode {old} -> {newMode}: {_powerNotice ?? "норма"} (batt={_phoneBattery} charging={_phoneCharging} temp={_phoneBatteryTemp} thermal={_phoneThermal})");

        var client = _client;
        switch (newMode)
        {
            case PowerMode.Paused:
                _pausedByPhone = true;
                _streaming = false;
                _pipeline.DropVideo = true;
                if (_connected && client != null)
                    client.SendPaused(true);
                _pipeline.Clear();
                _lastRenderedFrameId = -1;
                break;

            case PowerMode.Reduced:
                _pausedByPhone = false;
                _pipeline.DropVideo = false;
                if (_wantConnected) ReconnectNow();
                break;

            case PowerMode.Normal:
                _pipeline.DropVideo = false;
                if (old == PowerMode.Paused)
                {
                    _pausedByPhone = false;
                    if (_sessionReducedConfig)
                    {
                        // Соединение было установлено в облегчённом режиме — переподключаемся с обычными настройками.
                        if (_wantConnected) ReconnectNow();
                    }
                    else if (_connected && client != null)
                    {
                        client.SendPaused(false);
                    }
                }
                else if (old == PowerMode.Reduced)
                {
                    if (_wantConnected) ReconnectNow();
                }
                break;
        }
    }

    /// <summary>Сброс состояния экономии батареи (при ручном отключении/смене телефона).</summary>
    private void ResetPowerState()
    {
        _powerLowActive = false;
        _powerHotActive = false;
        _powerNotice = null;
        _pausedByPhone = false;
        _sessionReducedConfig = false;
        _powerMode = PowerMode.Normal;
        _pipeline.DropVideo = false;
        ClearPhoneStatusInfo();
    }

    // ------------------------------------------------------------ настройки из окна «Экономия батареи»

    internal void UpdatePowerSaverEnabled(bool enabled)
    {
        if (_settings.PowerSaverEnabled == enabled) return;
        _settings.PowerSaverEnabled = enabled;
        _settingsService.Save(_settings);
        EvaluatePowerPolicy();
    }

    internal void UpdateLowBatterySettings(int percent, string action, bool ignoreCharging)
    {
        percent = Math.Clamp(percent, 5, 50);
        string a = action == "notify" || action == "pause" ? action : "reduce";
        if (_settings.LowBatteryPercent == percent && _settings.LowBatteryAction == a && _settings.IgnoreCharging == ignoreCharging)
            return;
        _settings.LowBatteryPercent = percent;
        _settings.LowBatteryAction = a;
        _settings.IgnoreCharging = ignoreCharging;
        _settingsService.Save(_settings);
        EvaluatePowerPolicy();
    }

    internal void UpdateOverheatSettings(int tempC, string action)
    {
        tempC = Math.Clamp(tempC, 35, 60);
        string a = action == "notify" || action == "pause" ? action : "reduce";
        if (_settings.OverheatTempC == tempC && _settings.OverheatAction == a) return;
        _settings.OverheatTempC = tempC;
        _settings.OverheatAction = a;
        _settingsService.Save(_settings);
        EvaluatePowerPolicy();
    }

    /// <summary>Снимок данных для вкладок «Экономия батареи» и «Звук» окна настроек.</summary>
    internal sealed record MonitorInfo(
        int? Battery, bool? Charging, double? BatteryTemp, string? Thermal,
        bool HasStatus, bool StatusFresh,
        string PowerModeText, string? PowerNotice,
        bool PowerLowActive, bool PowerHotActive,
        bool? AudioActive, string? AudioSource, bool? AudioSupported, string? AudioNote,
        bool AudioHasDecoder, bool AudioConnected);

    internal MonitorInfo GetMonitorInfo()
    {
        bool fresh = _phonePowerStatusUtc != DateTime.MinValue &&
                     (DateTime.UtcNow - _phonePowerStatusUtc).TotalSeconds < 20 &&
                     _client != null && _connected;
        string mode = _powerMode switch
        {
            PowerMode.Reduced => Loc.T("снижено качество (720p30 H.264, 2.5 Мбит/с)"),
            PowerMode.Paused => Loc.T("трансляция приостановлена"),
            _ => _powerNotice != null ? Loc.T("только предупреждение") : Loc.T("обычный")
        };
        return new MonitorInfo(
            _phoneBattery, _phoneCharging, _phoneBatteryTemp, _phoneThermal,
            _phonePowerStatusUtc != DateTime.MinValue, fresh,
            mode, _powerNotice,
            _powerLowActive, _powerHotActive,
            _phoneAudioActive, _phoneAudioSource, _phoneAudioSupported, _phoneAudioNote,
            _audio.HasDecoder, _client != null && _connected);
    }
}
