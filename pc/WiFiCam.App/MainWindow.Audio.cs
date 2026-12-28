using Microsoft.Win32;
using WiFiCam.Services;

namespace WiFiCam;

// Звук: настройки передачи звука с телефона и проверка регистрации виртуального микрофона.
public partial class MainWindow
{
    private const string VirtualMicClsid = "{C7A1E5B2-3F4D-4B8E-9A6C-2D5E8F1B7C4A}";
    private const string VirtualMicCategoryInstanceKey =
        @"CLSID\{33D9A762-90C8-11d0-BD43-00A0C911CE86}\Instance\{C7A1E5B2-3F4D-4B8E-9A6C-2D5E8F1B7C4A}";

    private readonly AudioPipeline _audio = new();

    internal AudioPipeline Audio => _audio;
    internal bool IsVirtualMicRegistered()
    {
        try
        {
            using var inst = Registry.ClassesRoot.OpenSubKey(VirtualMicCategoryInstanceKey);
            if (inst == null) return false;
            using var inproc = Registry.ClassesRoot.OpenSubKey($@"CLSID\{VirtualMicClsid}\InprocServer32");
            return inproc != null;
        }
        catch
        {
            return false;
        }
    }

    /// <summary>Отправляет телефону текущие настройки звука (используется при подключении).</summary>
    private void ApplyAudioSettingsToClient(StreamClient client)
    {
        bool active = _settings.AudioEnabled && !_settings.MicMuted;
        _audio.SetMuted(!active);
        client.SendAudio(active, _settings.AudioSource);
        Log.Write($"Audio apply: enabled={active} source={_settings.AudioSource}");
    }

    internal void UpdateAudioSettings(bool enabled, bool muted, string source)
    {
        string src = source == "mic_system" ? "mic_system" : "mic";
        if (_settings.AudioEnabled == enabled && _settings.MicMuted == muted && _settings.AudioSource == src)
            return;
        _settings.AudioEnabled = enabled;
        _settings.MicMuted = muted;
        _settings.AudioSource = src;
        _settingsService.Save(_settings);

        bool active = enabled && !muted;
        _audio.SetMuted(!active);
        if (enabled != true || muted) _audio.OnStreamStopped(); // при выключении/мьюте сбрасываем декодер
        if (_client != null && _connected)
            _client.SendAudio(active, src);
        Log.Write($"Audio settings: enabled={enabled} muted={muted} source={src}");
    }

    /// <summary>Вызывается при переключении вкладки/открытии окна настроек: принудительно переслать настройки звука.</summary>
    internal void ResendAudioSettings()
    {
        if (_client == null || !_connected) return;
        bool active = _settings.AudioEnabled && !_settings.MicMuted;
        _client.SendAudio(active, _settings.AudioSource);
    }

    // ------------------------------------------------------------ защита соединения

    /// <summary>Сохраняет настройки шифрования потока (применяются при следующем подключении).</summary>
    internal void UpdateSecuritySettings(bool enabled, string password)
    {
        string pwd = (password ?? "").Trim();
        if (_settings.EncryptStream == enabled && _settings.StreamPassword == pwd) return;
        _settings.EncryptStream = enabled;
        _settings.StreamPassword = pwd;
        _settingsService.Save(_settings);
        Log.Write($"Security: encrypt={enabled} pwdLen={pwd.Length}");
    }

    /// <summary>Текущее состояние защиты соединения для вкладки «Общие».</summary>
    internal string ConnectionSecurityText
    {
        get
        {
            if (_client == null || !_connected) return Loc.T("Нет подключения.");
            return _client.Encrypted
                ? Loc.T("Текущее соединение защищено: AES-256-GCM.")
                : Loc.T("Текущее соединение не защищено — поток передаётся открыто.");
        }
    }

    // ------------------------------------------------------------ тема интерфейса

    /// <summary>Применяет и сохраняет тему оформления (вкладка «Темы»).</summary>
    internal void UpdateTheme(string themeId)
    {
        string id = ThemeManager.Normalize(themeId);
        if (_settings.Theme == id && ThemeManager.CurrentId == id) return;
        _settings.Theme = id;
        _settingsService.Save(_settings);
        ThemeManager.Apply(id);
        Log.Write($"Theme={id}");
    }
}
