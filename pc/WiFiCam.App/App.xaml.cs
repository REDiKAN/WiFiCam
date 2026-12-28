using System.Windows;
using WiFiCam.Services;

namespace WiFiCam;

public partial class App : Application
{
    protected override void OnStartup(StartupEventArgs e)
    {
        try
        {
            var settings = new SettingsService().Load();
            Loc.SetLanguage(settings.Language);
            ThemeManager.Apply(settings.Theme);
        }
        catch
        {
            // настройки недоступны — остаётся тема по умолчанию
        }
        base.OnStartup(e);
    }
}
