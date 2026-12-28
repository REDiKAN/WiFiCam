using System.Windows;
using WiFiCam.Services;

namespace WiFiCam;

// Запись видео (MJPEG AVI 1280×720, 30 к/с) из текущего кадра — с зеркалом, поворотом, оверлеями и шторкой.
public partial class MainWindow
{
    private readonly VideoRecorder _recorder = new();

    internal bool IsRecording => _recorder.IsRecording;

    private void BtnRecord_Click(object sender, RoutedEventArgs e) => ToggleRecording();

    private void ToggleRecording()
    {
        try
        {
            if (_recorder.IsRecording)
            {
                string? path = _recorder.Stop();
                Log.Write($"Record stopped: {path}");
                UpdateRecordingUi();
                if (!string.IsNullOrEmpty(path) && _trayIcon != null)
                {
                    try
                    {
                        _trayIcon.ShowBalloonTip(2500, "WiFiCam", Loc.F("Запись сохранена: {0}", path),
                            System.Windows.Forms.ToolTipIcon.Info);
                    }
                    catch { }
                }
            }
            else
            {
                if (!_connected || !_pipeline.HasFrame) return;
                if (_recorder.Start(_pipeline))
                    Log.Write($"Record started: {_recorder.CurrentPath}");
                UpdateRecordingUi();
            }
        }
        catch (Exception ex)
        {
            Log.Write("Record error: " + ex.Message);
            UpdateRecordingUi();
        }
    }

    /// <summary>Останавливает запись без уведомления (обрыв связи/выход).</summary>
    private void StopRecordingQuietly()
    {
        if (!_recorder.IsRecording) return;
        try
        {
            string? path = _recorder.Stop();
            Log.Write($"Record stopped: {path}");
        }
        catch { }
        UpdateRecordingUi();
    }

    private void UpdateRecordingUi()
    {
        if (BtnRecord != null)
        {
            bool rec = _recorder.IsRecording;
            if (BtnRecord.IsChecked != rec) BtnRecord.IsChecked = rec;
            string content = rec ? Loc.T("Стоп запись") : Loc.T("Запись");
            if (!Equals(BtnRecord.Content, content)) BtnRecord.Content = content;
            bool canRecord = _connected && _pipeline.HasFrame && !(_powerMode == PowerMode.Paused || _pausedByPhone);
            if (BtnRecord.IsEnabled != canRecord) BtnRecord.IsEnabled = canRecord;
            if (_trayRecordItem != null)
                _trayRecordItem.Text = Loc.T(rec ? "Остановить запись" : "Начать запись");
        }
        UpdateTrayIconIfNeeded();
    }
}
