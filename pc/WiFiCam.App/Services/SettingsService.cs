using System.IO;
using System.Text.Json;
using WiFiCam.Models;

namespace WiFiCam.Services;

public sealed class SettingsService
{
    private static readonly JsonSerializerOptions JsonOptions = new()
    {
        WriteIndented = true,
        PropertyNameCaseInsensitive = true
    };

    private readonly string _path = Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
        "WiFiCam", "settings.json");

    public string FilePath => _path;

    public AppSettings Load()
    {
        AppSettings? result = null;
        try
        {
            if (File.Exists(_path))
                result = JsonSerializer.Deserialize<AppSettings>(File.ReadAllText(_path), JsonOptions);
        }
        catch
        {
            // повреждённый файл настроек — начинаем со значений по умолчанию
        }
        result ??= new AppSettings();
        result.Normalize();
        return result;
    }

    public void Save(AppSettings settings)
    {
        try
        {
            var dir = Path.GetDirectoryName(_path);
            if (!string.IsNullOrEmpty(dir)) Directory.CreateDirectory(dir);
            File.WriteAllText(_path, JsonSerializer.Serialize(settings, JsonOptions));
        }
        catch
        {
            // не критично: настройки просто не сохранятся
        }
    }
}
