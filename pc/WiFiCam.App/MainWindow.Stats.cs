using System.Globalization;
using System.Windows;
using WiFiCam.Services;

namespace WiFiCam;

// Статистика потока (FPS / битрейт / задержка / потери) и адаптивный битрейт под Wi-Fi.
public partial class MainWindow
{
    private const int MinAdaptiveBitrate = 800_000; // нижний предел авто-снижения (бит/с)

    private long _statLastBytes;
    private long _statLastSampleTick;
    private long _statLastAdaptTick;
    private int _configuredBitrate;
    private int _expectedFps;
    private int _adaptiveTargetBitrate;
    private int _adaptiveLowStreak;
    private int _adaptiveHighStreak;
    private DateTime _adaptiveLastChangeUtc = DateTime.MinValue;
    private double _statBitrateMbps;
    private DateTime _streamingSinceUtc = DateTime.MaxValue;

    private void InitStats()
    {
        _statLastSampleTick = Environment.TickCount64;
        _statLastAdaptTick = Environment.TickCount64;
    }

    /// <summary>Сброс статистики и целевого битрейта при новом подключении.</summary>
    private void ResetStreamStats(int configuredBitrate, int expectedFps)
    {
        _configuredBitrate = configuredBitrate;
        _expectedFps = expectedFps;
        _adaptiveTargetBitrate = configuredBitrate;
        _adaptiveLowStreak = 0;
        _adaptiveHighStreak = 0;
        _adaptiveLastChangeUtc = DateTime.MinValue;
        _statLastBytes = 0;
        _statBitrateMbps = 0;
        _statLastSampleTick = Environment.TickCount64;
        _statLastAdaptTick = Environment.TickCount64;
    }

    private void AdaptiveCheck_Click(object sender, RoutedEventArgs e)
    {
        _settings.AdaptiveBitrate = AdaptiveCheck.IsChecked == true;
        _settingsService.Save(_settings);
        // При включении адаптации возвращаемся к базовому битрейту.
        if (_settings.AdaptiveBitrate)
        {
            _adaptiveTargetBitrate = _configuredBitrate;
            _adaptiveLowStreak = 0;
            _adaptiveHighStreak = 0;
            _adaptiveLastChangeUtc = DateTime.MinValue;
        }
    }

    /// <summary>Вызывается из Housekeeping (~каждые 250 мс): панель статистики + адаптация битрейта.</summary>
    private void UpdateStatsUi()
    {
        if (_closing) return;
        var client = _client;
        bool active = client != null && _connected;

        if (!active)
        {
            const string idle = "Статистика появится при подключении";
            if (StatsText.Text != idle) StatsText.Text = idle;
            _statLastBytes = client?.VideoBytes ?? 0;
            _statBitrateMbps = 0;
            _statLastSampleTick = Environment.TickCount64;
            _statLastAdaptTick = Environment.TickCount64;
            return;
        }

        long now = Environment.TickCount64;
        long bytes = client!.VideoBytes;
        long dt = now - _statLastSampleTick;
        if (dt >= 500)
        {
            long db = Math.Max(0, bytes - _statLastBytes);
            double mbps = db * 8.0 / (dt / 1000.0) / 1_000_000.0;
            _statBitrateMbps = _statBitrateMbps <= 0 ? mbps : _statBitrateMbps * 0.5 + mbps * 0.5;
            _statLastBytes = bytes;
            _statLastSampleTick = now;
        }

        int fps = _pipeline.Fps;
        double latencyMs = client.ProcessMs;
        int expected = Math.Max(1, _expectedFps);

        // Потери кадров: доля недополученных кадров относительно запрошенного FPS (допуск 1.5 к/с на округление).
        double loss = _streaming
            ? Math.Clamp((expected - fps - 1.5) / expected * 100.0, 0, 100)
            : 0;

        string codecName = _pipeline.Codec == "hevc" ? "H.265" : "H.264";
        string targetMbps = (_adaptiveTargetBitrate / 1_000_000.0).ToString("0.0", CultureInfo.InvariantCulture);
        string stats =
            $"FPS: {fps}  ·  Битрейт: {_statBitrateMbps.ToString("0.0", CultureInfo.InvariantCulture)} Мбит/с  ·  " +
            $"Задержка: {latencyMs.ToString("0", CultureInfo.InvariantCulture)} мс  ·  " +
            $"Потери: {loss.ToString("0", CultureInfo.InvariantCulture)}%  ·  " +
            $"Цель: {targetMbps} Мбит/с ({codecName})";
        if (StatsText.Text != stats) StatsText.Text = stats;

        // --- адаптивный битрейт: раз в секунду, пока идёт трансляция ---
        if (!_settings.AdaptiveBitrate)
        {
            _adaptiveLowStreak = 0;
            _adaptiveHighStreak = 0;
            _statLastAdaptTick = now;
            return;
        }
        if (_streaming && now - _statLastAdaptTick >= 1000)
        {
            _statLastAdaptTick = now;
            RunAdaptiveBitrate(fps, expected);
        }
    }

    private void RunAdaptiveBitrate(int fps, int expectedFps)
    {
        var client = _client;
        if (client == null || _configuredBitrate <= 0) return;
        if ((DateTime.UtcNow - _streamingSinceUtc).TotalSeconds < 3) return; // даём потоку прогреться

        if (_adaptiveTargetBitrate <= 0) _adaptiveTargetBitrate = _configuredBitrate;

        // Просадка частоты кадров относительно запрошенной — Wi-Fi не справляется с текущим битрейтом.
        bool low = fps < expectedFps * 0.82;
        var nowUtc = DateTime.UtcNow;

        if (low)
        {
            _adaptiveLowStreak++;
            _adaptiveHighStreak = 0;
        }
        else
        {
            _adaptiveLowStreak = 0;
            if (fps >= expectedFps * 0.93) _adaptiveHighStreak++;
            else _adaptiveHighStreak = 0;
        }

        if (_adaptiveLowStreak >= 2 &&
            _adaptiveTargetBitrate > MinAdaptiveBitrate &&
            (nowUtc - _adaptiveLastChangeUtc).TotalSeconds >= 3)
        {
            int next = Math.Max(MinAdaptiveBitrate, (int)(_adaptiveTargetBitrate * 0.7));
            if (next < _adaptiveTargetBitrate)
            {
                _adaptiveTargetBitrate = next;
                _adaptiveLowStreak = 0;
                _adaptiveHighStreak = 0;
                _adaptiveLastChangeUtc = nowUtc;
                client.SendBitrate(next);
                Log.Write($"Adaptive bitrate DOWN -> {next} bps (fps={fps}/{expectedFps})");
            }
        }
        else if (_adaptiveHighStreak >= 5 &&
                 _adaptiveTargetBitrate < _configuredBitrate &&
                 (nowUtc - _adaptiveLastChangeUtc).TotalSeconds >= 4)
        {
            int next = Math.Min(_configuredBitrate, (int)(_adaptiveTargetBitrate * 1.25));
            if (next > _adaptiveTargetBitrate)
            {
                _adaptiveTargetBitrate = next;
                _adaptiveHighStreak = 0;
                _adaptiveLowStreak = 0;
                _adaptiveLastChangeUtc = nowUtc;
                client.SendBitrate(next);
                Log.Write($"Adaptive bitrate UP -> {next} bps (fps={fps}/{expectedFps})");
            }
        }
    }
}
