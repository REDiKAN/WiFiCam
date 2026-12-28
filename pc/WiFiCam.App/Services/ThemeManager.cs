using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Interop;
using System.Windows.Media;

namespace WiFiCam.Services;

/// <summary>Цветовая тема интерфейса: набор именованных цветов (ресурсов кистей) и применение ко всем окнам.</summary>
public sealed class ThemeInfo
{
    public required string Id { get; init; }
    public required string Name { get; init; }
    public required string Description { get; init; }
    public required bool IsDark { get; init; }
    public required IReadOnlyDictionary<string, string> Palette { get; init; }
}

/// <summary>
/// Менеджер тем оформления. Все цвета XAML привязаны к DynamicResource-кистям из Application.Resources;
/// Apply() заменяет кисти, и открытые окна перекрашиваются сразу. Выбор темы хранится в AppSettings.Theme.
/// </summary>
public static class ThemeManager
{
    public const string DefaultThemeId = "dark";

    private static readonly Dictionary<string, string> DarkPalette = new()
    {
        ["WindowBgBrush"] = "#0E1117",
        ["CardBgBrush"] = "#161B24",
        ["CardBorderBrush"] = "#242C3A",
        ["TextPrimaryBrush"] = "#E8ECF2",
        ["TextSecondaryBrush"] = "#B9C3D3",
        ["TextButtonBrush"] = "#DCE3EE",
        ["MutedBrush"] = "#8B95A7",
        ["AccentBrush"] = "#3B7BFF",
        ["AccentHoverBrush"] = "#528BFF",
        ["AccentPressedBrush"] = "#2F66DB",
        ["AccentTextBrush"] = "#FFFFFF",
        ["ControlBgBrush"] = "#1E2430",
        ["ControlBorderBrush"] = "#2E3646",
        ["ControlHoverBgBrush"] = "#262E3D",
        ["PressedBgBrush"] = "#2B4F8F",
        ["SelectedBgBrush"] = "#2B4F8F",
        ["SelectedBorderBrush"] = "#4C8DFF",
        ["InputBgBrush"] = "#0E131B",
        ["InputBorderBrush"] = "#2E3646",
        ["PopupBgBrush"] = "#161B24",
        ["ComboHighlightBgBrush"] = "#2B4F8F",
        ["ComboSelectedBgBrush"] = "#26406B",
        ["ListItemHoverBgBrush"] = "#1C2330",
        ["ListItemSelectedBgBrush"] = "#26406B",
        ["TabTextBrush"] = "#C8D1DF",
        ["LinkBrush"] = "#6FA8FF",
        ["SuccessBrush"] = "#3FD18A",
        ["WarningBrush"] = "#F0B43C",
        ["DangerBrush"] = "#FF6B6B",
        ["WarningPanelBgBrush"] = "#2A2113",
        ["WarningPanelBorderBrush"] = "#6B5220",
        ["WarningPanelTextBrush"] = "#F2D08A",
        ["PreviewBgBrush"] = "#04060A",
        ["PreviewMutedBrush"] = "#4E5A6E",
    };

    private static readonly Dictionary<string, string> CorpBluePalette = new()
    {
        ["WindowBgBrush"] = "#0A192B",
        ["CardBgBrush"] = "#0F2439",
        ["CardBorderBrush"] = "#1E3D5C",
        ["TextPrimaryBrush"] = "#EAF3FC",
        ["TextSecondaryBrush"] = "#B9D2EA",
        ["TextButtonBrush"] = "#D5E5F6",
        ["MutedBrush"] = "#85A4C4",
        ["AccentBrush"] = "#2E7BE6",
        ["AccentHoverBrush"] = "#4A91F2",
        ["AccentPressedBrush"] = "#2065C4",
        ["AccentTextBrush"] = "#FFFFFF",
        ["ControlBgBrush"] = "#15314E",
        ["ControlBorderBrush"] = "#274A70",
        ["ControlHoverBgBrush"] = "#1C4068",
        ["PressedBgBrush"] = "#1F4E8C",
        ["SelectedBgBrush"] = "#1F4E8C",
        ["SelectedBorderBrush"] = "#5FA4FF",
        ["InputBgBrush"] = "#081A2E",
        ["InputBorderBrush"] = "#274A70",
        ["PopupBgBrush"] = "#0F2439",
        ["ComboHighlightBgBrush"] = "#1D4472",
        ["ComboSelectedBgBrush"] = "#235089",
        ["ListItemHoverBgBrush"] = "#163555",
        ["ListItemSelectedBgBrush"] = "#1F4776",
        ["TabTextBrush"] = "#C2D8F0",
        ["LinkBrush"] = "#7FB9FF",
        ["SuccessBrush"] = "#46D19A",
        ["WarningBrush"] = "#F2B84B",
        ["DangerBrush"] = "#FF7A7A",
        ["WarningPanelBgBrush"] = "#152B44",
        ["WarningPanelBorderBrush"] = "#3D6EA6",
        ["WarningPanelTextBrush"] = "#D6E9FF",
        ["PreviewBgBrush"] = "#040C18",
        ["PreviewMutedBrush"] = "#54708E",
    };

    private static readonly Dictionary<string, string> MonoPalette = new()
    {
        ["WindowBgBrush"] = "#0A0A0A",
        ["CardBgBrush"] = "#141414",
        ["CardBorderBrush"] = "#2C2C2C",
        ["TextPrimaryBrush"] = "#F2F2F2",
        ["TextSecondaryBrush"] = "#C8C8C8",
        ["TextButtonBrush"] = "#E4E4E4",
        ["MutedBrush"] = "#8F8F8F",
        ["AccentBrush"] = "#EDEDED",
        ["AccentHoverBrush"] = "#FFFFFF",
        ["AccentPressedBrush"] = "#CFCFCF",
        ["AccentTextBrush"] = "#0A0A0A",
        ["ControlBgBrush"] = "#1A1A1A",
        ["ControlBorderBrush"] = "#3A3A3A",
        ["ControlHoverBgBrush"] = "#262626",
        ["PressedBgBrush"] = "#3A3A3A",
        ["SelectedBgBrush"] = "#E8E8E8",
        ["SelectedBorderBrush"] = "#FFFFFF",
        ["InputBgBrush"] = "#0F0F0F",
        ["InputBorderBrush"] = "#3A3A3A",
        ["PopupBgBrush"] = "#141414",
        ["ComboHighlightBgBrush"] = "#333333",
        ["ComboSelectedBgBrush"] = "#454545",
        ["ListItemHoverBgBrush"] = "#242424",
        ["ListItemSelectedBgBrush"] = "#3A3A3A",
        ["TabTextBrush"] = "#D0D0D0",
        ["LinkBrush"] = "#FFFFFF",
        ["SuccessBrush"] = "#DADADA",
        ["WarningBrush"] = "#BDBDBD",
        ["DangerBrush"] = "#FFFFFF",
        ["WarningPanelBgBrush"] = "#1E1E1E",
        ["WarningPanelBorderBrush"] = "#5C5C5C",
        ["WarningPanelTextBrush"] = "#DDDDDD",
        ["PreviewBgBrush"] = "#000000",
        ["PreviewMutedBrush"] = "#6E6E6E",
    };

    private static readonly Dictionary<string, string> SandPalette = new()
    {
        ["WindowBgBrush"] = "#F2E7D3",
        ["CardBgBrush"] = "#FBF5EA",
        ["CardBorderBrush"] = "#E0CEB0",
        ["TextPrimaryBrush"] = "#3A2E20",
        ["TextSecondaryBrush"] = "#6B5842",
        ["TextButtonBrush"] = "#4A3A28",
        ["MutedBrush"] = "#8A765E",
        ["AccentBrush"] = "#BE7426",
        ["AccentHoverBrush"] = "#D1883A",
        ["AccentPressedBrush"] = "#A3611C",
        ["AccentTextBrush"] = "#FFFFFF",
        ["ControlBgBrush"] = "#F3E8D4",
        ["ControlBorderBrush"] = "#D9C5A4",
        ["ControlHoverBgBrush"] = "#EADBC0",
        ["PressedBgBrush"] = "#DFCAA6",
        ["SelectedBgBrush"] = "#8C5A2B",
        ["SelectedBorderBrush"] = "#C2782A",
        ["InputBgBrush"] = "#FFFBF4",
        ["InputBorderBrush"] = "#D9C5A4",
        ["PopupBgBrush"] = "#FBF5EA",
        ["ComboHighlightBgBrush"] = "#F0E0C6",
        ["ComboSelectedBgBrush"] = "#E5D0AE",
        ["ListItemHoverBgBrush"] = "#F1E4CF",
        ["ListItemSelectedBgBrush"] = "#E7D3B4",
        ["TabTextBrush"] = "#5C4A35",
        ["LinkBrush"] = "#A25B12",
        ["SuccessBrush"] = "#2E7D4F",
        ["WarningBrush"] = "#A86500",
        ["DangerBrush"] = "#B3412E",
        ["WarningPanelBgBrush"] = "#FFF3D6",
        ["WarningPanelBorderBrush"] = "#E0BF76",
        ["WarningPanelTextBrush"] = "#6B4A00",
        ["PreviewBgBrush"] = "#1B140B",
        ["PreviewMutedBrush"] = "#8A7A64",
    };

    private static readonly Dictionary<string, string> MintPalette = new()
    {
        ["WindowBgBrush"] = "#E6F6F2",
        ["CardBgBrush"] = "#F7FFFC",
        ["CardBorderBrush"] = "#BEE2D9",
        ["TextPrimaryBrush"] = "#123B36",
        ["TextSecondaryBrush"] = "#3C625D",
        ["TextButtonBrush"] = "#1F4B45",
        ["MutedBrush"] = "#5E8882",
        ["AccentBrush"] = "#0E9C89",
        ["AccentHoverBrush"] = "#17B39D",
        ["AccentPressedBrush"] = "#0B8373",
        ["AccentTextBrush"] = "#FFFFFF",
        ["ControlBgBrush"] = "#EFFAF7",
        ["ControlBorderBrush"] = "#B5DAD2",
        ["ControlHoverBgBrush"] = "#DDF2ED",
        ["PressedBgBrush"] = "#C6E6DF",
        ["SelectedBgBrush"] = "#0E7F72",
        ["SelectedBorderBrush"] = "#16A394",
        ["InputBgBrush"] = "#FFFFFF",
        ["InputBorderBrush"] = "#B5DAD2",
        ["PopupBgBrush"] = "#F7FFFC",
        ["ComboHighlightBgBrush"] = "#DDF2ED",
        ["ComboSelectedBgBrush"] = "#C9E9E2",
        ["ListItemHoverBgBrush"] = "#E3F4EF",
        ["ListItemSelectedBgBrush"] = "#C9E9E2",
        ["TabTextBrush"] = "#2F5B55",
        ["LinkBrush"] = "#087F73",
        ["SuccessBrush"] = "#0C8A63",
        ["WarningBrush"] = "#A86500",
        ["DangerBrush"] = "#C23B3B",
        ["WarningPanelBgBrush"] = "#FFF3D6",
        ["WarningPanelBorderBrush"] = "#E0BF76",
        ["WarningPanelTextBrush"] = "#6B4A00",
        ["PreviewBgBrush"] = "#04120F",
        ["PreviewMutedBrush"] = "#5E8882",
    };

    private static readonly Dictionary<string, string> LavenderPalette = new()
    {
        ["WindowBgBrush"] = "#F1ECFA",
        ["CardBgBrush"] = "#FAF8FF",
        ["CardBorderBrush"] = "#D9CEEE",
        ["TextPrimaryBrush"] = "#2E2346",
        ["TextSecondaryBrush"] = "#564973",
        ["TextButtonBrush"] = "#3B2F58",
        ["MutedBrush"] = "#7A6E92",
        ["AccentBrush"] = "#7B5BD6",
        ["AccentHoverBrush"] = "#8C6EE3",
        ["AccentPressedBrush"] = "#6848C1",
        ["AccentTextBrush"] = "#FFFFFF",
        ["ControlBgBrush"] = "#F4EFFC",
        ["ControlBorderBrush"] = "#D5C9EC",
        ["ControlHoverBgBrush"] = "#E8E0F7",
        ["PressedBgBrush"] = "#D9CEF0",
        ["SelectedBgBrush"] = "#6B4CC9",
        ["SelectedBorderBrush"] = "#9A82E8",
        ["InputBgBrush"] = "#FFFFFF",
        ["InputBorderBrush"] = "#D5C9EC",
        ["PopupBgBrush"] = "#FAF8FF",
        ["ComboHighlightBgBrush"] = "#E8E0F7",
        ["ComboSelectedBgBrush"] = "#DCD0F3",
        ["ListItemHoverBgBrush"] = "#EDE6F9",
        ["ListItemSelectedBgBrush"] = "#DCD0F3",
        ["TabTextBrush"] = "#50426C",
        ["LinkBrush"] = "#6544C0",
        ["SuccessBrush"] = "#2E7D5B",
        ["WarningBrush"] = "#A86500",
        ["DangerBrush"] = "#C0392B",
        ["WarningPanelBgBrush"] = "#FFF3D6",
        ["WarningPanelBorderBrush"] = "#E0BF76",
        ["WarningPanelTextBrush"] = "#6B4A00",
        ["PreviewBgBrush"] = "#0C0A16",
        ["PreviewMutedBrush"] = "#7A6E92",
    };

    public static IReadOnlyList<ThemeInfo> Themes { get; } = new List<ThemeInfo>
    {
        new() { Id = "dark", Name = "Стандартная тёмная", Description = "Текущая тема WiFiCam — тёмный графит и синий акцент", IsDark = true, Palette = DarkPalette },
        new() { Id = "corp-blue", Name = "Корпоративный синий", Description = "Глубокий тёмно-синий с ярким деловым акцентом", IsDark = true, Palette = CorpBluePalette },
        new() { Id = "mono", Name = "Чистый монохром", Description = "Контрастный чёрно-белый интерфейс без цвета", IsDark = true, Palette = MonoPalette },
        new() { Id = "sand", Name = "Тёплый песочный", Description = "Светлая тема: кремовый песок, тёплый коричневый и янтарный акцент", IsDark = false, Palette = SandPalette },
        new() { Id = "mint", Name = "Свежий мятно-бирюзовый", Description = "Светлая тема: прохладная мята и бирюзовый акцент", IsDark = false, Palette = MintPalette },
        new() { Id = "lavender", Name = "Лавандовый пастельный", Description = "Светлая тема: пастельная лаванда и фиолетовый акцент", IsDark = false, Palette = LavenderPalette },
    };

    public static string CurrentId { get; private set; } = DefaultThemeId;

    public static event Action<string>? ThemeChanged;

    public static string Normalize(string? id)
    {
        foreach (var t in Themes)
        {
            if (string.Equals(t.Id, id, StringComparison.OrdinalIgnoreCase)) return t.Id;
        }
        return DefaultThemeId;
    }

    public static ThemeInfo Get(string? id)
    {
        string norm = Normalize(id);
        foreach (var t in Themes)
        {
            if (t.Id == norm) return t;
        }
        return Themes[0];
    }

    /// <summary>Применяет тему: обновляет кисти в ресурсах приложения, заголовки окон и уведомляет подписчиков.</summary>
    public static void Apply(string? id)
    {
        var info = Get(id);
        CurrentId = info.Id;
        var app = Application.Current;
        if (app == null) return;

        foreach (var kv in info.Palette)
            app.Resources[kv.Key] = CreateBrush(kv.Value);

        foreach (Window w in app.Windows)
            ApplyTitleBar(w);

        try { ThemeChanged?.Invoke(info.Id); } catch { }
    }

    /// <summary>Кисть из ресурсов приложения (для кода, которому нужен цвет темы).</summary>
    public static Brush Brush(string key)
    {
        if (Application.Current != null && Application.Current.TryFindResource(key) is Brush b) return b;
        return Brushes.Gray;
    }

    private static SolidColorBrush CreateBrush(string hex)
    {
        try
        {
            var color = (Color)ColorConverter.ConvertFromString(hex)!;
            var brush = new SolidColorBrush(color);
            brush.Freeze();
            return brush;
        }
        catch
        {
            return Brushes.Gray;
        }
    }

    /// <summary>Тёмный/светлый заголовок окна (DWM immersive dark mode) в тон выбранной теме.</summary>
    public static void ApplyTitleBar(Window window)
    {
        try
        {
            var hwnd = new WindowInteropHelper(window).Handle;
            if (hwnd == IntPtr.Zero) return;
            bool dark = Get(CurrentId).IsDark;
            int value = dark ? 1 : 0;
            if (DwmSetWindowAttribute(hwnd, 20, ref value, sizeof(int)) != 0)
                DwmSetWindowAttribute(hwnd, 19, ref value, sizeof(int)); // Windows 10 1903/1909
        }
        catch
        {
            // DWM может быть недоступен (например, в сеансе без композиции) — не критично
        }
    }

    [DllImport("dwmapi.dll")]
    private static extern int DwmSetWindowAttribute(IntPtr hwnd, int attr, ref int value, int size);
}
