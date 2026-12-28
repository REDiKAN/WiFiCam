using System.Collections.ObjectModel;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;
using Microsoft.Win32;
using WiFiCam.Models;
using WiFiCam.Services;

namespace WiFiCam;

public partial class MainWindow : Window
{
    private const string VirtualCamClsid = "{8E1B7C4A-6D2F-4A93-B5C8-1F7E9D3A2B64}";
    private const string VirtualCamCategoryInstanceKey =
        @"CLSID\{860BB310-5D01-11d0-BD3B-00A0C911CE86}\Instance\{8E1B7C4A-6D2F-4A93-B5C8-1F7E9D3A2B64}";

    private const int PreviewWidth = 960;
    private const int PreviewHeight = 540;

    private static readonly Brush DotGray = Freeze(new SolidColorBrush(Color.FromRgb(0x8A, 0x94, 0xA6)));
    private static readonly Brush DotYellow = Freeze(new SolidColorBrush(Color.FromRgb(0xF0, 0xB4, 0x3C)));
    private static readonly Brush DotGreen = Freeze(new SolidColorBrush(Color.FromRgb(0x3F, 0xD1, 0x8A)));

    private static Brush Freeze(Brush b)
    {
        b.Freeze();
        return b;
    }

    private readonly SettingsService _settingsService = new();
    private readonly AppSettings _settings;
    private readonly DiscoveryService _discovery = new();
    private readonly VideoPipeline _pipeline = new();
    private readonly ObservableCollection<PhoneDevice> _phones = new();

    private StreamClient? _client;
    private SettingsWindow? _settingsWindow;
    private readonly WriteableBitmap _previewBitmap;
    private readonly DispatcherTimer _timer;
    private bool _initializing = true;

    // Состояние сессии
    private bool _wantConnected;
    private bool _connecting;
    private bool _connected;
    private bool _streaming;
    private string? _targetId;
    private string? _targetName;
    private DateTime _lastAttemptUtc = DateTime.MinValue;
    private string _selectedCamera;
    private string _helloCamera = "";
    private string _activeCamera;
    private string? _lastError;
    private long _lastRenderedFrameId = -1;
    private long _lastHousekeepingTick;
    private bool _noSignalShown = true;
    private bool _closing;

    public MainWindow()
    {
        _settings = _settingsService.Load();
        ThemeManager.Apply(_settings.Theme);
        Loc.SetLanguage(_settings.Language);
        InitializeComponent();
        Loc.ApplyToWindow(this);
        Loc.LanguageChanged += OnLanguageChanged;
        SourceInitialized += (_, _) => ThemeManager.ApplyTitleBar(this);

        _selectedCamera = _settings.DefaultCamera;
        _activeCamera = _selectedCamera;
        _targetId = _settings.LastPhoneId;
        _targetName = _settings.LastPhoneName;
        _wantConnected = !string.IsNullOrWhiteSpace(_targetId);

        Log.Write($"APP START res={_settings.Resolution} defaultCam={_settings.DefaultCamera} last={_targetId} want={_wantConnected}");

        _pipeline.Mirror = _settings.MirrorFor(_selectedCamera);
        _pipeline.SetOverlaySettings(_settings.Overlay);
        _pipeline.SetShutterSettings(_settings.Shutter);
        _pipeline.SetMicrophoneMeter(_micMeter);
        _pipeline.SetSignalgramSettings(_settings.Signalgram);
        _pipeline.SetSignalgramMeter(_overlayMicMeter);
        UpdateMicrophoneMeters();
        _audio.SetMuted(!_settings.AudioEnabled || _settings.MicMuted);
        InitRotationUi();

        _previewBitmap = new WriteableBitmap(PreviewWidth, PreviewHeight, 96, 96, PixelFormats.Bgra32, null);
        PreviewImage.Source = _previewBitmap;
        PhonesList.ItemsSource = _phones;

        VcamWarning.Visibility = IsVirtualCameraRegistered() ? Visibility.Collapsed : Visibility.Visible;

        _discovery.Start();

        _timer = new DispatcherTimer(DispatcherPriority.Render) { Interval = TimeSpan.FromMilliseconds(16) };
        _timer.Tick += Timer_Tick;
        _timer.Start();

        _initializing = false;
        UpdateCameraButtons();
        InitZoom();
        InitStats();
        InitTray();
        InitShutter();
        InitDrawing();
        BtnMirror.IsChecked = _pipeline.Mirror;
        Housekeeping();
        if (_settings.AutoUpdate) _ = CheckUpdatesAsync();
        else SetUpdateState("off");

        Closing += MainWindow_Closing;
    }

    // ------------------------------------------------------------------ таймер

    private void Timer_Tick(object? sender, EventArgs e)
    {
        RenderPreview();

        long now = Environment.TickCount64;
        if (now - _lastHousekeepingTick >= 250)
        {
            _lastHousekeepingTick = now;
            Housekeeping();
        }
    }

    private void RenderPreview()
    {
        long fid = _pipeline.FrameId;
        if (fid == _lastRenderedFrameId) return;
        _lastRenderedFrameId = fid;

        bool drawn;
        _previewBitmap.Lock();
        try
        {
            drawn = _pipeline.DrawPreview(_previewBitmap.BackBuffer, _previewBitmap.BackBufferStride,
                PreviewWidth, PreviewHeight);
            if (!drawn)
            {
                unsafe
                {
                    var span = new Span<byte>((void*)_previewBitmap.BackBuffer,
                        _previewBitmap.BackBufferStride * PreviewHeight);
                    span.Clear();
                }
            }
            _previewBitmap.AddDirtyRect(new Int32Rect(0, 0, PreviewWidth, PreviewHeight));
        }
        finally
        {
            _previewBitmap.Unlock();
        }

        bool showNoSignal = !drawn;
        if (showNoSignal != _noSignalShown)
        {
            _noSignalShown = showNoSignal;
            NoSignalText.Visibility = showNoSignal ? Visibility.Visible : Visibility.Collapsed;
        }
    }

    // ------------------------------------------------------------- обслуживание

    private void Housekeeping()
    {
        if (_closing) return;
        SyncPhones();
        TryAutoConnect();
        RefreshStatus();
        UpdateButtons();
        UpdateStatsUi();
        UpdateRecordingUi();
    }

    private void SyncPhones()
    {
        var snapshot = _discovery.GetSnapshot();

        for (int i = _phones.Count - 1; i >= 0; i--)
        {
            if (!snapshot.Any(s => s.Id == _phones[i].Id))
                _phones.RemoveAt(i);
        }

        foreach (var s in snapshot)
        {
            PhoneDevice? existing = null;
            for (int i = 0; i < _phones.Count; i++)
            {
                if (_phones[i].Id == s.Id)
                {
                    existing = _phones[i];
                    break;
                }
            }
            if (existing == null)
            {
                _phones.Add(s);
            }
            else if (existing.Name != s.Name || existing.Ip != s.Ip || existing.Port != s.Port)
            {
                int idx = _phones.IndexOf(existing);
                _phones[idx] = s;
            }
        }

        PhonesHintText.Text = _phones.Count == 0
            ? Loc.T("Поиск телефонов в сети…")
            : Loc.F("Найдено устройств: {0}", _phones.Count);

        if (_wantConnected)
        {
            var target = _phones.FirstOrDefault(p => p.Id == _targetId);
            if (!ReferenceEquals(PhonesList.SelectedItem, target))
                PhonesList.SelectedItem = target; // может стать null, пока телефон не найден
        }
        else
        {
            var selected = PhonesList.SelectedItem as PhoneDevice;
            if (selected != null)
            {
                var current = _phones.FirstOrDefault(p => p.Id == selected.Id);
                if (current == null)
                    PhonesList.SelectedItem = null;
                else if (!ReferenceEquals(current, selected))
                    PhonesList.SelectedItem = current;
            }
            else if (_targetId != null)
            {
                var target = _phones.FirstOrDefault(p => p.Id == _targetId);
                if (target != null) PhonesList.SelectedItem = target;
            }
            else if (_phones.Count > 0)
            {
                PhonesList.SelectedItem = _phones[0];
            }
        }
    }

    private void TryAutoConnect()
    {
        if (!_wantConnected || _connecting || _connected) return;
        var target = _phones.FirstOrDefault(p => p.Id == _targetId);
        if (target == null) return;
        if ((DateTime.UtcNow - _lastAttemptUtc).TotalMilliseconds < 1200) return;
        StartConnect(target);
    }

    private void StartConnect(PhoneDevice phone)
    {
        CloseClientQuietly();
        ResetTorchState();

        _connecting = true;
        _connected = false;
        _streaming = false;
        _lastError = null;
        ResetFocusExposure();
        _lastAttemptUtc = DateTime.UtcNow;
        _targetId = phone.Id;
        _targetName = phone.Name;
        _activeCamera = _selectedCamera;
        _helloCamera = _selectedCamera;

        var (w, h, fps, bitrate, codec) = GetEffectiveVideoConfig();
        _sessionReducedConfig = _powerMode == PowerMode.Reduced;
        var hello = new HelloConfig(w, h, fps, bitrate, _selectedCamera, codec);
        ResetStreamStats(bitrate, fps);
        _streamingSinceUtc = DateTime.MaxValue;
        bool encrypt = _settings.EncryptStream;
        string streamPassword = _settings.StreamPassword;
        Log.Write($"StartConnect {phone.Name} {phone.Ip}:{phone.Port} hello={w}x{h}@{fps} cam={_selectedCamera} codec={codec} bitrate={bitrate} adaptive={_settings.AdaptiveBitrate} power={_powerMode} encrypt={encrypt}");
        var client = new StreamClient(_pipeline, _audio);
        _client = client;

        client.PhoneStatus += st => Dispatcher.InvokeAsync(() => OnPhoneStatus(client, st));
        client.ErrorReceived += msg => Dispatcher.InvokeAsync(() => OnClientError(client, msg));
        client.Closed += reason => Dispatcher.InvokeAsync(() => OnClientClosed(client, reason));

        _pipeline.DropVideo = _powerMode == PowerMode.Paused;
        _pipeline.Clear();
        _lastRenderedFrameId = -1;
        RefreshStatus();
        UpdateButtons();

        string host = phone.Ip;
        int port = phone.Port;
        Task.Run(() =>
        {
            try
            {
                client.Connect(host, port, hello, encrypt, streamPassword);
                Dispatcher.InvokeAsync(() => OnConnectResult(client, null));
            }
            catch (Exception ex)
            {
                if (ex is AggregateException ae && ae.InnerException != null) ex = ae.InnerException;
                string msg = ex.Message;
                Dispatcher.InvokeAsync(() => OnConnectResult(client, msg));
            }
        });
    }

    private void OnConnectResult(StreamClient client, string? error)
    {
        if (!ReferenceEquals(client, _client)) return;
        _connecting = false;

        if (error != null)
        {
            Log.Write($"Connect FAILED: {error}");
            _lastError = error;
            _client = null;
            _connected = false;
            _streaming = false;
            // При ошибке пароля/шифрования не долбим телефон каждую секунду — выдерживаем паузу.
            if (error.Contains("пароль", StringComparison.OrdinalIgnoreCase) ||
                error.Contains("шифрован", StringComparison.OrdinalIgnoreCase))
                _lastAttemptUtc = DateTime.UtcNow.AddSeconds(4);
            ResetFocusExposure();
            client.Stop();
            _pipeline.Clear();
            _lastRenderedFrameId = -1;
            RefreshStatus();
            UpdateButtons();
            return;
        }

        Log.Write($"Connect OK encrypted={client.Encrypted}");
        _connected = true;
        _lastError = null;
        _settings.LastPhoneId = _targetId;
        _settings.LastPhoneName = _targetName;
        _settingsService.Save(_settings);

        if (_helloCamera != _selectedCamera)
            client.SendCamera(_selectedCamera);

        ApplyAudioSettingsToClient(client);
        if (_powerMode == PowerMode.Paused) client.SendPaused(true);

        RefreshStatus();
        UpdateButtons();
    }

    private void OnPhoneStatus(StreamClient client, StreamStatusDto st)
    {
        if (!ReferenceEquals(client, _client)) return;
        Log.Write($"PhoneStatus state={st.State} cam={st.Camera} {st.Width}x{st.Height} rot={st.Rotation} err={st.Error}");
        _connecting = false;
        _connected = true;

        if (!string.IsNullOrEmpty(st.Camera)) _activeCamera = st.Camera!;
        if (!string.IsNullOrEmpty(st.Error)) _lastError = st.Error;
        if (st.Rotation == 0 || st.Rotation == 180) _pipeline.PhoneRotation = st.Rotation;

        if (st.State == "streaming")
        {
            if (!_streaming) _streamingSinceUtc = DateTime.UtcNow;
            _streaming = true;
            _lastError = null;
            _pausedByPhone = false;
        }
        else if (st.State == "starting")
        {
            _streaming = false;
            _pausedByPhone = false;
        }
        else if (st.State == "paused")
        {
            _streaming = false;
            _pausedByPhone = true;
            _lastError = null;
        }
        else if (st.State == "error")
        {
            _streaming = false;
        }

        ApplyTorchStatus(st);
        ApplyFocusExposureStatus(st);
        OnZoomStatus(st);
        StorePhonePowerStatus(st);
        EvaluatePowerPolicy();
        RefreshStatus();
    }

    private void OnClientError(StreamClient client, string message)
    {
        if (!ReferenceEquals(client, _client)) return;
        Log.Write($"ClientError: {message}");
        _lastError = message;
        RefreshStatus();
    }

    private void OnClientClosed(StreamClient client, string reason)
    {
        if (!ReferenceEquals(client, _client)) return;
        Log.Write($"ClientClosed: {reason} wasConnected={_connected} want={_wantConnected}");
        _client = null;
        _connecting = false;
        bool wasConnected = _connected;
        _connected = false;
        _streaming = false;
        _pausedByPhone = false;
        _sessionReducedConfig = false;
        ClearPhoneStatusInfo();
        ResetFocusExposure();
        _lastAttemptUtc = DateTime.UtcNow;
        if (wasConnected || _lastError == null) _lastError = reason;

        _pipeline.Clear();
        _lastRenderedFrameId = -1;
        client.Stop();
        ResetTorchState();
        StopRecordingQuietly();

        RefreshStatus();
        UpdateButtons();
    }

    private void CloseClientQuietly()
    {
        var c = _client;
        _client = null;
        if (c != null)
        {
            try { c.Stop(); } catch { }
        }
    }

    private void ReconnectNow()
    {
        Log.Write($"ReconnectNow selectedCam={_selectedCamera} res={_settings.Resolution}");
        CloseClientQuietly();
        _connecting = false;
        _connected = false;
        _streaming = false;
        _lastError = null;
        ResetFocusExposure();
        _lastAttemptUtc = DateTime.MinValue;
        _pipeline.Clear();
        _lastRenderedFrameId = -1;
        Housekeeping();
    }

    // -------------------------------------------------------------- отображение

    private void RefreshStatus()
    {
        if (_closing) return;

        string overlay;
        string detail;
        Brush dot;
        bool noticeInDetail = false;

        if (_wantConnected)
        {
            bool targetPresent = _phones.Any(p => p.Id == _targetId);
            string name = string.IsNullOrWhiteSpace(_targetName) ? Loc.T("телефон") : _targetName!;

            if (_connecting)
            {
                overlay = Loc.T("Подключение…");
                dot = DotYellow;
                detail = Loc.F("Подключение к «{0}»…", name);
            }
            else if (_connected && (_powerMode == PowerMode.Paused || _pausedByPhone))
            {
                overlay = Loc.T("Пауза (экономия батареи)");
                dot = DotYellow;
                detail = string.IsNullOrEmpty(_powerNotice)
                    ? Loc.T("Трансляция приостановлена настройками экономии батареи.")
                    : Loc.F("{0} — трансляция приостановлена.", _powerNotice);
                noticeInDetail = true;
            }
            else if (_connected && _streaming)
            {
                overlay = Loc.T("Трансляция");
                dot = DotGreen;
                string cam = _activeCamera == "back" ? Loc.T("основная") : Loc.T("фронтальная");
                detail = Loc.F("Камера: {0} · {1}×{2} · {3} к/с", cam, _pipeline.Width, _pipeline.Height, _pipeline.Fps);
                if (_powerMode == PowerMode.Reduced) detail += Loc.T(" · экономия батареи");
                if (_client?.Encrypted == true) detail += Loc.T(" · защищено (AES-256-GCM)");
            }
            else if (_connected)
            {
                overlay = Loc.T("Подключено");
                dot = DotYellow;
                detail = string.IsNullOrEmpty(_lastError)
                    ? Loc.T("Ожидание видеопотока…")
                    : Loc.F("Ошибка камеры на телефоне: {0}", _lastError);
                if (_client?.Encrypted == true) detail += Loc.T(" · защищено (AES-256-GCM)");
            }
            else if (targetPresent)
            {
                overlay = Loc.T("Переподключение…");
                dot = DotYellow;
                detail = string.IsNullOrEmpty(_lastError)
                    ? Loc.T("Повторное подключение…")
                    : Loc.F("{0}. Повторное подключение…", _lastError);
            }
            else
            {
                overlay = Loc.T("Ожидание телефона");
                dot = DotYellow;
                detail = Loc.F("Телефон «{0}» не найден в сети. Запустите приложение WiFiCam на телефоне (тот же Wi-Fi).", name);
            }
        }
        else
        {
            overlay = Loc.T("Отключено");
            dot = DotGray;
            detail = _phones.Count == 0
                ? Loc.T("Запустите приложение WiFiCam на телефоне в той же Wi-Fi сети — телефон появится в списке.")
                : Loc.T("Выберите телефон из списка и нажмите «Подключиться».");
        }

        if (!noticeInDetail && !string.IsNullOrEmpty(_powerNotice))
            detail = detail.TrimEnd('.') + " · ⚠ " + _powerNotice;

        if (StatusOverlayText.Text != overlay) StatusOverlayText.Text = overlay;
        if (StatusDetailText.Text != detail) StatusDetailText.Text = detail;
        if (!ReferenceEquals(StatusDot.Fill, dot)) StatusDot.Fill = dot;

        string info = _connected && _pipeline.HasFrame
            ? Loc.F("{0}×{1} · {2} к/с", _pipeline.Width, _pipeline.Height, _pipeline.Fps)
            : "—";
        if (StreamInfoText.Text != info) StreamInfoText.Text = info;

        UpdateZoomUi();
    }

    private void OnLanguageChanged()
    {
        Dispatcher.Invoke(() =>
        {
            Loc.ApplyToWindow(this);
            RebuildTrayMenu();
            RefreshStatus();
            UpdateButtons();
            UpdateStatsUi();
            UpdateRecordingUi();
            UpdateShutterUi();
            UpdateDrawingUi();
            RefreshUpdateStatusText();
            if (!_exposureSupported)
            {
                try { SetExposureUnsupported(); } catch { }
            }
        });
    }

    private void UpdateButtons()
    {
        string content = _wantConnected ? Loc.T("Отключиться") : Loc.T("Подключиться");
        if (!Equals(ConnectBtn.Content, content)) ConnectBtn.Content = content;
        bool canClick = _wantConnected || PhonesList.SelectedItem is PhoneDevice;
        if (ConnectBtn.IsEnabled != canClick) ConnectBtn.IsEnabled = canClick;
        if (PhonesList.IsEnabled == _wantConnected) PhonesList.IsEnabled = !_wantConnected;
        bool hasFrame = _pipeline.HasFrame;
        if (BtnSnapshot.IsEnabled != hasFrame) BtnSnapshot.IsEnabled = hasFrame;
        UpdateTorchButton();
        UpdateFocusExposureButtons();
    }

    private void UpdateCameraButtons()
    {
        BtnBack.IsChecked = _selectedCamera == "back";
        BtnFront.IsChecked = _selectedCamera == "front";
    }

    // ------------------------------------------------- настройки (окно «Настройки…»)

    /// <summary>Общие настройки приложения (доступны окну настроек).</summary>
    internal AppSettings Settings => _settings;

    /// <summary>Видеоконвейер (для живого предпросмотра в окне настроек).</summary>
    internal VideoPipeline Pipeline => _pipeline;

    private void BtnOpenSettings_Click(object sender, RoutedEventArgs e) => OpenSettingsWindow();

    internal void OpenSettingsWindow()
    {
        if (_settingsWindow != null)
        {
            _settingsWindow.Activate();
            return;
        }
        var w = new SettingsWindow(this) { Owner = this };
        _settingsWindow = w;
        w.Closed += (_, _) =>
        {
            if (ReferenceEquals(_settingsWindow, w)) _settingsWindow = null;
        };
        w.Show();
    }

    internal void UpdateResolutionSetting(string resolution)
    {
        Log.Write($"SetResolution {resolution} (was {_settings.Resolution}) want={_wantConnected} cam={_selectedCamera}");
        if (_settings.Resolution != resolution)
        {
            _settings.Resolution = resolution;
            _settingsService.Save(_settings);
            if (_wantConnected) ReconnectNow();
        }
    }

    internal void UpdateCodecSetting(string codec)
    {
        Log.Write($"SetCodec {codec} (was {_settings.Codec}) want={_wantConnected}");
        if (_settings.Codec != codec)
        {
            _settings.Codec = codec;
            _settingsService.Save(_settings);
            if (_wantConnected) ReconnectNow();
        }
    }

    internal void UpdateDefaultCameraSetting(string camera)
    {
        if (_settings.DefaultCamera != camera)
        {
            _settings.DefaultCamera = camera;
            _settingsService.Save(_settings);
        }
    }

    internal void UpdateMirrorDefaults(bool front, bool back)
    {
        _settings.MirrorFront = front;
        _settings.MirrorBack = back;
        _settingsService.Save(_settings);

        // сразу применяем к текущей камере
        _pipeline.Mirror = _settings.MirrorFor(_selectedCamera);
        BtnMirror.IsChecked = _pipeline.Mirror;
    }

    internal void UpdateAdaptiveSetting(bool enabled)
    {
        _settings.AdaptiveBitrate = enabled;
        _settingsService.Save(_settings);
        if (enabled)
        {
            _adaptiveTargetBitrate = _configuredBitrate;
            _adaptiveLowStreak = 0;
            _adaptiveHighStreak = 0;
            _adaptiveLastChangeUtc = DateTime.MinValue;
        }
    }

    internal void UpdateMinimizeToTray(bool enabled)
    {
        _settings.MinimizeToTray = enabled;
        _settingsService.Save(_settings);
    }

    internal void UpdateAutoStart(bool enabled)
    {
        _settings.StartWithWindows = enabled;
        _settingsService.Save(_settings);
        AutoStartService.Apply(enabled);
    }

    internal void ApplyOverlaySettings(OverlaySettings overlay)
    {
        _settings.Overlay = overlay.Clone();
        _settingsService.Save(_settings);
        _pipeline.SetOverlaySettings(_settings.Overlay);
    }

    private static bool IsVirtualCameraRegistered()
    {
        try
        {
            using var inst = Registry.ClassesRoot.OpenSubKey(VirtualCamCategoryInstanceKey);
            if (inst == null) return false;
            using var inproc = Registry.ClassesRoot.OpenSubKey($@"CLSID\{VirtualCamClsid}\InprocServer32");
            return inproc != null;
        }
        catch
        {
            return false;
        }
    }

    // ------------------------------------------------------------ обработчики UI

    private void PhonesList_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_initializing || _wantConnected) return;
        if (PhonesList.SelectedItem is PhoneDevice p)
        {
            _targetId = p.Id;
            _targetName = p.Name;
            RefreshStatus();
            UpdateButtons();
        }
    }

    private void ConnectBtn_Click(object sender, RoutedEventArgs e)
    {
        Log.Write($"ConnectBtn want={_wantConnected} selected={(PhonesList.SelectedItem as PhoneDevice)?.Name}");
        if (_wantConnected)
        {
            _wantConnected = false;
            CloseClientQuietly();
            _connecting = false;
            _connected = false;
            _streaming = false;
            _lastError = null;
            ResetPowerState();
            ResetFocusExposure();
            StopRecordingQuietly();
            _pipeline.Clear();
            _lastRenderedFrameId = -1;
            Housekeeping();
            return;
        }

        if (PhonesList.SelectedItem is PhoneDevice p)
        {
            ResetPowerState();
            _targetId = p.Id;
            _targetName = p.Name;
            _wantConnected = true;
            _lastError = null;
            _lastAttemptUtc = DateTime.MinValue;
            _settings.LastPhoneId = p.Id;
            _settings.LastPhoneName = p.Name;
            _settingsService.Save(_settings);
            Housekeeping();
        }
    }

    private void BtnBack_Click(object sender, RoutedEventArgs e) => SelectCamera("back");
    private void BtnFront_Click(object sender, RoutedEventArgs e) => SelectCamera("front");

    private void SelectCamera(string camera)
    {
        Log.Write($"SelectCamera {camera} (was {_selectedCamera}) connected={_connected}");
        if (_selectedCamera == camera)
        {
            UpdateCameraButtons();
            return;
        }

        _selectedCamera = camera;
        _activeCamera = camera;
        ResetFocusExposure();
        _pipeline.Mirror = _settings.MirrorFor(camera);
        BtnMirror.IsChecked = _pipeline.Mirror;
        UpdateCameraButtons();
        ResetTorchState(); // при смене камеры фонарь на телефоне гаснет

        if (_client != null && _connected)
        {
            _streaming = false;
            _client.SendCamera(camera);
        }

        RefreshStatus();
    }

    private void BtnMirror_Click(object sender, RoutedEventArgs e)
    {
        _pipeline.Mirror = BtnMirror.IsChecked == true;
    }

    private void MainWindow_Closing(object? sender, System.ComponentModel.CancelEventArgs e)
    {
        // Закрытие окна при включённой настройке — сворачиваем в трей (приложение продолжает работать).
        if (!_exiting && _settings.MinimizeToTray)
        {
            e.Cancel = true;
            HideToTray();
            return;
        }

        Log.Write("APP CLOSING");
        _closing = true;
        try { _timer.Stop(); } catch { }
        try { _discovery.Dispose(); } catch { }
        CloseClientQuietly();
        StopRecordingQuietly();
        try { _recorder.Dispose(); } catch { }
        UninitShutter();
        try { _handDrawing?.Dispose(); } catch { }
        _handDrawing = null;
        try { _pipeline.Dispose(); } catch { }
        try { _micMeter.Dispose(); } catch { }
        try { _overlayMicMeter.Dispose(); } catch { }
        try { _audio.Dispose(); } catch { }
        UninitTray();
    }
}
