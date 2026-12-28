namespace WiFiCam.Models;

/// <summary>Настройки приложения, сохраняются в %LOCALAPPDATA%\WiFiCam\settings.json.</summary>
public sealed class AppSettings
{
    /// <summary>"1080p" (1920×1080@30), "720p" (1280×720@30) или "720p60" (1280×720@60).</summary>
    public string Resolution { get; set; } = "1080p";

    /// <summary>Кодек потока: "h264" или "hevc" (H.265).</summary>
    public string Codec { get; set; } = "h264";

    /// <summary>Автоснижение/повышение битрейта при просадках Wi-Fi.</summary>
    public bool AdaptiveBitrate { get; set; } = true;

    /// <summary>Камера при запуске: "front" (фронтальная) или "back" (основная).</summary>
    public string DefaultCamera { get; set; } = "front";

    public bool MirrorFront { get; set; } = true;
    public bool MirrorBack { get; set; }

    /// <summary>Сворачивать окно в трей при закрытии (выход — через меню значка в трее).</summary>
    public bool MinimizeToTray { get; set; } = true;

    /// <summary>Автозапуск WiFiCam при входе в Windows (свёрнутым в трей).</summary>
    public bool StartWithWindows { get; set; }

    /// <summary>Оверлеи: время/дата, имя/фамилия/должность, рамка, водяной знак, ч/б.</summary>
    public OverlaySettings Overlay { get; set; } = new();

    /// <summary>Экран приватной шторки: надпись, таймер с момента открытия шторки, фоновая картинка.</summary>
    public ShutterSettings Shutter { get; set; } = new();

    /// <summary>Сигналограмма голоса поверх обычного видео с камеры (вкладка «Сигналограмма»).</summary>
    public SignalgramSettings Signalgram { get; set; } = new();

    /// <summary>Рисование жестами (три пальца вместе) поверх видео.</summary>
    public DrawingSettings Drawing { get; set; } = new();

    // ------------------------------------------------------------ экономия батареи

    /// <summary>Реагировать на низкий заряд и перегрев телефона (вкладка «Экономия батареи»).</summary>
    public bool PowerSaverEnabled { get; set; } = true;

    /// <summary>Порог низкого заряда батареи телефона, % (5..50).</summary>
    public int LowBatteryPercent { get; set; } = 20;

    /// <summary>Действие при низком заряде: "notify" — только предупредить, "reduce" — снизить качество, "pause" — пауза трансляции.</summary>
    public string LowBatteryAction { get; set; } = "reduce";

    /// <summary>Не реагировать на низкий заряд, пока телефон заряжается.</summary>
    public bool IgnoreCharging { get; set; } = true;

    /// <summary>Порог перегрева по температуре батареи телефона, °C (35..60).</summary>
    public int OverheatTempC { get; set; } = 43;

    /// <summary>Действие при перегреве: "notify" | "reduce" | "pause".</summary>
    public string OverheatAction { get; set; } = "reduce";

    // ------------------------------------------------------------ звук (виртуальный микрофон)

    /// <summary>Передавать звук с микрофона телефона на ПК (виртуальный микрофон).</summary>
    public bool AudioEnabled { get; set; } = true;

    /// <summary>Mute: не отправлять звук в виртуальный микрофон (микрофон телефона при этом выключается).</summary>
    public bool MicMuted { get; set; }

    /// <summary>Источник звука: "mic" — микрофон телефона, "mic_system" — микрофон + системный звук телефона.</summary>
    public string AudioSource { get; set; } = "mic";

    // ------------------------------------------------------------ обновления и локализация

    /// <summary>Автообновление: автоматически проверять новые версии на GitHub.</summary>
    public bool AutoUpdate { get; set; } = true;

    /// <summary>Язык интерфейса (пока только "ru").</summary>
    public string Language { get; set; } = "ru";

    /// <summary>Тема интерфейса: dark | corp-blue | mono | sand | mint | lavender (см. ThemeManager).</summary>
    public string Theme { get; set; } = "dark";

    // ------------------------------------------------------------ защита соединения

    /// <summary>Требовать пароль и шифровать поток (AES-256-GCM, пароль должен совпадать с паролем на телефоне).</summary>
    public bool EncryptStream { get; set; }

    /// <summary>Пароль сессии для шифрования потока (не короче 4 символов, хранится в settings.json).</summary>
    public string StreamPassword { get; set; } = "";

    public string? LastPhoneId { get; set; }
    public string? LastPhoneName { get; set; }

    public void Normalize()
    {
        if (Resolution != "720p" && Resolution != "720p60" && Resolution != "1080p") Resolution = "1080p";
        if (Codec != "hevc" && Codec != "h264") Codec = "h264";
        if (DefaultCamera != "front" && DefaultCamera != "back") DefaultCamera = "front";
        Overlay ??= new OverlaySettings();
        Overlay.Normalize();
        Shutter ??= new ShutterSettings();
        Shutter.Normalize();
        Signalgram ??= new SignalgramSettings();
        Signalgram.Normalize();
        Drawing ??= new DrawingSettings();
        Drawing.Normalize();

        LowBatteryPercent = Math.Clamp(LowBatteryPercent, 5, 50);
        OverheatTempC = Math.Clamp(OverheatTempC, 35, 60);
        LowBatteryAction = NormalizeAction(LowBatteryAction);
        OverheatAction = NormalizeAction(OverheatAction);
        AudioSource = AudioSource == "mic_system" ? "mic_system" : "mic";
        Language = Language == "en" ? "en" : "ru";
        if (Theme != "corp-blue" && Theme != "mono" && Theme != "sand" && Theme != "mint" && Theme != "lavender")
            Theme = "dark";
        StreamPassword = (StreamPassword ?? "").Trim();
    }

    private static string NormalizeAction(string? action) =>
        action == "notify" || action == "pause" ? action : "reduce";

    /// <summary>Параметры потока: разрешение, FPS и базовый битрейт (H.265 экономит ~40% трафика).</summary>
    public (int Width, int Height, int Fps, int Bitrate) GetVideoParams()
    {
        bool hevc = Codec == "hevc";
        return Resolution switch
        {
            "720p60" => (1280, 720, 60, hevc ? 3_000_000 : 5_000_000),
            "720p" => (1280, 720, 30, hevc ? 2_000_000 : 3_000_000),
            _ => (1920, 1080, 30, hevc ? 3_500_000 : 6_000_000)
        };
    }

    public bool MirrorFor(string camera) => camera == "front" ? MirrorFront : MirrorBack;
}
