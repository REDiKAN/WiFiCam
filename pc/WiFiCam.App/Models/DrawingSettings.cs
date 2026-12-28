using System.Globalization;

namespace WiFiCam.Models;

/// <summary>Рисование жестами (три пальца вместе) поверх видео: вкл/выкл, цвет и толщина линии.</summary>
public sealed class DrawingSettings
{
    public const string DefaultColor = "#FF4D6D";

    /// <summary>Режим рисования жестами включён (рисунок виден в превью, камере, снимке и записи).</summary>
    public bool Enabled { get; set; }

    /// <summary>Цвет линий, "#RRGGBB".</summary>
    public string Color { get; set; } = DefaultColor;

    /// <summary>Толщина линии в пикселях кадра 1080p (масштабируется пропорционально высоте кадра), 2..24.</summary>
    public double Thickness { get; set; } = 8;

    public void Normalize()
    {
        string s = (Color ?? "").Trim().TrimStart('#');
        Color = s.Length == 6 && uint.TryParse(s, NumberStyles.HexNumber, CultureInfo.InvariantCulture, out _)
            ? "#" + s.ToUpperInvariant()
            : DefaultColor;
        Thickness = double.IsFinite(Thickness) ? Math.Clamp(Thickness, 2, 24) : 8;
    }

    public DrawingSettings Clone()
    {
        var c = (DrawingSettings)MemberwiseClone();
        c.Normalize();
        return c;
    }
}
