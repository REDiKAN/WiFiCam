using System.Windows;
using System.Windows.Controls.Primitives;

namespace WiFiCam;

public partial class MainWindow
{
    private bool _rotUpdating;

    /// <summary>Начальное состояние блока «Поворот и ориентация»: при старте 0°.</summary>
    private void InitRotationUi()
    {
        _pipeline.PhoneRotation = 0;
        _pipeline.UserRotation = 0;
        UpdateRotationUi();
    }

    /// <summary>Применяет пользовательский поворот (0/90/180/270) к следующим кадрам.</summary>
    private void SetUserRotation(int degrees)
    {
        _pipeline.UserRotation = degrees;
        UpdateRotationUi();
    }

    /// <summary>
    /// Синхронизирует пилюли 0°/90°/180°/270° и тумблер «Портретный режим» с состоянием конвейера.
    /// Портретный режим соответствует 90° или 270°.
    /// </summary>
    private void UpdateRotationUi()
    {
        bool prev = _rotUpdating;
        _rotUpdating = true;
        try
        {
            int user = _pipeline.UserRotation;
            BtnRot0.IsChecked = user == 0;
            BtnRot90.IsChecked = user == 90;
            BtnRot180.IsChecked = user == 180;
            BtnRot270.IsChecked = user == 270;
            BtnPortrait.IsChecked = user == 90 || user == 270;
        }
        finally
        {
            _rotUpdating = prev;
        }
    }

    private void BtnRotation_Click(object sender, RoutedEventArgs e)
    {
        if (_rotUpdating) return;
        if (sender is ToggleButton tb && tb.Tag is string tag && int.TryParse(tag, out int deg))
            SetUserRotation(deg);
        else
            UpdateRotationUi();
    }

    private void BtnPortrait_Click(object sender, RoutedEventArgs e)
    {
        if (_rotUpdating) return;
        // Включение портретного режима — 90°, выключение — 0°.
        SetUserRotation(BtnPortrait.IsChecked == true ? 90 : 0);
    }
}
