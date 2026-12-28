using System.Globalization;

namespace WiFiCam.Models;

/// <summary>
/// Цвета сигналограммы для каждого из трёх пресетов (строки "#RRGGBB"). Хранятся отдельно в настройках
/// шторки (ShutterSettings.Colors) и в настройках сигналограммы поверх видео (SignalgramSettings.Colors).
/// </summary>
public sealed class SignalgramColors
{
    public const string DefaultSpectrumTop = "#B096FF";
    public const string DefaultSpectrumBottom = "#54E2FF";
    public const string DefaultWaveLine = "#EBF8FF";
    public const string DefaultWaveGlow = "#60E1FF";
    public const string DefaultPulsePrimary = "#68E4FF";
    public const string DefaultPulseSecondary = "#BEA0FF";

    /// <summary>Спектр: цвет верхней части столбиков (градиент сверху вниз).</summary>
    public string SpectrumTop { get; set; } = DefaultSpectrumTop;
    /// <summary>Спектр: цвет нижней части столбиков.</summary>
    public string SpectrumBottom { get; set; } = DefaultSpectrumBottom;

    /// <summary>Волна: цвет линии осциллограммы.</summary>
    public string WaveLine { get; set; } = DefaultWaveLine;
    /// <summary>Волна: цвет свечения вокруг линии.</summary>
    public string WaveGlow { get; set; } = DefaultWaveGlow;

    /// <summary>Пульс: основной цвет (нечётные столбики и центр).</summary>
    public string PulsePrimary { get; set; } = DefaultPulsePrimary;
    /// <summary>Пульс: второй цвет (чётные столбики).</summary>
    public string PulseSecondary { get; set; } = DefaultPulseSecondary;

    public void Normalize()
    {
        SpectrumTop = Norm(SpectrumTop, DefaultSpectrumTop);
        SpectrumBottom = Norm(SpectrumBottom, DefaultSpectrumBottom);
        WaveLine = Norm(WaveLine, DefaultWaveLine);
        WaveGlow = Norm(WaveGlow, DefaultWaveGlow);
        PulsePrimary = Norm(PulsePrimary, DefaultPulsePrimary);
        PulseSecondary = Norm(PulseSecondary, DefaultPulseSecondary);
    }

    private static string Norm(string? value, string fallback)
    {
        string s = (value ?? "").Trim().TrimStart('#');
        if (s.Length == 6 && uint.TryParse(s, NumberStyles.HexNumber, CultureInfo.InvariantCulture, out _))
            return "#" + s.ToUpperInvariant();
        return fallback;
    }

    public SignalgramColors Clone()
    {
        var c = (SignalgramColors)MemberwiseClone();
        c.Normalize();
        return c;
    }

    public bool SameAs(SignalgramColors other) =>
        SpectrumTop == other.SpectrumTop && SpectrumBottom == other.SpectrumBottom &&
        WaveLine == other.WaveLine && WaveGlow == other.WaveGlow &&
        PulsePrimary == other.PulsePrimary && PulseSecondary == other.PulseSecondary;

    /// <summary>Компактный ключ всех шести цветов (для кэша перерисовки).</summary>
    public string Key => SpectrumTop + "|" + SpectrumBottom + "|" + WaveLine + "|" + WaveGlow + "|" +
                          PulsePrimary + "|" + PulseSecondary;
}
