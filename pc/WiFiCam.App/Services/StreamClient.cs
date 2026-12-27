using System.Buffers.Binary;
using System.Diagnostics;
using System.IO;
using System.Net.Sockets;
using System.Text.Json;
using WiFiCam.Models;

namespace WiFiCam.Services;

/// <summary>TCP-соединение с телефоном: HELLO/управление → телефону, видео/статусы ← от телефона.</summary>
public sealed class StreamClient : IDisposable
{
    public const byte MsgHello = 0x01;
    public const byte MsgControl = 0x02;
    public const byte MsgStatus = 0x03;
    public const byte MsgVideo = 0x10;
    public const byte MsgConfig = 0x11;
    public const byte MsgAudio = 0x12;
    public const byte MsgAudioConfig = 0x13;
    public const byte MsgError = 0x7F;

    private static readonly JsonSerializerOptions JsonOpts = new() { PropertyNameCaseInsensitive = true };

    // HELLO уходит в camelCase: {"width":...,"height":...,"fps":...,"bitrate":...,"camera":"front"} — как в протоколе.
    private static readonly JsonSerializerOptions HelloJsonOpts = new() { PropertyNamingPolicy = JsonNamingPolicy.CamelCase };

    private readonly VideoPipeline _pipeline;
    private readonly AudioPipeline? _audio;
    private readonly object _sendLock = new();

    private TcpClient? _tcp;
    private NetworkStream? _stream;
    private Thread? _thread;
    private volatile bool _running;
    private volatile bool _stopRequested;

    // Статистика входящего потока (обновляется в потоке чтения, читается из UI).
    private long _videoBytes;
    private long _videoPackets;
    private long _decodeUs; // EWMA времени декодирования/обработки кадра, мкс

    public long VideoBytes => Interlocked.Read(ref _videoBytes);
    public long VideoPackets => Interlocked.Read(ref _videoPackets);
    public double ProcessMs => Volatile.Read(ref _decodeUs) / 1000.0;

    public event Action<StreamStatusDto>? PhoneStatus;
    public event Action<string>? ErrorReceived;
    public event Action<string>? Closed;

    public StreamClient(VideoPipeline pipeline, AudioPipeline? audio = null)
    {
        _pipeline = pipeline;
        _audio = audio;
    }

    public bool IsRunning => _running;

    /// <summary>Устанавливает соединение (блокирующий вызов, таймаут 4 с) и шлёт HELLO.</summary>
    public void Connect(string host, int port, HelloConfig hello)
    {
        var tcp = new TcpClient { NoDelay = true, ReceiveBufferSize = 1 << 20 };
        try
        {
            var task = tcp.ConnectAsync(host, port);
            if (!task.Wait(4000))
                throw new TimeoutException("телефон не отвечает");
            if (!tcp.Connected)
                throw new SocketException((int)SocketError.NotConnected);

            _tcp = tcp;
            _stream = tcp.GetStream();
            Interlocked.Exchange(ref _videoBytes, 0);
            Interlocked.Exchange(ref _videoPackets, 0);
            Interlocked.Exchange(ref _decodeUs, 0);
            SendFrame(MsgHello, JsonSerializer.SerializeToUtf8Bytes(hello, HelloJsonOpts));

            _running = true;
            _thread = new Thread(ReadLoop) { IsBackground = true, Name = "WiFiCamStream" };
            _thread.Start();
        }
        catch
        {
            try { tcp.Close(); } catch { }
            _tcp = null;
            _stream = null;
            throw;
        }
    }

    /// <summary>Команда телефону: переключить камеру ("front"/"back").</summary>
    public void SendCamera(string camera)
    {
        if (!_running) return;
        try
        {
            SendFrame(MsgControl, JsonSerializer.SerializeToUtf8Bytes(new { cmd = "set_camera", camera }));
        }
        catch (Exception ex)
        {
            Closed?.Invoke("Ошибка отправки команды: " + ex.Message);
        }
    }

    /// <summary>Команда телефону: включить/выключить фонарик (вспышку).</summary>
    public void SendTorch(bool enabled)
    {
        if (!_running) return;
        try
        {
            SendFrame(MsgControl, JsonSerializer.SerializeToUtf8Bytes(new { cmd = "set_torch", enabled }));
        }
        catch (Exception ex)
        {
            Closed?.Invoke("Ошибка отправки команды: " + ex.Message);
        }
    }

    /// <summary>Команда телефону: зум относительно основного объектива 1× (0.5 — ультраширик, 2/3 — телевик или цифровой кроп).</summary>
    public void SendZoom(double zoom)
    {
        if (!_running) return;
        try
        {
            if (!double.IsFinite(zoom)) return;
            SendFrame(MsgControl, JsonSerializer.SerializeToUtf8Bytes(new { cmd = "set_zoom", zoom = Math.Round(zoom, 3) }));
        }
        catch (Exception ex)
        {
            Closed?.Invoke("Ошибка отправки команды: " + ex.Message);
        }
    }

    /// <summary>Тап-фокус/замер экспозиции: x,y — нормированные (0..1) координаты сырого кадра телефона.</summary>
    public void SendFocusAt(double x, double y)
    {
        if (!_running) return;
        try
        {
            if (!double.IsFinite(x) || !double.IsFinite(y)) return;
            SendFrame(MsgControl, JsonSerializer.SerializeToUtf8Bytes(new { cmd = "focus_at", x, y }));
        }
        catch (Exception ex)
        {
            Closed?.Invoke("Ошибка отправки команды: " + ex.Message);
        }
    }

    /// <summary>Сброс области фокуса/замера на весь кадр (авто-режим).</summary>
    public void SendResetFocus()
    {
        if (!_running) return;
        try
        {
            SendFrame(MsgControl, JsonSerializer.SerializeToUtf8Bytes(new { cmd = "reset_focus" }));
        }
        catch (Exception ex)
        {
            Closed?.Invoke("Ошибка отправки команды: " + ex.Message);
        }
    }

    /// <summary>Компенсация экспозиции в EV.</summary>
    public void SendExposure(double ev)
    {
        if (!_running) return;
        try
        {
            if (!double.IsFinite(ev)) return;
            SendFrame(MsgControl, JsonSerializer.SerializeToUtf8Bytes(new { cmd = "set_exposure", ev }));
        }
        catch (Exception ex)
        {
            Closed?.Invoke("Ошибка отправки команды: " + ex.Message);
        }
    }

    /// <summary>Адаптивный битрейт: новая целевая скорость видео (бит/с) для кодировщика телефона.</summary>
    public void SendBitrate(int bitrate)
    {
        if (!_running) return;
        try
        {
            SendFrame(MsgControl, JsonSerializer.SerializeToUtf8Bytes(new { cmd = "set_bitrate", bitrate }));
        }
        catch (Exception ex)
        {
            Closed?.Invoke("Ошибка отправки команды: " + ex.Message);
        }
    }

    /// <summary>Экономия батареи: приостановить/возобновить трансляцию на телефоне (камера и микрофон выключаются).</summary>
    public void SendPaused(bool paused)
    {
        if (!_running) return;
        try
        {
            SendFrame(MsgControl, JsonSerializer.SerializeToUtf8Bytes(new { cmd = "set_paused", paused }));
        }
        catch (Exception ex)
        {
            Closed?.Invoke("Ошибка отправки команды: " + ex.Message);
        }
    }

    /// <summary>Звук: включить/выключить передачу с микрофона телефона; source — "mic" или "mic_system".</summary>
    public void SendAudio(bool enabled, string source)
    {
        if (!_running) return;
        try
        {
            string src = source == "mic_system" ? "mic_system" : "mic";
            SendFrame(MsgControl, JsonSerializer.SerializeToUtf8Bytes(new { cmd = "set_audio", enabled, source = src }));
        }
        catch (Exception ex)
        {
            Closed?.Invoke("Ошибка отправки команды: " + ex.Message);
        }
    }

    private void SendFrame(byte type, byte[] payload)
    {
        lock (_sendLock)
        {
            var stream = _stream ?? throw new InvalidOperationException("Нет соединения");
            Span<byte> hdr = stackalloc byte[5];
            hdr[0] = type;
            BinaryPrimitives.WriteInt32LittleEndian(hdr.Slice(1, 4), payload.Length);
            stream.Write(hdr);
            stream.Write(payload, 0, payload.Length);
            stream.Flush();
        }
    }

    private void ReadLoop()
    {
        string reason = "Соединение закрыто";
        try
        {
            var stream = _stream ?? throw new InvalidOperationException("Нет потока");
            var hdr = new byte[5];
            while (_running)
            {
                stream.ReadExactly(hdr, 0, 5);
                byte type = hdr[0];
                int len = BinaryPrimitives.ReadInt32LittleEndian(hdr.AsSpan(1, 4));
                if (len < 0 || len > 16 * 1024 * 1024)
                    throw new InvalidDataException("Некорректный размер пакета");

                var payload = new byte[len];
                stream.ReadExactly(payload, 0, len);

                switch (type)
                {
                    case MsgVideo:
                        if (len >= 9)
                        {
                            bool key = (payload[0] & 1) != 0;
                            long t0 = Stopwatch.GetTimestamp();
                            _pipeline.OnVideoPacket(key, payload, 9, len - 9);
                            double ms = (Stopwatch.GetTimestamp() - t0) * 1000.0 / Stopwatch.Frequency;
                            long prevUs = Interlocked.Read(ref _decodeUs);
                            Interlocked.Exchange(ref _decodeUs, (long)(prevUs * 0.85 + ms * 1000.0 * 0.15));
                            Interlocked.Add(ref _videoBytes, len);
                            Interlocked.Increment(ref _videoPackets);
                        }
                        break;

                    case MsgConfig:
                        _pipeline.OnCodecConfig(payload);
                        break;

                    case MsgAudioConfig:
                        _audio?.OnAudioConfig(payload, len);
                        break;

                    case MsgAudio:
                        if (len >= 9) _audio?.OnAudioPacket(payload, len);
                        break;

                    case MsgStatus:
                        try
                        {
                            var st = JsonSerializer.Deserialize<StreamStatusDto>(payload, JsonOpts);
                            if (st != null) PhoneStatus?.Invoke(st);
                        }
                        catch
                        {
                            // некорректный JSON статуса игнорируем
                        }
                        break;

                    case MsgError:
                        string msg = "Ошибка на телефоне";
                        try
                        {
                            using var doc = JsonDocument.Parse(payload);
                            if (doc.RootElement.TryGetProperty("error", out var e))
                                msg = e.GetString() ?? msg;
                        }
                        catch { }
                        ErrorReceived?.Invoke(msg);
                        break;
                }
            }
        }
        catch (EndOfStreamException)
        {
            reason = "Телефон закрыл соединение";
        }
        catch (IOException ex)
        {
            reason = "Обрыв связи: " + ex.Message;
        }
        catch (SocketException ex)
        {
            reason = "Обрыв связи: " + ex.Message;
        }
        catch (ObjectDisposedException)
        {
            reason = _stopRequested ? "Отключено" : "Соединение закрыто";
        }
        catch (Exception ex)
        {
            reason = ex.Message;
        }
        finally
        {
            _running = false;
            if (!_stopRequested)
                Closed?.Invoke(reason);
        }
    }

    /// <summary>Останавливает клиент и закрывает соединение. Событие Closed при этом не возникает.</summary>
    public void Stop()
    {
        _stopRequested = true;
        _running = false;
        try { _stream?.Close(); } catch { }
        try { _tcp?.Close(); } catch { }

        var t = _thread;
        if (t != null && t != Thread.CurrentThread)
        {
            try { t.Join(1500); } catch { }
        }
        _thread = null;

        try { _stream?.Dispose(); } catch { }
        try { _tcp?.Dispose(); } catch { }
        _stream = null;
        _tcp = null;

        _audio?.OnStreamStopped();
    }

    public void Dispose() => Stop();
}
