namespace WiFiCam.Models;

/// <summary>Настройки приложения, сохраняются в %LOCALAPPDATA%\WiFiCam\settings.json.</summary>
public sealed class AppSettings
{
    /// <summary>"1080p" или "720p".</summary>
    public string Resolution { get; set; } = "1080p";

    /// <summary>Камера при запуске: "front" (фронтальная) или "back" (основная).</summary>
    public string DefaultCamera { get; set; } = "front";

    public bool MirrorFront { get; set; } = true;
    public bool MirrorBack { get; set; }

    public string? LastPhoneId { get; set; }
    public string? LastPhoneName { get; set; }

    public void Normalize()
    {
        if (Resolution != "720p" && Resolution != "1080p") Resolution = "1080p";
        if (DefaultCamera != "front" && DefaultCamera != "back") DefaultCamera = "front";
    }

    public (int Width, int Height, int Bitrate) GetVideoParams() =>
        Resolution == "720p" ? (1280, 720, 3_000_000) : (1920, 1080, 6_000_000);

    public bool MirrorFor(string camera) => camera == "front" ? MirrorFront : MirrorBack;
}
