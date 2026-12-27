namespace WiFiCam.Services;

/// <summary>
/// Конвейер видео: декодирование H.264 → NV12 (поворот 0/90/180/270°, зеркало, портретная
/// вставка в 16:9) → разделяемая память для виртуальной камеры + превью для окна.
/// </summary>
public sealed unsafe class VideoPipeline : IDisposable
{
    private readonly H264Decoder _decoder;
    private readonly SharedFrameWriter _writer;
    private readonly H264Decoder.DecodedFrameHandler _handler;
    private readonly object _frameLock = new();

    private byte[] _nv12 = new byte[1920 * 1080 * 3 / 2];
    private byte[] _rot = new byte[1920 * 1080 * 3 / 2]; // промежуточный кадр для поворота 90/270
    private int _width;
    private int _height;
    private bool _hasFrame;
    private long _frameId;

    private volatile bool _mirror = true;
    private volatile int _phoneRotation;
    private volatile int _userRotation;

    private int _fpsCounter;
    private long _fpsWindowStart = Environment.TickCount64;
    private int _fps;

    private bool _disposed;

    public VideoPipeline()
    {
        _handler = OnDecodedFrame;
        _decoder = new H264Decoder();
        _writer = new SharedFrameWriter();
    }

    /// <summary>Горизонтальное отражение (применяется к превью и к виртуальной камере).</summary>
    public bool Mirror
    {
        get => _mirror;
        set => _mirror = value;
    }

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

    public bool HasFrame { get { lock (_frameLock) return _hasFrame; } }
    public int Width { get { lock (_frameLock) return _width; } }
    public int Height { get { lock (_frameLock) return _height; } }
    public long FrameId => Interlocked.Read(ref _frameId);
    public int Fps => Volatile.Read(ref _fps);
    public string LastError { get; private set; } = "";

    public void OnCodecConfig(byte[] data)
    {
        if (_disposed) return;
        _decoder.Reset();
        _decoder.Decode(data, 0, data.Length, false, _handler);
    }

    public void OnVideoPacket(bool keyframe, byte[] data, int offset, int count)
    {
        if (_disposed) return;
        try
        {
            _decoder.Decode(data, offset, count, keyframe, _handler);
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

            int rotation = Rotation;
            bool mirror = _mirror;

            if (format == 0)
                Nv12Converter.ComposeYuv420ToNv12(y, u, v, ys, us, vs, w, h, _nv12, rotation, mirror, _rot);
            else
                Nv12Converter.ComposeNv12(y, ys, w, h, _nv12, rotation, mirror, _rot);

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

    /// <summary>Сбрасывает признаки наличия кадра (поток остановлен).</summary>
    public void ResetFrame()
    {
        lock (_frameLock)
        {
            _hasFrame = false;
            _width = 0;
            _height = 0;
            _fps = 0;
            _fpsCounter = 0;
            _fpsWindowStart = Environment.TickCount64;
            Interlocked.Increment(ref _frameId);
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
        _decoder.Dispose();
    }
}
