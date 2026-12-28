using System.Buffers.Binary;
using System.Diagnostics;
using System.IO;
using System.Net.Sockets;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using WiFiCam.Models;

namespace WiFiCam.Services;

/// <summary>TCP-соединение с телефоном: HELLO/управление → телефону, видео/статусы ← от телефона.</summary>
public sealed class StreamClient : IDisposable
{
    public const byte MsgHello = 0x01;
    public const byte MsgControl = 0x02;
    public const byte MsgStatus = 0x03;
    public const byte MsgAuthInit = 0x04;
    public const byte MsgAuthChallenge = 0x05;
    public const byte MsgAuthFinish = 0x06;
    public const byte MsgVideo = 0x10;
    public const byte MsgConfig = 0x11;
    public const byte MsgAudio = 0x12;
    public const byte MsgAudioConfig = 0x13;
    public const byte MsgError = 0x7F;

    private static readonly JsonSerializerOptions JsonOpts = new() { PropertyNameCaseInsensitive = true };

    // HELLO уходит в camelCase: {"width":...,"height":...,"fps":...,"bitrate":...,"camera":"front"} — как в протоколе.
    private static readonly JsonSerializerOptions HelloJsonOpts = new() { PropertyNamingPolicy = JsonNamingPolicy.CamelCase };

    private const int Pbkdf2Iterations = 150_000; // должно совпадать с Android (StreamServer.kt)
    private const int HandshakeTimeoutMs = 10_000;

    private readonly VideoPipeline _pipeline;
    private readonly AudioPipeline? _audio;
    private readonly object _sendLock = new();

    private AesGcmFrameCipher? _sendCipher;
    private AesGcmFrameCipher? _recvCipher;
    private volatile bool _encrypted;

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

    /// <summary>Соединение установлено с шифрованием (AES-256-GCM после парольного рукопожатия).</summary>
    public bool Encrypted => _encrypted;

    /// <summary>
    /// Устанавливает соединение (блокирующий вызов, таймаут 4 с + рукопожатие шифрования до 10 с) и шлёт HELLO.
    /// Если encrypt=true — сначала парольное рукопожатие (PBKDF2 + взаимный HMAC), затем все сообщения
    /// шифруются AES-256-GCM (включая HELLO, видео, звук и команды).
    /// </summary>
    public void Connect(string host, int port, HelloConfig hello, bool encrypt = false, string? password = null)
    {
        var tcp = new TcpClient { NoDelay = true, ReceiveBufferSize = 1 << 20 };
        try
        {
            var task = tcp.ConnectAsync(host, port);
            if (!task.Wait(4000))
                throw new TimeoutException(Loc.T("телефон не отвечает"));
            if (!tcp.Connected)
                throw new SocketException((int)SocketError.NotConnected);

            _tcp = tcp;
            _stream = tcp.GetStream();
            Interlocked.Exchange(ref _videoBytes, 0);
            Interlocked.Exchange(ref _videoPackets, 0);
            Interlocked.Exchange(ref _decodeUs, 0);

            if (encrypt)
            {
                string pwd = (password ?? "").Trim();
                if (pwd.Length < 4)
                    throw new InvalidOperationException(Loc.T("Для шифрования задайте пароль не короче 4 символов"));
                tcp.ReceiveTimeout = HandshakeTimeoutMs;
                PerformHandshake(pwd);
                tcp.ReceiveTimeout = 0;
            }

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
            _sendCipher?.Dispose();
            _recvCipher?.Dispose();
            _sendCipher = null;
            _recvCipher = null;
            _encrypted = false;
            throw;
        }
    }

    // ------------------------------------------------------------ рукопожатие шифрования

    private void PerformHandshake(string password)
    {
        byte[] salt = RandomNumberGenerator.GetBytes(16);
        byte[] clientNonce = RandomNumberGenerator.GetBytes(16);
        byte[] initPayload = JsonSerializer.SerializeToUtf8Bytes(new
        {
            v = 1,
            kdf = "pbkdf2-sha256",
            iter = Pbkdf2Iterations,
            salt = Convert.ToBase64String(salt),
            nonce = Convert.ToBase64String(clientNonce)
        });
        try
        {
            SendFrame(MsgAuthInit, initPayload);
            var (type, payload) = ReadRawFrame(GetStream());

            if (type == MsgError)
                throw new InvalidOperationException(ParseErrorMessage(payload, Loc.T("Телефон отклонил подключение")));
            if (type != MsgAuthChallenge)
                throw new InvalidOperationException(Loc.T("Телефон не поддерживает шифрование потока (нужна версия WiFiCam 1.6.0 на телефоне)"));

            byte[] serverNonce;
            byte[] serverProof;
            try
            {
                using var doc = JsonDocument.Parse(payload);
                serverNonce = Convert.FromBase64String(doc.RootElement.GetProperty("nonce").GetString() ?? "");
                serverProof = Convert.FromBase64String(doc.RootElement.GetProperty("proof").GetString() ?? "");
            }
            catch
            {
                throw new InvalidOperationException(Loc.T("Некорректный ответ телефона при установке шифрования"));
            }
            if (serverNonce.Length != 16 || serverProof.Length != 32)
                throw new InvalidOperationException(Loc.T("Некорректный ответ телефона при установке шифрования"));

            byte[] master = Rfc2898DeriveBytes.Pbkdf2(password, salt, Pbkdf2Iterations, HashAlgorithmName.SHA256, 32);
            byte[] expectedServerProof = HmacParts(master, "server", salt, clientNonce, serverNonce);
            if (!CryptographicOperations.FixedTimeEquals(expectedServerProof, serverProof))
                throw new InvalidOperationException(Loc.T("Неверный пароль: телефон не подтвердил ключ шифрования"));

            byte[] clientProof = HmacParts(master, "client", salt, clientNonce, serverNonce);
            SendFrame(MsgAuthFinish, JsonSerializer.SerializeToUtf8Bytes(new { proof = Convert.ToBase64String(clientProof) }));

            byte[] kC2s = HmacParts(master, "client-to-server");
            byte[] kS2c = HmacParts(master, "server-to-client");
            CryptographicOperations.ZeroMemory(master);

            _sendCipher = new AesGcmFrameCipher(kC2s);
            _recvCipher = new AesGcmFrameCipher(kS2c);
            _encrypted = true;
        }
        catch (InvalidOperationException)
        {
            throw;
        }
        catch (EndOfStreamException)
        {
            throw new InvalidOperationException(Loc.T("Телефон закрыл соединение при установке шифрования: проверьте пароль и что на телефоне WiFiCam 1.6.0 с заданным паролем."));
        }
        catch (IOException ex)
        {
            throw new InvalidOperationException(Loc.F("Не удалось установить защищённое соединение (таймаут или обрыв): {0}", ex.Message));
        }
        catch (Exception ex)
        {
            throw new InvalidOperationException(Loc.F("Ошибка установки защищённого соединения: {0}", ex.Message));
        }
    }

    private NetworkStream GetStream() => _stream ?? throw new InvalidOperationException(Loc.T("Нет потока"));

    private static byte[] HmacParts(byte[] key, string label, params byte[][] parts)
    {
        byte[] labelBytes = Encoding.UTF8.GetBytes(label);
        int total = labelBytes.Length;
        foreach (var p in parts) total += p.Length;
        byte[] data = new byte[total];
        Buffer.BlockCopy(labelBytes, 0, data, 0, labelBytes.Length);
        int pos = labelBytes.Length;
        foreach (var p in parts)
        {
            Buffer.BlockCopy(p, 0, data, pos, p.Length);
            pos += p.Length;
        }
        return HMACSHA256.HashData(key, data);
    }

    private static string ParseErrorMessage(byte[] payload, string fallback)
    {
        try
        {
            using var doc = JsonDocument.Parse(payload);
            if (doc.RootElement.TryGetProperty("error", out var e))
            {
                string? msg = e.GetString();
                if (!string.IsNullOrWhiteSpace(msg)) return Loc.T(msg);
            }
        }
        catch { }
        return fallback;
    }

    /// <summary>Читает одно сообщение с провода без расшифровки (используется в рукопожатии).</summary>
    private static (byte Type, byte[] Payload) ReadRawFrame(NetworkStream stream)
    {
        var hdr = new byte[5];
        stream.ReadExactly(hdr, 0, 5);
        byte type = hdr[0];
        int len = BinaryPrimitives.ReadInt32LittleEndian(hdr.AsSpan(1, 4));
        if (len < 0 || len > 16 * 1024 * 1024)
            throw new InvalidDataException(Loc.T("Некорректный размер пакета"));
        var payload = new byte[len];
        stream.ReadExactly(payload, 0, len);
        return (type, payload);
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
            Closed?.Invoke(Loc.F("Ошибка отправки команды: {0}", ex.Message));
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
            Closed?.Invoke(Loc.F("Ошибка отправки команды: {0}", ex.Message));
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
            Closed?.Invoke(Loc.F("Ошибка отправки команды: {0}", ex.Message));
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
            Closed?.Invoke(Loc.F("Ошибка отправки команды: {0}", ex.Message));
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
            Closed?.Invoke(Loc.F("Ошибка отправки команды: {0}", ex.Message));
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
            Closed?.Invoke(Loc.F("Ошибка отправки команды: {0}", ex.Message));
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
            Closed?.Invoke(Loc.F("Ошибка отправки команды: {0}", ex.Message));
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
            Closed?.Invoke(Loc.F("Ошибка отправки команды: {0}", ex.Message));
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
            Closed?.Invoke(Loc.F("Ошибка отправки команды: {0}", ex.Message));
        }
    }

    private void SendFrame(byte type, byte[] payload)
    {
        lock (_sendLock)
        {
            var stream = _stream ?? throw new InvalidOperationException(Loc.T("Нет соединения"));
            byte[] data = _encrypted ? _sendCipher!.Encrypt(type, payload) : payload;
            Span<byte> hdr = stackalloc byte[5];
            hdr[0] = type;
            BinaryPrimitives.WriteInt32LittleEndian(hdr.Slice(1, 4), data.Length);
            stream.Write(hdr);
            stream.Write(data, 0, data.Length);
            stream.Flush();
        }
    }

    private void ReadLoop()
    {
        string reason = Loc.T("Соединение закрыто");
        try
        {
            var stream = GetStream();
            while (_running)
            {
                var (type, payload) = ReadRawFrame(stream);
                int wireLen = payload.Length;
                if (_encrypted)
                    payload = _recvCipher!.Decrypt(type, payload); // CryptographicException → обработка ниже
                int len = payload.Length;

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
                            Interlocked.Add(ref _videoBytes, wireLen);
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
                        string msg = Loc.T("Ошибка на телефоне");
                        try
                        {
                            using var doc = JsonDocument.Parse(payload);
                            if (doc.RootElement.TryGetProperty("error", out var e))
                                msg = Loc.T(e.GetString() ?? msg);
                        }
                        catch { }
                        ErrorReceived?.Invoke(msg);
                        break;
                }
            }
        }
        catch (EndOfStreamException)
        {
            reason = Loc.T("Телефон закрыл соединение");
        }
        catch (IOException ex)
        {
            reason = Loc.F("Обрыв связи: {0}", ex.Message);
        }
        catch (SocketException ex)
        {
            reason = Loc.F("Обрыв связи: {0}", ex.Message);
        }
        catch (ObjectDisposedException)
        {
            reason = _stopRequested ? Loc.T("Отключено") : Loc.T("Соединение закрыто");
        }
        catch (CryptographicException)
        {
            reason = Loc.T("Ошибка расшифровки потока (неверный пароль или повреждённые данные)");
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

        _encrypted = false;
        try { _sendCipher?.Dispose(); } catch { }
        try { _recvCipher?.Dispose(); } catch { }
        _sendCipher = null;
        _recvCipher = null;

        _audio?.OnStreamStopped();
    }

    public void Dispose() => Stop();
}
