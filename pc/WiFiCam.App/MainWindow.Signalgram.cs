using WiFiCam.Models;
using WiFiCam.Services;

namespace WiFiCam;

// Сигналограмма голоса поверх обычного видео с камеры (вкладка «Сигналограмма» окна настроек).
// На экране шторки своя независимая сигналограмма (MainWindow.Shutter.cs).
public partial class MainWindow
{
    private readonly MicrophoneMeter _overlayMicMeter = new();

    /// <summary>Захват микрофона для сигналограммы поверх обычного видео (и её предпросмотра в настройках).</summary>
    internal MicrophoneMeter OverlayMicrophoneMeter => _overlayMicMeter;

    /// <summary>Настройки сигналограммы поверх видео (из окна настроек): сохранить и сразу применить к потоку.</summary>
    internal void ApplySignalgramSettings(SignalgramSettings settings)
    {
        _settings.Signalgram = settings.Clone();
        _settingsService.Save(_settings);
        _pipeline.SetSignalgramSettings(_settings.Signalgram);
        UpdateMicrophoneMeters();
    }
}
