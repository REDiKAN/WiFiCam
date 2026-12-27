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

    public string? LastPhoneId { get; set; }
    public string? LastPhoneName { get; set; }

    public void Normalize()
    {
        if (Resolution != "720p" && Resolution != "720p60" && Resolution != "1080p") Resolution = "1080p";
        if (Codec != "hevc" && Codec != "h264") Codec = "h264";
        if (DefaultCamera != "front" && DefaultCamera != "back") DefaultCamera = "front";
        Overlay ??= new OverlaySettings();
        Overlay.Normalize();
    }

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
