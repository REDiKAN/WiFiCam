namespace WiFiCam.Models;

/// <summary>
/// Сигналограмма голоса поверх обычного видео с камеры (вкладка «Сигналограмма» окна настроек).
/// Не зависит от сигналограммы на экране шторки; координаты — проценты кадра.
/// </summary>
public sealed class SignalgramSettings
{
    /// <summary>Показывать сигналограмму поверх кадра с камеры (превью, виртуальная камера, снимок, запись).</summary>
    public bool Enabled { get; set; }

    /// <summary>Имя микрофона (устройства записи Windows); пусто — первый доступный.</summary>
    public string MicDeviceName { get; set; } = "";

    /// <summary>Визуальный пресет: "bars" — спектр, "wave" — волна, "pulse" — пульс (круг).</summary>
    public string Preset { get; set; } = "bars";

    /// <summary>Центр сигналограммы по X, % ширины кадра (0..100).</summary>
    public double X { get; set; } = 50;

    /// <summary>Центр сигналограммы по Y, % высоты кадра (0..100).</summary>
    public double Y { get; set; } = 84;

    /// <summary>Ширина сигналограммы, % ширины кадра (5..100).</summary>
    public double Size { get; set; } = 35;

    /// <summary>Поворот сигналограммы по часовой стрелке, градусы (0..360).</summary>
    public double Rotation { get; set; }

    /// <summary>Полупрозрачная тёмная подложка под сигналограммой (false — рисовать без фона).</summary>
    public bool Backdrop { get; set; } = true;

    /// <summary>Цвета сигналограммы для каждого пресета (спектр, волна, пульс).</summary>
    public SignalgramColors Colors { get; set; } = new();

    public void Normalize()
    {
        MicDeviceName = (MicDeviceName ?? "").Trim();
        if (Preset != "wave" && Preset != "pulse") Preset = "bars";
        X = ClampPct(X, 50);
        Y = ClampPct(Y, 84);
        Size = double.IsFinite(Size) ? Math.Clamp(Size, 5, 100) : 35;
        Rotation = double.IsFinite(Rotation) ? ((Rotation % 360) + 360) % 360 : 0;
        Colors ??= new SignalgramColors();
        Colors.Normalize();
    }

    private static double ClampPct(double v, double fallback) => double.IsFinite(v) ? Math.Clamp(v, 0, 100) : fallback;

    public SignalgramSettings Clone()
    {
        var c = (SignalgramSettings)MemberwiseClone();
        c.Colors = (Colors ?? new SignalgramColors()).Clone();
        c.Normalize();
        return c;
    }

    public bool SameAs(SignalgramSettings other) =>
        Enabled == other.Enabled && MicDeviceName == other.MicDeviceName && Preset == other.Preset &&
        X == other.X && Y == other.Y && Size == other.Size && Rotation == other.Rotation &&
        Backdrop == other.Backdrop &&
        (Colors ?? new SignalgramColors()).SameAs(other.Colors ?? new SignalgramColors());
}
