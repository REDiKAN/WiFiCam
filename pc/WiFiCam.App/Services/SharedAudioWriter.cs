using System.IO.MemoryMappedFiles;

namespace WiFiCam.Services;

/// <summary>
/// Кольцевой буфер PCM для C++ фильтра виртуального микрофона «WiFiCam Virtual Microphone».
/// Формат заголовка (64 байта) должен совпадать с AudioHeader в WiFiCamVirtualMic.cpp:
///   0..3   int32 magic = 0x31414357 ('WCA1')
///   4..7   int32 sampleRate (48000)
///   8..11  int32 channels (1)
///   12..15 int32 bits (16)
///   16..19 int32 muted (1 — фильтр отдаёт тишину)
///   20..23 int32 reserved
///   24..31 int64 writePos (байты, монотонно; пишет приложение)
///   32..39 int64 readPos  (байты, монотонно; обновляет фильтр)
///   40..63 reserved
/// Далее — кольцо PCM s16le mono 48 кГц (Capacity байт).
/// </summary>
public sealed class SharedAudioWriter : IDisposable
{
    public const string MapName = @"Local\WiFiCamAudio_v1";
    public const int SampleRate = 48000;
    public const int Channels = 1;
    public const int Bits = 16;
    public const int HeaderSize = 64;
    public const int Capacity = 1 << 18; // 262144 байта ≈ 2.73 с при 48 кГц mono s16
    public const int Magic = 0x31414357; // 'WCA1'

    private const int OffMuted = 16;
    private const int OffWritePos = 24;
    private const int OffReadPos = 32;

    private readonly MemoryMappedFile _mmf;
    private readonly MemoryMappedViewAccessor _view;
    private readonly object _sync = new();
    private long _writePos;
    private byte[] _bytes = Array.Empty<byte>();
    private long _droppedBytes;
    private bool _disposed;

    public SharedAudioWriter()
    {
        _mmf = MemoryMappedFile.CreateOrOpen(MapName, HeaderSize + Capacity);
        _view = _mmf.CreateViewAccessor(0, HeaderSize + Capacity, MemoryMappedFileAccess.ReadWrite);

        if (_view.ReadInt32(0) != Magic)
        {
            _view.Write(0, Magic);
            _view.Write(4, SampleRate);
            _view.Write(8, Channels);
            _view.Write(12, Bits);
            _view.Write(OffMuted, 1);
            _view.Write(20, 0);
            _view.Write(OffWritePos, 0L);
            _view.Write(OffReadPos, 0L);
            _writePos = 0;
        }
        else
        {
            // Отображение уже существует (фильтр держит его открытым) — продолжаем монотонные счётчики.
            _view.Write(4, SampleRate);
            _view.Write(8, Channels);
            _view.Write(12, Bits);
            _view.Write(OffMuted, 1);
            _writePos = _view.ReadInt64(OffWritePos);
            if (_writePos < 0) _writePos = 0;
        }
    }

    public long DroppedBytes => Interlocked.Read(ref _droppedBytes);

    /// <summary>Сколько байт ещё не прочитал фильтр (для диагностики).</summary>
    public long BufferedBytes
    {
        get
        {
            lock (_sync)
            {
                long read = _view.ReadInt64(OffReadPos);
                long avail = _writePos - read;
                return avail < 0 ? 0 : avail;
            }
        }
    }

    public void SetMuted(bool muted)
    {
        lock (_sync)
        {
            if (_disposed) return;
            _view.Write(OffMuted, muted ? 1 : 0);
            Thread.MemoryBarrier();
        }
    }

    /// <summary>Пишет декодированный PCM (s16le mono 48 кГц). При переполнении кольца пакет отбрасывается.</summary>
    public void WritePcm(short[] samples, int count)
    {
        if (count <= 0) return;
        int bytesLen = count * 2;
        lock (_sync)
        {
            if (_disposed) return;
            if (_bytes.Length < bytesLen) _bytes = new byte[bytesLen];
            Buffer.BlockCopy(samples, 0, _bytes, 0, bytesLen);

            long read = _view.ReadInt64(OffReadPos);
            long avail = _writePos - read;
            if (avail < 0) avail = 0;
            if (avail + bytesLen > Capacity - 4096)
            {
                Interlocked.Add(ref _droppedBytes, bytesLen);
                return;
            }

            int ringPos = (int)(_writePos % Capacity);
            int first = Math.Min(bytesLen, Capacity - ringPos);
            _view.WriteArray(HeaderSize + ringPos, _bytes, 0, first);
            if (bytesLen > first)
                _view.WriteArray(HeaderSize, _bytes, first, bytesLen - first);

            Thread.MemoryBarrier();
            _writePos += bytesLen;
            _view.Write(OffWritePos, _writePos);
        }
    }

    public void Dispose()
    {
        lock (_sync)
        {
            if (_disposed) return;
            try { _view.Write(OffMuted, 1); Thread.MemoryBarrier(); } catch { }
            _disposed = true;
        }
        try { _view.Dispose(); } catch { }
        try { _mmf.Dispose(); } catch { }
    }
}
