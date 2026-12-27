namespace WiFiCam.Models;

/// <summary>Настройки оверлеев (вкладка «Оверлеи» окна настроек). Все координаты — проценты кадра (0..100).</summary>
public sealed class OverlaySettings
{
    // Время/дата с компьютера: "off" | "time" | "date" | "datetime"
    public string ClockMode { get; set; } = "off";
    public double ClockX { get; set; } = 2;
    public double ClockY { get; set; } = 2;

    // Имя / фамилия / должность — три независимые надписи
    public bool ShowName { get; set; }
    public string NameText { get; set; } = "";
    public bool ShowSurname { get; set; }
    public string SurnameText { get; set; } = "";
    public bool ShowTitle { get; set; }
    public string TitleText { get; set; } = "";
    public double NameX { get; set; } = 2;
    public double NameY { get; set; } = 70;

    // Рамка: "none" | "frame1" | "frame2" | "frame3" | "custom"
    public string FrameMode { get; set; } = "none";
    public string CustomFramePath { get; set; } = "";

    // Водяной знак — картинка (PNG), статично в любом месте
    public bool ShowWatermarkImage { get; set; }
    public string WatermarkImagePath { get; set; } = "";
    public double WatermarkImageX { get; set; } = 82;
    public double WatermarkImageY { get; set; } = 78;
    public double WatermarkImageWidth { get; set; } = 15; // % ширины кадра

    // Водяной знак — надпись в любом месте
    public bool ShowWatermarkText { get; set; }
    public string WatermarkTextValue { get; set; } = "";
    public double WatermarkTextX { get; set; } = 74;
    public double WatermarkTextY { get; set; } = 5;

    // Чёрно-белое изображение
    public bool BlackAndWhite { get; set; }

    public void Normalize()
    {
        if (ClockMode != "time" && ClockMode != "date" && ClockMode != "datetime") ClockMode = "off";
        if (FrameMode != "frame1" && FrameMode != "frame2" && FrameMode != "frame3" && FrameMode != "custom")
            FrameMode = "none";
        ClockX = Clamp(ClockX); ClockY = Clamp(ClockY);
        NameX = Clamp(NameX); NameY = Clamp(NameY);
        WatermarkImageX = Clamp(WatermarkImageX); WatermarkImageY = Clamp(WatermarkImageY);
        WatermarkTextX = Clamp(WatermarkTextX); WatermarkTextY = Clamp(WatermarkTextY);
        WatermarkImageWidth = double.IsFinite(WatermarkImageWidth) ? Math.Clamp(WatermarkImageWidth, 3, 100) : 15;
        NameText ??= ""; SurnameText ??= ""; TitleText ??= ""; WatermarkTextValue ??= "";
        CustomFramePath ??= ""; WatermarkImagePath ??= "";
    }

    private static double Clamp(double v) => double.IsFinite(v) ? Math.Clamp(v, 0, 100) : 0;

    public OverlaySettings Clone()
    {
        var c = (OverlaySettings)MemberwiseClone();
        c.Normalize();
        return c;
    }
}
