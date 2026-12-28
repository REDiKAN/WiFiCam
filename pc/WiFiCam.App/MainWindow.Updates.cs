using System.Net.Http;
using System.Text.Json;
using WiFiCam.Services;

namespace WiFiCam;

// Обновления: версия программы и проверка новых релизов на GitHub (вкладка «Обновления»).
public partial class MainWindow
{
    private const string ReleasesApiUrl = "https://api.github.com/repos/REDiKAN/WiFiCam/releases/latest";
    private const string ReleasesPageUrl = "https://github.com/REDiKAN/WiFiCam/releases/latest";
    private const string GitHubUrl = "https://github.com/REDiKAN/WiFiCam";

    private bool _updateBusy;
    private string _updateState = "checking";
    private string _updateArg = "";

    internal static string GitHubRepoUrl => GitHubUrl;

    /// <summary>Версия программы, например «1.4.0» (из версии сборки).</summary>
    internal static string AppVersionText
    {
        get
        {
            var v = typeof(MainWindow).Assembly.GetName().Version ?? new Version(0, 0, 0);
            return $"{v.Major}.{v.Minor}.{Math.Max(v.Build, 0)}";
        }
    }

    internal string UpdateStatusText { get; private set; } = Loc.T("Проверка обновлений…");
    internal string? UpdateUrl { get; private set; }
    internal bool UpdateAvailable => UpdateUrl != null;
    internal bool UpdateBusy => _updateBusy;

    internal event Action? UpdateStateChanged;

    private void RaiseUpdateState()
    {
        try { UpdateStateChanged?.Invoke(); } catch { }
    }

    private void SetUpdateState(string state, string arg = "")
    {
        _updateState = state;
        _updateArg = arg;
        RefreshUpdateStatusText();
    }

    /// <summary>Пересобирает текст статуса обновлений на текущем языке (вызывается и при смене языка).</summary>
    internal void RefreshUpdateStatusText()
    {
        UpdateStatusText = _updateState switch
        {
            "checking" => Loc.T("Проверка обновлений…"),
            "off" => Loc.T("Автообновление выключено"),
            "available" => Loc.F("Доступна новая версия {0}", _updateArg),
            "latest" => Loc.F("У вас последняя версия ({0})", _updateArg),
            "unknown" => Loc.T("Не удалось определить версию последнего релиза"),
            "error" => Loc.F("Не удалось проверить обновления: {0}", _updateArg),
            _ => Loc.T("Автообновление выключено")
        };
        RaiseUpdateState();
    }

    internal void UpdateAutoUpdate(bool enabled)
    {
        _settings.AutoUpdate = enabled;
        _settingsService.Save(_settings);
        Log.Write($"AutoUpdate={enabled}");
        if (enabled)
        {
            _ = CheckUpdatesAsync();
        }
        else
        {
            UpdateUrl = null;
            SetUpdateState("off");
        }
    }

    /// <summary>Проверка последнего релиза на GitHub (без скачивания и установки).</summary>
    internal async Task CheckUpdatesAsync()
    {
        if (_updateBusy) return;
        _updateBusy = true;
        UpdateUrl = null;
        SetUpdateState("checking");
        try
        {
            var asm = typeof(MainWindow).Assembly.GetName().Version ?? new Version(0, 0, 0);
            var current = new Version(asm.Major, asm.Minor, Math.Max(asm.Build, 0));
            using var http = new HttpClient { Timeout = TimeSpan.FromSeconds(8) };
            http.DefaultRequestHeaders.UserAgent.ParseAdd($"WiFiCam/{AppVersionText}");
            string json = await http.GetStringAsync(ReleasesApiUrl);
            using var doc = JsonDocument.Parse(json);
            string tag = doc.RootElement.TryGetProperty("tag_name", out var t) ? (t.GetString() ?? "") : "";
            string url = doc.RootElement.TryGetProperty("html_url", out var u) ? (u.GetString() ?? "") : "";
            if (Version.TryParse(tag.TrimStart('v', 'V'), out var latest))
            {
                if (latest > current)
                {
                    UpdateUrl = url.Length > 0 ? url : ReleasesPageUrl;
                    SetUpdateState("available", $"{latest.Major}.{latest.Minor}.{Math.Max(latest.Build, 0)}");
                }
                else
                {
                    SetUpdateState("latest", AppVersionText);
                }
            }
            else
            {
                SetUpdateState("unknown");
            }
        }
        catch (Exception ex)
        {
            SetUpdateState("error", ex.Message);
        }
        finally
        {
            _updateBusy = false;
            RaiseUpdateState();
            Log.Write("Update check: " + UpdateStatusText);
        }
    }

    internal void UpdateLanguage(string language)
    {
        string lang = Loc.Normalize(language);
        if (_settings.Language == lang && Loc.Current == lang) return;
        _settings.Language = lang;
        _settingsService.Save(_settings);
        Log.Write($"Language={lang}");
        Loc.SetLanguage(lang);
    }
}
