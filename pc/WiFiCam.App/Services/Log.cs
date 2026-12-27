using System.IO;

namespace WiFiCam.Services;

/// <summary>Простой файловый лог: %LOCALAPPDATA%\WiFiCam\wificam.log (до 1 МБ).</summary>
public static class Log
{
    private static readonly object Sync = new();
    private static readonly string FilePath = Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "WiFiCam", "wificam.log");

    public static string PathName => FilePath;

    public static void Write(string message)
    {
        try
        {
            lock (Sync)
            {
                var dir = System.IO.Path.GetDirectoryName(FilePath);
                if (!string.IsNullOrEmpty(dir)) Directory.CreateDirectory(dir);
                var fi = new FileInfo(FilePath);
                if (fi.Exists && fi.Length > 1_000_000) fi.Delete();
                File.AppendAllText(FilePath, $"{DateTime.Now:HH:mm:ss.fff} {message}\r\n");
            }
        }
        catch
        {
            // логирование не должно влиять на работу приложения
        }
    }
}
