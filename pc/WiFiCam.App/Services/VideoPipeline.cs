using WiFiCam.Models;

namespace WiFiCam.Services;

/// <summary>
/// Конвейер видео: декодирование H.264/H.265 (HEVC) → NV12 (поворот 0/90/180/270°, зеркало, портретная
/// вставка в 16:9) → разделяемая память для виртуальной камеры + превью для окна.
/// Шторка (Shutter) подменяет кадр экраном шторки (чёрный кадр, надпись, таймер, фон), не прерывая поток.
/// </summary>
public sealed unsafe class VideoPipeline : IDisposable
{
    private H264Decoder? _decoder;
    private volatile string _codec = "h264"; // фактический кодек текущего потока ("h264" | "hevc")
    private readonly SharedFrameWriter _writer;
    private readonly OverlayRenderer _overlayRenderer = new();
    private readonly ShutterRenderer _shutterRenderer = new();
    private volatile OverlaySettings _overlay = new(); // настройки оверлеев (копия, обновляется из UI)
    private volatile ShutterSettings _shutterCfg = new(); // содержимое экрана шторки (копия)
    private volatile MicrophoneMeter? _micMeter; // сигналограмма голоса на экране шторки
    private readonly OverlaySignalgramRenderer _overlaySigRenderer = new();
    private volatile SignalgramSettings _overlaySig = new(); // сигналограмма поверх обычного видео (копия)
    private volatile MicrophoneMeter? _overlaySigMeter;
    private volatile HandDrawingService? _handDrawing; // рисование жестами поверх видео

    /// <summary>Режим паузы (экономия батареи): входящие видеокадры отбрасываются, превью и камера остаются чёрными.</summary>
    public volatile bool DropVideo;
    private readonly H264Decoder.DecodedFrameHandler _handler;
    private readonly object _frameLock = new();

    private byte[] _nv12 = new byte[1920 * 1080 * 3 / 2];
    private byte[] _rot = new byte[1920 * 1080 * 3 / 2]; // промежуточный кадр для поворота 90/270
    private byte[] _cleanNv12 = Array.Empty<byte>(); // чистый кадр (без оверлеев/рисунка) для распознавания жестов
    private int _cleanW, _cleanH;
    private bool _hasClean;
    private long _cleanSeq; // номер чистого кадра (растёт с каждым новым кадром — распознавание не гоняет модель по старому)
    private int _width;
    private int _height;
    private bool _hasFrame;
    private long _frameId;

    private volatile bool _mirror = true;
    private volatile bool _shutter;
    private long _shutterStartMs; // Environment.TickCount64 момента включения шторки (для таймера)
    private volatile int _phoneRotation;
    private volatile int _userRotation;

    private int _fpsCounter;
    private long _fpsWindowStart = Environment.TickCount64;
    private int _fps;

    private bool _disposed;

    public VideoPipeline()
    {
        _handler = OnDecodedFrame;
        _decoder = new H264Decoder("h264");
        _writer = new SharedFrameWriter();
    }

    /// <summary>Горизонтальное отражение (применяется к превью и к виртуальной камере).</summary>
    public bool Mirror
    {
        get => _mirror;
        set => _mirror = value;
    }

    /// <summary>Приватная шторка: экран шторки (чёрный кадр или надпись/таймер/фон) в виртуальную камеру и превью.</summary>
    public bool Shutter
    {
        get => _shutter;
        set
        {
            if (_shutter == value) return;
            if (value)
            {
                // Таймер шторки отсчитывает время с каждого включения.
                Volatile.Write(ref _shutterStartMs, Environment.TickCount64);
                _shutter = true;
                _shutterRenderer.Invalidate();
            }
            else
            {
                _shutter = false;
            }
        }
    }

    /// <summary>Сколько времени прошло с момента включения шторки (00:00:00, когда шторка выключена).</summary>
    public TimeSpan ShutterElapsed
    {
        get
        {
            if (!_shutter) return TimeSpan.Zero;
            long ms = Environment.TickCount64 - Volatile.Read(ref _shutterStartMs);
            return ms > 0 ? TimeSpan.FromMilliseconds(ms) : TimeSpan.Zero;
        }
    }

    /// <summary>Обновляет содержимое экрана шторки (копия; применяется со следующего кадра).</summary>
    public void SetShutterSettings(ShutterSettings settings)
    {
        var copy = settings.Clone();
        if (_shutterCfg.SameAs(copy)) return;
        _shutterCfg = copy;
        _shutterRenderer.Invalidate();
    }

    /// <summary>Источник данных сигналограммы голоса для экрана шторки (микрофон ПК).</summary>
    public void SetMicrophoneMeter(MicrophoneMeter? meter) => _micMeter = meter;

    /// <summary>Настройки сигналограммы голоса поверх обычного видео с камеры (копия; со следующего кадра).</summary>
    public void SetSignalgramSettings(SignalgramSettings settings)
    {
        var copy = settings.Clone();
        if (_overlaySig.SameAs(copy)) return;
        _overlaySig = copy;
        _overlaySigRenderer.Invalidate();
    }

    /// <summary>Источник данных сигналограммы голоса поверх обычного видео (микрофон ПК).</summary>
    public void SetSignalgramMeter(MicrophoneMeter? meter) => _overlaySigMeter = meter;

    /// <summary>Рисование жестами поверх видео (накладывается на итоговый кадр после оверлеев и Ч/Б).</summary>
    public void SetHandDrawing(HandDrawingService? service) => _handDrawing = service;

    /// <summary>Собственная ориентация кадра от телефона: 0 или 180 градусов (из STATUS).</summary>
    public int PhoneRotation
    {
        get => _phoneRotation;
        set => _phoneRotation = value == 180 ? 180 : 0;
    }

    /// <summary>Пользовательский поворот на ПК: 0, 90, 180 или 270 градусов (по часовой стрелке).</summary>
    public int UserRotation
    {
        get => _userRotation;
        set => _userRotation = value == 90 ? 90 : value == 180 ? 180 : value == 270 ? 270 : 0;
    }

    /// <summary>Итоговый поворот: (PhoneRotation + UserRotation) % 360.</summary>
    public int Rotation => (_phoneRotation + _userRotation) % 360;

    /// <summary>Обновляет настройки оверлеев (копия; применяются со следующего кадра).</summary>
    public void SetOverlaySettings(OverlaySettings settings)
    {
        var copy = settings.Clone();
        var old = _overlay;
        if (!OverlayRenderer.SameConfig(old, copy))
            _overlay = copy;
    }

    public bool HasFrame { get { lock (_frameLock) return _hasFrame; } }
    public int Width { get { lock (_frameLock) return _width; } }
    public int Height { get { lock (_frameLock) return _height; } }
    public long FrameId => Interlocked.Read(ref _frameId);
    public int Fps => Volatile.Read(ref _fps);
    public string Codec => _codec;
    public string LastError { get; private set; } = "";

    /// <summary>Кодек определяется по первому NAL в CONFIG: H.265 VPS/SPS/PPS (32/33/34) или H.264 SPS/PPS (7/8).</summary>
    private static string DetectCodec(byte[] data, int offset, int count, string fallback)
    {
        int end = offset + count - 4;
        for (int i = offset; i <= end; i++)
        {
            if (data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1)
            {
                int off = i + 3;
                if (off >= offset + count) break;
                byte b = data[off];
                if ((b & 0x80) == 0)
                {
                    int hevcType = (b >> 1) & 0x3F;
                    if (hevcType == 32 || hevcType == 33 || hevcType == 34) return "hevc";
                }
                int h264Type = b & 0x1F;
                if (h264Type == 7 || h264Type == 8) return "h264";
                break;
            }
        }
        return fallback;
    }

    private void EnsureDecoder(string codec)
    {
        if (_decoder != null && _codec == codec) return;
        try { _decoder?.Dispose(); } catch { }
        _decoder = new H264Decoder(codec);
        _codec = codec;
    }

    public void OnCodecConfig(byte[] data)
    {
        if (_disposed) return;
        try
        {
            string detected = DetectCodec(data, 0, data.Length, _codec);
            EnsureDecoder(detected);
            _decoder!.Reset();
            _decoder.Decode(data, 0, data.Length, false, _handler);
        }
        catch (Exception ex)
        {
            LastError = ex.Message;
        }
    }

    public void OnVideoPacket(bool keyframe, byte[] data, int offset, int count)
    {
        if (_disposed || DropVideo) return;
        try
        {
            if (_decoder == null)
            {
                EnsureDecoder("h264");
            }
            else if (_codec != "h264" && _codec != "hevc")
            {
                EnsureDecoder("h264");
            }
            // Если CONFIG почему-то не пришёл, а в пакете виден HEVC-заголовок ключевого кадра — переключаем декодер.
            if (keyframe && count > 4)
            {
                string detected = DetectCodec(data, offset, count, _codec);
                if (detected != _codec) EnsureDecoder(detected);
            }
            _decoder!.Decode(data, offset, count, keyframe, _handler);
        }
        catch (Exception ex)
        {
            LastError = ex.Message;
        }
    }

    private void OnDecodedFrame(byte* y, byte* u, byte* v, int ys, int us, int vs,
        int w, int h, int format)
    {
        if (_disposed || w <= 0 || h <= 0 || w > 1920 || h > 1080 || (w & 1) != 0 || (h & 1) != 0) return;

        int len = w * h * 3 / 2;
        lock (_frameLock)
        {
            if (_nv12.Length < len)
            {
                _nv12 = new byte[len];
                _rot = new byte[len];
            }
            else if (_rot.Length < len)
            {
                _rot = new byte[len];
            }

            if (_shutter)
            {
                // Шторка: чёрный кадр, надпись, таймер, фоновая картинка и/или сигналограмма вместо камеры.
                _shutterRenderer.RenderNv12(_nv12, w, h, _shutterCfg, ShutterElapsed, _micMeter);
                _hasClean = false;
            }
            else
            {
                int rotation = Rotation;
                bool mirror = _mirror;

                if (format == 0)
                    Nv12Converter.ComposeYuv420ToNv12(y, u, v, ys, us, vs, w, h, _nv12, rotation, mirror, _rot);
                else
                    Nv12Converter.ComposeNv12(y, ys, w, h, _nv12, rotation, mirror, _rot);

                // Чистый кадр (только камера, с зеркалом/поворотом) для распознавания жестов — до оверлеев и рисунка.
                int cleanLen = w * h * 3 / 2;
                if (_cleanNv12.Length < cleanLen) _cleanNv12 = new byte[cleanLen];
                Buffer.BlockCopy(_nv12, 0, _cleanNv12, 0, cleanLen);
                _cleanW = w;
                _cleanH = h;
                _hasClean = true;
                _cleanSeq++;

                // Оверлеи: время/дата, имя/фамилия/должность, рамка, водяные знаки.
                var overlays = _overlay;
                _overlayRenderer.RenderAndBlend(_nv12, w, h, overlays);
                // Сигналограмма голоса поверх обычного видео (вкладка «Сигналограмма»).
                var overlaySig = _overlaySig;
                if (overlaySig.Enabled)
                    _overlaySigRenderer.RenderAndBlend(_nv12, w, h, overlaySig, _overlaySigMeter);
                // Ч/Б: обнуляем цветоразностные плоскости (U=V=128) — весь кадр становится чёрно-белым.
                if (overlays.BlackAndWhite)
                    Array.Fill(_nv12, (byte)128, w * h, w * h / 2);
                // Рисование жестами — поверх всего кадра (остаётся цветным даже в Ч/Б).
                _handDrawing?.ApplyToFrame(_nv12, w, h);
            }

            _width = w;
            _height = h;
            _hasFrame = true;
            Interlocked.Increment(ref _frameId);

            _writer.Write(_nv12, w, h);
        }

        _fpsCounter++;
        long now = Environment.TickCount64;
        long elapsed = now - _fpsWindowStart;
        if (elapsed >= 1000)
        {
            Volatile.Write(ref _fps, (int)(_fpsCounter * 1000 / elapsed));
            _fpsCounter = 0;
            _fpsWindowStart = now;
        }
    }

    /// <summary>Рисует превью BGRA32 из последнего кадра. false — кадра нет.</summary>
    public bool DrawPreview(IntPtr dst, int dstStride, int dw, int dh)
    {
        lock (_frameLock)
        {
            if (!_hasFrame) return false;
            fixed (byte* src = _nv12)
                Nv12Converter.ToBgraScaled(src, _width, _height, (byte*)dst, dstStride, dw, dh);
            return true;
        }
    }

    /// <summary>Снимок последнего кадра (как он виден в превью: с зеркалом/поворотом/шторкой) в BGRA32.</summary>
    public bool TryGetSnapshot(out byte[] bgra, out int width, out int height)
    {
        lock (_frameLock)
        {
            if (!_hasFrame || _width <= 0 || _height <= 0)
            {
                bgra = Array.Empty<byte>();
                width = 0;
                height = 0;
                return false;
            }
            width = _width;
            height = _height;
            bgra = new byte[width * height * 4];
            fixed (byte* src = _nv12)
            fixed (byte* dst = bgra)
                Nv12Converter.ToBgraScaled(src, width, height, dst, width * 4, width, height);
            return true;
        }
    }

    /// <summary>
    /// Копирует последний чистый NV12-кадр камеры (без оверлеев, сигналограммы и рисунка) в переиспользуемый буфер
    /// buffer (выделяется заново только при увеличении кадра) и возвращает его размеры и номер кадра sequence.
    /// </summary>
    public bool TryGetCleanNv12(ref byte[] buffer, out int width, out int height, out long sequence)
    {
        lock (_frameLock)
        {
            sequence = _cleanSeq;
            if (!_hasClean || _cleanW <= 0 || _cleanH <= 0)
            {
                width = 0;
                height = 0;
                return false;
            }
            int len = _cleanW * _cleanH * 3 / 2;
            if (buffer.Length < len) buffer = new byte[len];
            Buffer.BlockCopy(_cleanNv12, 0, buffer, 0, len);
            width = _cleanW;
            height = _cleanH;
            sequence = _cleanSeq;
            return true;
        }
    }

    /// <summary>Сбрасывает признаки наличия кадра (поток остановлен).</summary>
    public void ResetFrame()
    {
        lock (_frameLock)
        {
            _hasFrame = false;
            _width = 0;
            _height = 0;
            _hasClean = false;
            _cleanW = 0;
            _cleanH = 0;
            _fps = 0;
            _fpsCounter = 0;
            _fpsWindowStart = Environment.TickCount64;
            Interlocked.Increment(ref _frameId);
            _shutterRenderer.Invalidate();
            _overlaySigRenderer.Invalidate();
        }
    }

    /// <summary>Останавливает поток: виртуальная камера начинает отдавать чёрный кадр.</summary>
    public void Clear()
    {
        ResetFrame();
        _writer.ClearActive();
    }

    public void Dispose()
    {
        if (_disposed) return;
        _disposed = true;
        _writer.Dispose();
        try { _overlayRenderer.Dispose(); } catch { }
        try { _shutterRenderer.Dispose(); } catch { }
        try { _overlaySigRenderer.Dispose(); } catch { }
        try { _decoder?.Dispose(); } catch { }
        _decoder = null;
    }
}
