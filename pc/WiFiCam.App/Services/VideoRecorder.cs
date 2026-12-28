using System.Diagnostics;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;

namespace WiFiCam.Services;

/// <summary>
/// Запись текущего кадра (превью/виртуальной камеры — с зеркалом, поворотом, оверлеями и шторкой) в MJPEG AVI.
/// 1280×720, 30 к/с; кодирование JPEG на фоне, без внешних зависимостей. Файлы — в «Видео\WiFiCam».
/// </summary>
public sealed class VideoRecorder : IDisposable
{
    public const int TargetFps = 30;
    public const int OutWidth = 1280;
    public const int OutHeight = 720;

    private readonly object _sync = new();
    private Thread? _thread;
    private volatile bool _running;
    private VideoPipeline? _pipeline;
    private AviMjpegWriter? _writer;
    private string? _currentPath;

    public bool IsRecording => _running;

    public string? CurrentPath
    {
        get { lock (_sync) return _currentPath; }
    }

    public event Action<bool>? StateChanged;

    public static string RecordingDirectory =>
        Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.MyVideos), "WiFiCam");

    public bool Start(VideoPipeline pipeline)
    {
        lock (_sync)
        {
            if (_running) return false;
            string dir = RecordingDirectory;
            Directory.CreateDirectory(dir);
            string path = Path.Combine(dir, $"WiFiCam_{DateTime.Now:yyyy-MM-dd_HH-mm-ss}.avi");
            int n = 2;
            while (File.Exists(path))
                path = Path.Combine(dir, $"WiFiCam_{DateTime.Now:yyyy-MM-dd_HH-mm-ss}_{n++}.avi");

            var writer = new AviMjpegWriter(path, OutWidth, OutHeight, TargetFps);
            _pipeline = pipeline;
            _writer = writer;
            _currentPath = path;
            _running = true;
            _thread = new Thread(RecordLoop) { IsBackground = true, Name = "WiFiCamRecorder" };
            _thread.Start();
        }
        StateChanged?.Invoke(true);
        return true;
    }

    /// <summary>Останавливает запись, финализирует AVI и возвращает путь к файлу.</summary>
    public string? Stop()
    {
        Thread? t;
        lock (_sync)
        {
            if (!_running && _thread == null) return null;
            _running = false;
            t = _thread;
            _thread = null;
        }
        if (t != null && t != Thread.CurrentThread)
        {
            try { t.Join(4000); } catch { }
        }
        string? path;
        lock (_sync)
        {
            try { _writer?.Dispose(); } catch { }
            _writer = null;
            _pipeline = null;
            path = _currentPath;
            _currentPath = null;
        }
        StateChanged?.Invoke(false);
        return path;
    }

    private void RecordLoop()
    {
        ImageCodecInfo? jpegEncoder = null;
        try { jpegEncoder = ImageCodecInfo.GetImageEncoders().FirstOrDefault(c => c.FormatID == ImageFormat.Jpeg.Guid); } catch { }

        byte[]? lastJpeg = null;
        byte[]? blackJpeg = null;
        try { blackJpeg = MakeBlackJpeg(jpegEncoder); } catch { }

        Bitmap? src = null;
        Bitmap? dst = null;
        Graphics? graphics = null;
        var sw = Stopwatch.StartNew();
        long written = 0;

        try
        {
            while (_running)
            {
                byte[]? jpeg = null;
                var pipe = _pipeline;
                if (pipe != null)
                {
                    try
                    {
                        if (pipe.TryGetSnapshot(out byte[] bgra, out int w, out int h) && w > 0 && h > 0 && bgra.Length >= w * h * 4)
                        {
                            if (src == null || src.Width != w || src.Height != h)
                            {
                                graphics?.Dispose();
                                graphics = null;
                                src?.Dispose();
                                src = new Bitmap(w, h, PixelFormat.Format32bppArgb);
                            }
                            var data = src.LockBits(new Rectangle(0, 0, w, h), ImageLockMode.WriteOnly, PixelFormat.Format32bppArgb);
                            try
                            {
                                for (int y = 0; y < h; y++)
                                    Marshal.Copy(bgra, y * w * 4, new IntPtr((long)data.Scan0 + (long)y * data.Stride), w * 4);
                            }
                            finally
                            {
                                src.UnlockBits(data);
                            }

                            if (dst == null)
                            {
                                dst = new Bitmap(OutWidth, OutHeight, PixelFormat.Format24bppRgb);
                                graphics = Graphics.FromImage(dst);
                                graphics.InterpolationMode = System.Drawing.Drawing2D.InterpolationMode.HighQualityBilinear;
                                graphics.PixelOffsetMode = System.Drawing.Drawing2D.PixelOffsetMode.HighQuality;
                                graphics.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.HighQuality;
                            }
                            if (graphics != null && jpegEncoder != null)
                            {
                                graphics.DrawImage(src, new Rectangle(0, 0, OutWidth, OutHeight));
                                using var ms = new MemoryStream();
                                using var ep = new EncoderParameters(1);
                                ep.Param[0] = new EncoderParameter(System.Drawing.Imaging.Encoder.Quality, 72L);
                                dst.Save(ms, jpegEncoder, ep);
                                jpeg = ms.ToArray();
                                lastJpeg = jpeg;
                            }
                        }
                    }
                    catch
                    {
                        // кадр не получен/ошибка кодирования — повторим предыдущий
                    }
                }

                jpeg ??= lastJpeg ?? blackJpeg;
                if (jpeg == null) break;

                // Держим реальную длительность: если кодирование JPEG медленнее 1/30 с,
                // дописываем предыдущий кадр несколько раз, чтобы временная шкала AVI (30 к/с) не ускорялась.
                long due = sw.ElapsedMilliseconds * TargetFps / 1000;
                int repeats = 0;
                try
                {
                    do
                    {
                        _writer?.WriteFrame(jpeg);
                        written++;
                        repeats++;
                    } while (written <= due && repeats < TargetFps * 3);
                }
                catch (Exception ex)
                {
                    Log.Write("RecordLoop write error: " + ex.Message);
                    break;
                }

                long nextMs = written * 1000 / TargetFps;
                int wait = (int)(nextMs - sw.ElapsedMilliseconds);
                if (wait > 1)
                {
                    try { Thread.Sleep(Math.Min(wait, 100)); } catch { }
                }
            }
        }
        finally
        {
            try { graphics?.Dispose(); } catch { }
            try { dst?.Dispose(); } catch { }
            try { src?.Dispose(); } catch { }
        }
    }

    private static byte[]? MakeBlackJpeg(ImageCodecInfo? encoder)
    {
        if (encoder == null) return null;
        using var bmp = new Bitmap(OutWidth, OutHeight, PixelFormat.Format24bppRgb);
        using (var g = Graphics.FromImage(bmp)) g.Clear(Color.Black);
        using var ms = new MemoryStream();
        using var ep = new EncoderParameters(1);
        ep.Param[0] = new EncoderParameter(System.Drawing.Imaging.Encoder.Quality, 60L);
        bmp.Save(ms, encoder, ep);
        return ms.ToArray();
    }

    public void Dispose()
    {
        try { Stop(); } catch { }
    }
}

/// <summary>Минимальный писатель AVI 1.0 с одной видеодорожкой MJPG и индексом idx1.</summary>
internal sealed class AviMjpegWriter : IDisposable
{
    private readonly FileStream _fs;
    private readonly BinaryWriter _bw;
    private readonly int _fps;
    private readonly List<(int Offset, int Size)> _index = new();

    private readonly long _riffSizePos;
    private readonly long _hdrlSizePos;
    private readonly long _strlSizePos;
    private readonly long _avihMaxBytesPos;
    private readonly long _avihFramesPos;
    private readonly long _avihSuggestedPos;
    private readonly long _strhLengthPos;
    private readonly long _strhSuggestedPos;
    private readonly long _moviListSizePos;
    private readonly long _moviFourccPos;

    private int _frames;
    private int _maxChunk;
    private bool _finished;

    public AviMjpegWriter(string path, int width, int height, int fps)
    {
        _fps = fps;
        _fs = new FileStream(path, FileMode.Create, FileAccess.ReadWrite, FileShare.Read);
        _bw = new BinaryWriter(_fs);

        FourCc("RIFF");
        _riffSizePos = _fs.Position;
        U32(0);
        FourCc("AVI ");

        FourCc("LIST");
        _hdrlSizePos = _fs.Position;
        U32(0);
        FourCc("hdrl");

        FourCc("avih");
        U32(56);
        U32((uint)(1_000_000 / fps)); // dwMicroSecPerFrame
        _avihMaxBytesPos = _fs.Position;
        U32(0); // dwMaxBytesPerSec (patch on finish)
        U32(0); // dwPaddingGranularity
        U32(0x10); // AVIF_HASINDEX
        _avihFramesPos = _fs.Position;
        U32(0); // dwTotalFrames (patch)
        U32(0); // dwInitialFrames
        U32(1); // dwStreams
        _avihSuggestedPos = _fs.Position;
        U32(0); // dwSuggestedBufferSize (patch)
        U32((uint)width);
        U32((uint)height);
        U32(0); U32(0); U32(0); U32(0); // reserved

        FourCc("LIST");
        _strlSizePos = _fs.Position;
        U32(0);
        FourCc("strl");

        FourCc("strh");
        U32(56);
        FourCc("vids");
        FourCc("MJPG");
        U32(0); // dwFlags
        U16(0); U16(0); // wPriority, wLanguage
        U32(0); // dwInitialFrames
        U32(1); // dwScale
        U32((uint)fps); // dwRate
        U32(0); // dwStart
        _strhLengthPos = _fs.Position;
        U32(0); // dwLength (patch)
        _strhSuggestedPos = _fs.Position;
        U32(0); // dwSuggestedBufferSize (patch)
        U32(unchecked((uint)-1)); // dwQuality
        U32(0); // dwSampleSize
        U16(0); U16(0); U16((ushort)width); U16((ushort)height);

        FourCc("strf");
        U32(40);
        U32(40); // biSize
        U32((uint)width);
        U32((uint)height);
        U16(1); // biPlanes
        U16(24); // biBitCount
        FourCc("MJPG");
        U32((uint)(width * height * 3)); // biSizeImage
        U32(0); U32(0); U32(0); U32(0);

        long strlEnd = _fs.Position;
        PatchU32(_strlSizePos, (uint)(strlEnd - _strlSizePos - 4));
        long hdrlEnd = _fs.Position;
        PatchU32(_hdrlSizePos, (uint)(hdrlEnd - _hdrlSizePos - 4));

        FourCc("LIST");
        _moviListSizePos = _fs.Position;
        U32(0);
        _moviFourccPos = _fs.Position;
        FourCc("movi");
        _bw.Flush();
    }

    public void WriteFrame(byte[] jpeg)
    {
        if (_finished || jpeg.Length == 0) return;
        long chunkPos = _fs.Position;
        FourCc("00dc");
        U32((uint)jpeg.Length);
        _bw.Write(jpeg);
        if ((jpeg.Length & 1) != 0) _bw.Write((byte)0);
        _index.Add(((int)(chunkPos - _moviFourccPos), jpeg.Length));
        _frames++;
        if (jpeg.Length > _maxChunk) _maxChunk = jpeg.Length;
        _bw.Flush();
        _fs.Flush(false);
    }

    public void Finish()
    {
        if (_finished) return;
        _finished = true;
        long moviEnd = _fs.Position;
        PatchU32(_moviListSizePos, (uint)(moviEnd - _moviListSizePos - 4));

        // idx1 — после movi, offsets относительно 'movi' fourcc
        FourCc("idx1");
        U32((uint)(_index.Count * 16));
        foreach (var e in _index)
        {
            FourCc("00dc");
            U32(0x10); // AVIIF_KEYFRAME
            U32((uint)e.Offset);
            U32((uint)e.Size);
        }

        PatchU32(_riffSizePos, (uint)(_fs.Position - _riffSizePos - 4));
        PatchU32(_avihMaxBytesPos, (uint)(_maxChunk * _fps));
        PatchU32(_avihFramesPos, (uint)_frames);
        PatchU32(_avihSuggestedPos, (uint)_maxChunk);
        PatchU32(_strhLengthPos, (uint)_frames);
        PatchU32(_strhSuggestedPos, (uint)_maxChunk);
        _bw.Flush();
        _fs.Flush();
    }

    private void FourCc(string s)
    {
        byte[] b = Encoding.ASCII.GetBytes(s);
        _bw.Write(b, 0, 4);
    }

    private void U32(uint v) => _bw.Write(v);
    private void U16(ushort v) => _bw.Write(v);

    private void PatchU32(long pos, uint value)
    {
        long cur = _fs.Position;
        _fs.Position = pos;
        _bw.Write(value);
        _bw.Flush();
        _fs.Position = cur;
    }

    public void Dispose()
    {
        try { Finish(); } catch { }
        try { _bw.Dispose(); } catch { }
        try { _fs.Dispose(); } catch { }
    }
}
