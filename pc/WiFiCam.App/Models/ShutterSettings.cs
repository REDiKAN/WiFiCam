using System.IO;
using System.Text.Json.Serialization;

namespace WiFiCam.Models;

/// <summary>
/// Содержимое экрана приватной шторки (вкладка «Шторка» окна настроек): надпись, таймер с момента
/// включения шторки, картинка на заднем фоне и сигналограмма голоса с микрофона.
/// Пустые настройки — прежний чёрный кадр.
/// </summary>
public sealed class ShutterSettings
{
    /// <summary>Надпись на экране шторки (можно несколько строк; пустая — не показывать).</summary>
    public string Text { get; set; } = "";

    /// <summary>Показывать таймер «сколько прошло с открытия шторки» (ЧЧ:ММ:СС).</summary>
    public bool ShowTimer { get; set; }

    /// <summary>Путь к картинке на заднем фоне (PNG/JPG/BMP/GIF); пустая строка — чёрный фон.</summary>
    public string BackgroundPath { get; set; } = "";

    /// <summary>Как размещать картинку: "fill" — заполнить кадр с обрезкой краёв, "fit" — вписать целиком.</summary>
    public string BackgroundMode { get; set; } = "fill";

    // ------------------------------------------------------------ сигналограмма голоса

    /// <summary>Показывать сигналограмму голоса (визуализацию звука с микрофона).</summary>
    public bool ShowSignalgram { get; set; }

    /// <summary>Имя микрофона (устройства записи Windows); пусто — первый доступный.</summary>
    public string MicDeviceName { get; set; } = "";

    /// <summary>Визуальный пресет сигналограммы: "bars" — спектр, "wave" — волна, "pulse" — пульс (круг).</summary>
    public string SignalgramPreset { get; set; } = "bars";

    /// <summary>Центр сигналограммы по X, % ширины кадра (0..100).</summary>
    public double SignalgramX { get; set; } = 50;

    /// <summary>Центр сигналограммы по Y, % высоты кадра (0..100).</summary>
    public double SignalgramY { get; set; } = 80;

    /// <summary>Ширина сигналограммы, % ширины кадра (5..100).</summary>
    public double SignalgramSize { get; set; } = 40;

    /// <summary>Поворот сигналограммы по часовой стрелке, градусы (0..360).</summary>
    public double SignalgramRotation { get; set; }

    /// <summary>Полупрозрачная тёмная подложка под сигналограммой (false — рисовать без фона).</summary>
    public bool SignalgramBackdrop { get; set; } = true;

    /// <summary>Цвета сигналограммы для каждого пресета (спектр, волна, пульс).</summary>
    public SignalgramColors Colors { get; set; } = new();

    /// <summary>Есть ли на шторке что-то кроме чёрного кадра (по этим данным прячется бейдж на превью).</summary>
    [JsonIgnore]
    public bool HasContent =>
        !string.IsNullOrWhiteSpace(Text) || ShowTimer || ShowSignalgram ||
        (!string.IsNullOrWhiteSpace(BackgroundPath) && File.Exists(BackgroundPath));

    public void Normalize()
    {
        Text ??= "";
        BackgroundPath = (BackgroundPath ?? "").Trim();
        if (BackgroundMode != "fit") BackgroundMode = "fill";

        MicDeviceName = (MicDeviceName ?? "").Trim();
        if (SignalgramPreset != "wave" && SignalgramPreset != "pulse") SignalgramPreset = "bars";
        SignalgramX = ClampPct(SignalgramX, 50);
        SignalgramY = ClampPct(SignalgramY, 80);
        SignalgramSize = double.IsFinite(SignalgramSize) ? Math.Clamp(SignalgramSize, 5, 100) : 40;
        SignalgramRotation = double.IsFinite(SignalgramRotation)
            ? ((SignalgramRotation % 360) + 360) % 360
            : 0;
        Colors ??= new SignalgramColors();
        Colors.Normalize();
    }

    private static double ClampPct(double v, double fallback) => double.IsFinite(v) ? Math.Clamp(v, 0, 100) : fallback;

    public ShutterSettings Clone()
    {
        var c = (ShutterSettings)MemberwiseClone();
        c.Colors = (Colors ?? new SignalgramColors()).Clone();
        c.Normalize();
        return c;
    }

    public bool SameAs(ShutterSettings other) =>
        Text == other.Text && ShowTimer == other.ShowTimer &&
        BackgroundPath == other.BackgroundPath && BackgroundMode == other.BackgroundMode &&
        ShowSignalgram == other.ShowSignalgram && MicDeviceName == other.MicDeviceName &&
        SignalgramPreset == other.SignalgramPreset && SignalgramX == other.SignalgramX &&
        SignalgramY == other.SignalgramY && SignalgramSize == other.SignalgramSize &&
        SignalgramRotation == other.SignalgramRotation && SignalgramBackdrop == other.SignalgramBackdrop &&
        (Colors ?? new SignalgramColors()).SameAs(other.Colors ?? new SignalgramColors());
}
