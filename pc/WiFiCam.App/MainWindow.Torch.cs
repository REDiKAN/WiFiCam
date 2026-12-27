using System.Windows;
using WiFiCam.Models;
using WiFiCam.Services;

namespace WiFiCam;

// Фонарик (вспышка телефона): кнопка «Фонарик» в карточке «Камера и зеркало».
// Телефон сообщает в STATUS поля torchAvailable/torch, ПК шлёт CONTROL {"cmd":"set_torch","enabled":...}.
public partial class MainWindow
{
    // Состояние фонаря по данным телефона
    private bool _torchAvailable;
    private bool _torchOn;
    private string? _torchStatusCamera;

    // ------------------------------------------------------------ обработчики UI

    private void BtnTorch_Click(object sender, RoutedEventArgs e)
    {
        if (_initializing) return;

        // ToggleButton уже переключил IsChecked — это и есть желаемое состояние
        bool wantOn = BtnTorch.IsChecked == true;
        if (!_connected || !_torchAvailable || _client == null)
        {
            // Фонарь недоступен — возвращаем кнопку в фактическое состояние
            _torchOn = false;
            UpdateTorchButton();
            return;
        }

        _torchOn = wantOn; // оптимистично, окончательное состояние придёт в STATUS
        Log.Write($"Torch click {(wantOn ? "on" : "off")}");
        _client.SendTorch(wantOn);
    }

    // ------------------------------------------------------------ состояние

    /// <summary>Применяет поля фонаря из очередного STATUS телефона.</summary>
    private void ApplyTorchStatus(StreamStatusDto st)
    {
        if (_closing) return;

        // Смена камеры на телефоне — фонарь сбрасывается (на фронтальной его нет)
        bool cameraChanged = !string.IsNullOrEmpty(st.Camera) && st.Camera != _torchStatusCamera;
        if (!string.IsNullOrEmpty(st.Camera)) _torchStatusCamera = st.Camera;
        if (cameraChanged)
        {
            _torchAvailable = false;
            _torchOn = false;
        }

        // Старый телефон не присылает torchAvailable/torch — тогда кнопка остаётся выключенной
        if (st.TorchAvailable.HasValue)
        {
            _torchAvailable = st.TorchAvailable.Value;
            _torchOn = _torchAvailable && st.Torch == true;
        }
        else
        {
            _torchAvailable = false;
            _torchOn = false;
        }

        UpdateTorchButton();
    }

    /// <summary>Сброс при смене камеры, переподключении и отключении.</summary>
    private void ResetTorchState()
    {
        _torchStatusCamera = null;
        _torchAvailable = false;
        _torchOn = false;
        UpdateTorchButton();
    }

    /// <summary>Кнопка активна только при подключённом телефоне, у которого есть вспышка.</summary>
    private void UpdateTorchButton()
    {
        bool canUse = _connected && _torchAvailable;
        bool showOn = canUse && _torchOn;
        if (BtnTorch.IsChecked != showOn) BtnTorch.IsChecked = showOn;
        if (BtnTorch.IsEnabled != canUse) BtnTorch.IsEnabled = canUse;
    }
}
