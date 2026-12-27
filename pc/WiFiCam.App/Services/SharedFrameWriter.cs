using System.IO.MemoryMappedFiles;

namespace WiFiCam.Services;

/// <summary>
/// Пишет последний кадр NV12 в разделяемую память для C++ фильтра виртуальной камеры.
/// Формат заголовка (64 байта) должен совпадать с FrameHeader в WiFiCamVirtualCam.cpp:
///   0..7   int64 seq (нечётное = идёт запись)
///   8..11  int32 width
///   12..15 int32 height
///   16..19 int32 active
///   24..31 int64 timestampUs
/// Далее — Y-плоскость (w*h), затем UV-плоскость (w*h/2), без выравнивания строк.
/// </summary>
public sealed class SharedFrameWriter : IDisposable
{
    public const string MapName = @"Local\WiFiCamFrames_v1";
    public const string EventName = @"Local\WiFiCamNewFrame_v1";
    public const int HeaderSize = 64;
    public const int MaxFrameBytes = 4 * 1024 * 1024;

    private readonly MemoryMappedFile _mmf;
    private readonly MemoryMappedViewAccessor _view;
    private readonly EventWaitHandle _event;
    private readonly object _sync = new();
    private long _seq;
    private bool _disposed;

    public SharedFrameWriter()
    {
        _mmf = MemoryMappedFile.CreateOrOpen(MapName, HeaderSize + MaxFrameBytes);
        _view = _mmf.CreateViewAccessor(0, HeaderSize + MaxFrameBytes, MemoryMappedFileAccess.ReadWrite);
        _event = new EventWaitHandle(false, EventResetMode.AutoReset, EventName);
        _seq = 0;
        _view.Write(0, 0L);
        _view.Write(8, 0);
        _view.Write(12, 0);
        _view.Write(16, 0);
    }

    /// <summary>Публикует кадр NV12 (tightly packed, stride = width).</summary>
    public void Write(byte[] nv12, int width, int height)
    {
        int len = width * height * 3 / 2;
        if (len > MaxFrameBytes) return;

        lock (_sync)
        {
            if (_disposed) return;

            long odd = ++_seq;
            _view.Write(0, odd);
            Thread.MemoryBarrier();

            _view.Write(8, width);
            _view.Write(12, height);
            _view.Write(16, 1);
            _view.Write(24, DateTime.UtcNow.Ticks / 10);

            _view.WriteArray(HeaderSize, nv12, 0, len);

            Thread.MemoryBarrier();
            long even = odd + 1;
            _view.Write(0, even);
            _seq = even;
            _event.Set();
        }
    }

    /// <summary>Помечает поток неактивным: фильтр начнёт отдавать чёрный кадр.</summary>
    public void ClearActive()
    {
        lock (_sync)
        {
            if (_disposed) return;
            long odd = ++_seq;
            _view.Write(0, odd);
            Thread.MemoryBarrier();
            _view.Write(16, 0);
            Thread.MemoryBarrier();
            long even = odd + 1;
            _view.Write(0, even);
            _seq = even;
        }
    }

    public void Dispose()
    {
        lock (_sync)
        {
            if (_disposed) return;
            long odd = ++_seq;
            _view.Write(0, odd);
            Thread.MemoryBarrier();
            _view.Write(16, 0);
            Thread.MemoryBarrier();
            _view.Write(0, odd + 1);
            _disposed = true;
        }
        try { _event.Dispose(); } catch { }
        try { _view.Dispose(); } catch { }
        try { _mmf.Dispose(); } catch { }
    }
}
