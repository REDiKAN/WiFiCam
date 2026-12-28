using System.Globalization;

namespace WiFiCam.Models;

/// <summary>Рисование жестами поверх видео: вкл/выкл, режим, цвет и толщина линии, задержка наведения.</summary>
public sealed class DrawingSettings
{
    public const string DefaultColor = "#FF4D6D";
    public const string ModeFree = "free";   // указательный палец поднят — линия за кончиком, кулак/ладонь — пауза
    public const string ModeDwell = "dwell"; // наведение указательным пальцем + задержка: точка → линия → точка

    /// <summary>Режим рисования включён (рисунок виден в превью, камере, снимке и записи).</summary>
    public bool Enabled { get; set; }

    /// <summary>Режим: "free" — свободная линия указательным пальцем, "dwell" — точки по задержке наведения.</summary>
    public string Mode { get; set; } = ModeFree;

    /// <summary>Цвет линий, "#RRGGBB".</summary>
    public string Color { get; set; } = DefaultColor;

    /// <summary>Толщина линии в пикселях кадра 1080p (масштабируется пропорционально высоте кадра), 2..24.</summary>
    public double Thickness { get; set; } = 8;

    /// <summary>Задержка наведения в режиме «По точкам», миллисекунды (400..2000).</summary>
    public int DwellTimeMs { get; set; } = 700;

    public void Normalize()
    {
        if (Mode != ModeDwell) Mode = ModeFree;
        string s = (Color ?? "").Trim().TrimStart('#');
        Color = s.Length == 6 && uint.TryParse(s, NumberStyles.HexNumber, CultureInfo.InvariantCulture, out _)
            ? "#" + s.ToUpperInvariant()
            : DefaultColor;
        Thickness = double.IsFinite(Thickness) ? Math.Clamp(Thickness, 2, 24) : 8;
        DwellTimeMs = Math.Clamp(DwellTimeMs, 400, 2000);
    }

    public DrawingSettings Clone()
    {
        var c = (DrawingSettings)MemberwiseClone();
        c.Normalize();
        return c;
    }
}
