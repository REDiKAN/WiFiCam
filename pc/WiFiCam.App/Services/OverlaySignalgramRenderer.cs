using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Drawing.Text;
using System.Runtime.InteropServices;
using WiFiCam.Models;

namespace WiFiCam.Services;

/// <summary>
/// Сигналограмма голоса поверх обычного кадра с камеры (не шторки). Рисует сигналограмму на прозрачном
/// BGRA-холсте размером с кадр и альфа-накладывает только прямоугольник виджета на NV12-кадр. Сам холст
/// перерисовывается ~30 раз в секунду, наложение на каждый кадр идёт из кэша пикселей (быстро).
/// </summary>
public sealed class OverlaySignalgramRenderer : IDisposable
{
    private const long VisualIntervalMs = 30;

    private readonly SignalgramPainter _painter = new();
    private Bitmap? _canvas;
    private Graphics? _g;

    private bool _hasCfg;
    private int _w, _h;
    private string _preset = "";
    private double _x, _y, _size, _rot;
    private bool _backdrop = true;
    private SignalgramColors _colors = new();
    private string _colorsKey = "";
    private long _lastDrawMs;
    private volatile bool _force = true;

    private Rectangle _box;
    private byte[] _boxPixels = Array.Empty<byte>();
    private int _boxStride;

    public void Invalidate() => _force = true;

    /// <summary>Накладывает сигналограмму на NV12-кадр, если она включена в настройках.</summary>
    public void RenderAndBlend(byte[] nv12, int w, int h, SignalgramSettings cfg, MicrophoneMeter? meter)
    {
        if (cfg == null || !cfg.Enabled || w <= 0 || h <= 0) return;

        string preset = cfg.Preset == "wave" || cfg.Preset == "pulse" ? cfg.Preset : "bars";
        double x = double.IsFinite(cfg.X) ? Math.Clamp(cfg.X, 0, 100) : 50;
        double y = double.IsFinite(cfg.Y) ? Math.Clamp(cfg.Y, 0, 100) : 84;
        double size = double.IsFinite(cfg.Size) ? Math.Clamp(cfg.Size, 5, 100) : 35;
        double rot = double.IsFinite(cfg.Rotation) ? ((cfg.Rotation % 360) + 360) % 360 : 0;
        bool backdrop = cfg.Backdrop;
        var colors = (cfg.Colors ?? new SignalgramColors()).Clone();
        string colorsKey = colors.Key;

        bool force = _force;
        if (force) _force = false;
        long now = Environment.TickCount64;
        bool same = !force && _hasCfg && _canvas != null && _w == w && _h == h &&
                    _preset == preset && _x == x && _y == y && _size == size && _rot == rot &&
                    _backdrop == backdrop && _colorsKey == colorsKey;

        if (!same)
        {
            _hasCfg = true;
            _w = w;
            _h = h;
            _preset = preset;
            _x = x;
            _y = y;
            _size = size;
            _rot = rot;
            _backdrop = backdrop;
            _colors = colors;
            _colorsKey = colorsKey;
            _lastDrawMs = now;
            try
            {
                EnsureSurface(w, h);
                Redraw(w, h, preset, x, y, size, rot, backdrop, colors, meter);
            }
            catch (Exception ex)
            {
                Log.Write("Overlay signalgram error: " + ex.Message);
                _boxPixels = Array.Empty<byte>();
            }
        }
        else if (now - _lastDrawMs >= VisualIntervalMs)
        {
            _lastDrawMs = now;
            try
            {
                Redraw(w, h, preset, x, y, size, rot, backdrop, colors, meter);
            }
            catch (Exception ex)
            {
                Log.Write("Overlay signalgram error: " + ex.Message);
            }
        }

        if (_boxPixels.Length > 0)
            Blend(nv12, w, h);
    }

    private void EnsureSurface(int w, int h)
    {
        if (_canvas != null && _g != null && _canvas.Width == w && _canvas.Height == h) return;
        try { _g?.Dispose(); } catch { }
        try { _canvas?.Dispose(); } catch { }
        _canvas = new Bitmap(w, h, PixelFormat.Format32bppArgb);
        _g = Graphics.FromImage(_canvas);
        _g.SmoothingMode = SmoothingMode.AntiAlias;
        _g.InterpolationMode = InterpolationMode.HighQualityBicubic;
        _g.PixelOffsetMode = PixelOffsetMode.HighQuality;
        _g.TextRenderingHint = TextRenderingHint.AntiAliasGridFit;
        _box = Rectangle.Empty;
        _boxPixels = Array.Empty<byte>();
        _boxStride = 0;
    }

    private void Redraw(int w, int h, string preset, double x, double y, double size, double rot, bool backdrop,
        SignalgramColors colors, MicrophoneMeter? meter)
    {
        var g = _g;
        var canvas = _canvas;
        if (g == null || canvas == null) return;

        g.Clear(Color.Transparent);
        _painter.Draw(g, w, h, preset, x, y, size, rot, meter, backdrop, colors);
        g.Flush(FlushIntention.Sync);

        var bounds = SignalgramPainter.ComputeBounds(w, h, preset, x, y, size, rot);
        int left = Math.Max(0, (int)Math.Floor(bounds.Left));
        int top = Math.Max(0, (int)Math.Floor(bounds.Top));
        int right = Math.Min(w, (int)Math.Ceiling(bounds.Right));
        int bottom = Math.Min(h, (int)Math.Ceiling(bounds.Bottom));
        int bw = right - left, bh = bottom - top;
        if (bw <= 0 || bh <= 0)
        {
            _box = Rectangle.Empty;
            _boxPixels = Array.Empty<byte>();
            _boxStride = 0;
            return;
        }

        _box = new Rectangle(left, top, bw, bh);
        _boxStride = bw * 4;
        int need = _boxStride * bh;
        if (_boxPixels.Length != need) _boxPixels = new byte[need];

        var data = canvas.LockBits(new Rectangle(0, 0, w, h), ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
        try
        {
            for (int row = 0; row < bh; row++)
            {
                IntPtr src = IntPtr.Add(data.Scan0, (top + row) * data.Stride + left * 4);
                Marshal.Copy(src, _boxPixels, row * _boxStride, _boxStride);
            }
        }
        finally
        {
            canvas.UnlockBits(data);
        }
    }

    private unsafe void Blend(byte[] nv12, int w, int h)
    {
        int left = _box.X, top = _box.Y, bw = _box.Width, bh = _box.Height;
        if (bw <= 0 || bh <= 0 || _boxPixels.Length < (long)_boxStride * bh) return;
        if (left < 0 || top < 0 || left + bw > w || top + bh > h) return;

        fixed (byte* pn = nv12)
        fixed (byte* pp = _boxPixels)
        {
            byte* yPlane = pn;
            byte* uvPlane = pn + (long)w * h;
            for (int row = 0; row < bh; row++)
            {
                byte* prow = pp + (long)row * _boxStride;
                int y = top + row;
                byte* yrow = yPlane + (long)y * w;
                for (int col = 0; col < bw; col++, prow += 4)
                {
                    int a = prow[3];
                    if (a == 0) continue;
                    int x = left + col;
                    int b = prow[0], g = prow[1], r = prow[2];
                    int inv = 255 - a;
                    int yy = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
                    yrow[x] = (byte)((yy * a + yrow[x] * inv + 127) / 255);

                    // Хрома — по одному значению на блок 2×2 (левый верхний пиксель блока), как в OverlayRenderer.
                    if (((x & 1) == 0) && ((y & 1) == 0))
                    {
                        int u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
                        int v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
                        byte* cuv = uvPlane + (long)(y >> 1) * w + x;
                        cuv[0] = (byte)((u * a + cuv[0] * inv + 127) / 255);
                        cuv[1] = (byte)((v * a + cuv[1] * inv + 127) / 255);
                    }
                }
            }
        }
    }

    public void Dispose()
    {
        try { _g?.Dispose(); } catch { }
        try { _canvas?.Dispose(); } catch { }
        _g = null;
        _canvas = null;
        _boxPixels = Array.Empty<byte>();
    }
}
