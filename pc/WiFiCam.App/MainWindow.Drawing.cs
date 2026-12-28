using System.Windows;
using WiFiCam.Models;
using WiFiCam.Services;

namespace WiFiCam;

// Рисование жестами «три пальца вместе» поверх видео (вкладка «Рисование» и кнопка в главном окне).
public partial class MainWindow
{
    private HandDrawingService? _handDrawing;

    internal HandDrawingService? HandDrawing => _handDrawing;

    internal string DrawingStatus => _handDrawing?.Status ?? "Рисование выключено";

    internal int DrawingStrokeCount => _handDrawing?.StrokeCount ?? 0;

    private void InitDrawing()
    {
        _handDrawing = new HandDrawingService(_pipeline);
        _pipeline.SetHandDrawing(_handDrawing);
        ApplyDrawingToService();
        UpdateDrawingUi();
    }

    private void ApplyDrawingToService()
    {
        if (_handDrawing == null) return;
        _handDrawing.SetOptions(_settings.Drawing.Color, _settings.Drawing.Thickness, _settings.Drawing.Mode, _settings.Drawing.DwellTimeMs);
        _handDrawing.SetEnabled(_settings.Drawing.Enabled);
    }

    internal void ApplyDrawingSettings(DrawingSettings settings)
    {
        _settings.Drawing = settings.Clone();
        _settingsService.Save(_settings);
        ApplyDrawingToService();
        UpdateDrawingUi();
    }

    internal void UpdateDrawingEnabled(bool enabled)
    {
        if (_settings.Drawing.Enabled == enabled)
        {
            UpdateDrawingUi();
            return;
        }
        _settings.Drawing.Enabled = enabled;
        _settingsService.Save(_settings);
        ApplyDrawingToService();
        UpdateDrawingUi();
    }

    internal void DrawingUndo() => _handDrawing?.Undo();

    internal void DrawingClear() => _handDrawing?.Clear();

    private void BtnDraw_Click(object sender, RoutedEventArgs e)
    {
        UpdateDrawingEnabled(BtnDraw.IsChecked == true);
    }

    private void BtnDrawClear_Click(object sender, RoutedEventArgs e)
    {
        DrawingClear();
        UpdateDrawingUi();
    }

    private void UpdateDrawingUi()
    {
        if (BtnDraw == null) return;
        bool on = _settings.Drawing.Enabled;
        if (BtnDraw.IsChecked != on) BtnDraw.IsChecked = on;
        if (BtnDrawClear != null) BtnDrawClear.IsEnabled = on;
    }
}
