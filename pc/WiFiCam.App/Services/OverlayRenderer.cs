using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Drawing.Text;
using System.IO;
using System.Runtime.InteropServices;
using WiFiCam.Models;

namespace WiFiCam.Services;

/// <summary>
/// Отрисовка оверлеев (время/дата с ПК, имя/фамилия/должность, рамка, водяной знак-картинка и надпись)
/// в прозрачный BGRA-слой и наложение слоя на NV12-кадр. Слой перерисовывается только при смене
/// настроек или текста часов (раз в секунду). Для наложения слой разбивается на плитки 32×32,
/// и на кадр попадают только плитки с непрозрачными пикселями (рамка/текст/логотип).
/// </summary>
public sealed class OverlayRenderer : IDisposable
{
    public static bool SameConfig(OverlaySettings a, OverlaySettings b)
    {
        return a.ClockMode == b.ClockMode && a.ClockX == b.ClockX && a.ClockY == b.ClockY &&
               a.ShowName == b.ShowName && a.NameText == b.NameText &&
               a.ShowSurname == b.ShowSurname && a.SurnameText == b.SurnameText &&
               a.ShowTitle == b.ShowTitle && a.TitleText == b.TitleText &&
               a.NameX == b.NameX && a.NameY == b.NameY &&
               a.FrameMode == b.FrameMode && a.CustomFramePath == b.CustomFramePath &&
               a.ShowWatermarkImage == b.ShowWatermarkImage && a.WatermarkImagePath == b.WatermarkImagePath &&
               a.WatermarkImageX == b.WatermarkImageX && a.WatermarkImageY == b.WatermarkImageY &&
               a.WatermarkImageWidth == b.WatermarkImageWidth &&
               a.ShowWatermarkText == b.ShowWatermarkText && a.WatermarkTextValue == b.WatermarkTextValue &&
               a.WatermarkTextX == b.WatermarkTextX && a.WatermarkTextY == b.WatermarkTextY &&
               a.BlackAndWhite == b.BlackAndWhite;
    }

    private const int TileSize = 32;

    private OverlaySettings _cfg = new();
    private bool _hasCfg;
    private int _w, _h;
    private Bitmap? _canvas;
    private Graphics? _g;
    private byte[] _pixels = Array.Empty<byte>();
    private int _stride;
    private readonly List<Rectangle> _tiles = new();
    private string _lastClockText = "";
    private bool _dirty = true;

    private Bitmap? _frameImg;
    private string _frameImgPath = "";
    private Bitmap? _wmImg;
    private string _wmImgPath = "";

    public void RenderAndBlend(byte[] nv12, int width, int height, OverlaySettings cfg)
    {
        if (cfg == null || width <= 0 || height <= 0) return;

        if (_canvas == null || _w != width || _h != height)
        {
            ReleaseCanvas();
            _w = width;
            _h = height;
            _canvas = new Bitmap(width, height, PixelFormat.Format32bppArgb);
            _g = Graphics.FromImage(_canvas);
            _g.SmoothingMode = SmoothingMode.AntiAlias;
            _g.InterpolationMode = InterpolationMode.HighQualityBicubic;
            _g.PixelOffsetMode = PixelOffsetMode.HighQuality;
            _g.TextRenderingHint = TextRenderingHint.AntiAliasGridFit;
            _dirty = true;
        }

        if (!_hasCfg || !SameConfig(_cfg, cfg))
        {
            _cfg = cfg.Clone();
            _hasCfg = true;
            EnsureImages();
            _dirty = true;
        }

        string clock = _cfg.ClockMode == "off" ? "" : ClockText(_cfg.ClockMode);
        if (clock != _lastClockText)
        {
            _lastClockText = clock;
            _dirty = true;
        }

        if (_dirty)
        {
            RenderLayer();
            CopyPixels();
            BuildTiles();
            _dirty = false;
        }

        Blend(nv12, width, height);
    }

    private static string ClockText(string mode)
    {
        DateTime now = DateTime.Now;
        return mode switch
        {
            "time" => now.ToString("HH:mm:ss"),
            "date" => now.ToString("dd.MM.yyyy"),
            "datetime" => now.ToString("HH:mm:ss  dd.MM.yyyy"),
            _ => ""
        };
    }

    // ------------------------------------------------------------- подготовка картинок

    private void EnsureImages()
    {
        string fp = _cfg.FrameMode == "custom" ? _cfg.CustomFramePath : "";
        if (fp != _frameImgPath)
        {
            _frameImg?.Dispose();
            _frameImg = null;
            _frameImgPath = fp;
            if (fp.Length > 0 && File.Exists(fp))
            {
                try
                {
                    using var tmp = new Bitmap(fp);
                    _frameImg = new Bitmap(tmp);
                }
                catch
                {
                    _frameImg = null;
                }
            }
        }

        string wp = _cfg.ShowWatermarkImage ? _cfg.WatermarkImagePath : "";
        if (wp != _wmImgPath)
        {
            _wmImg?.Dispose();
            _wmImg = null;
            _wmImgPath = wp;
            if (wp.Length > 0 && File.Exists(wp))
            {
                try
                {
                    using var tmp = new Bitmap(wp);
                    _wmImg = new Bitmap(tmp);
                }
                catch
                {
                    _wmImg = null;
                }
            }
        }
    }

    private void ReleaseCanvas()
    {
        try { _g?.Dispose(); } catch { }
        try { _canvas?.Dispose(); } catch { }
        _g = null;
        _canvas = null;
        _pixels = Array.Empty<byte>();
        _stride = 0;
        _tiles.Clear();
    }

    // ------------------------------------------------------------- отрисовка слоя

    private void RenderLayer()
    {
        var g = _g;
        if (g == null || _canvas == null) return;
        int w = _w, h = _h;
        float s = h / 1080f;
        var cfg = _cfg;

        g.Clear(Color.Transparent);

        // 1. Рамка (под остальными элементами)
        DrawFrame(g, w, h, s, cfg);

        // 2. Время / дата с компьютера
        if (cfg.ClockMode != "off")
        {
            string text = ClockText(cfg.ClockMode);
            if (text.Length > 0)
            {
                using var font = new Font("Segoe UI", 42f * s, FontStyle.Bold, GraphicsUnit.Pixel);
                DrawTextAt(g, text, font, PctX(cfg.ClockX), PctY(cfg.ClockY), 255);
            }
        }

        // 3. Имя / фамилия / должность (три независимые надписи, блок сверху вниз)
        if (cfg.ShowName || cfg.ShowSurname || cfg.ShowTitle)
        {
            float x = PctX(cfg.NameX);
            float y = PctY(cfg.NameY);
            if (cfg.ShowName && !string.IsNullOrWhiteSpace(cfg.NameText))
            {
                using var f = new Font("Segoe UI", 38f * s, FontStyle.Bold, GraphicsUnit.Pixel);
                DrawTextAt(g, cfg.NameText.Trim(), f, x, y, 255);
                y += f.GetHeight(g) * 0.90f;
            }
            if (cfg.ShowSurname && !string.IsNullOrWhiteSpace(cfg.SurnameText))
            {
                using var f = new Font("Segoe UI", 32f * s, FontStyle.Bold, GraphicsUnit.Pixel);
                DrawTextAt(g, cfg.SurnameText.Trim(), f, x, y, 245);
                y += f.GetHeight(g) * 0.90f;
            }
            if (cfg.ShowTitle && !string.IsNullOrWhiteSpace(cfg.TitleText))
            {
                using var f = new Font("Segoe UI", 25f * s, FontStyle.Regular, GraphicsUnit.Pixel);
                DrawTextAt(g, cfg.TitleText.Trim(), f, x, y, 235);
            }
        }

        // 4. Водяной знак — картинка (PNG), статично в любом месте
        if (cfg.ShowWatermarkImage && _wmImg != null)
        {
            float wpx = (float)(cfg.WatermarkImageWidth / 100.0 * w);
            if (wpx >= 2f)
            {
                float hpx = wpx * _wmImg.Height / _wmImg.Width;
                float x = PctX(cfg.WatermarkImageX);
                float y = PctY(cfg.WatermarkImageY);
                try
                {
                    g.DrawImage(_wmImg, x, y, wpx, hpx);
                }
                catch { }
            }
        }

        // 5. Водяной знак — надпись в любом месте
        if (cfg.ShowWatermarkText && !string.IsNullOrWhiteSpace(cfg.WatermarkTextValue))
        {
            using var f = new Font("Segoe UI", 30f * s, FontStyle.Bold, GraphicsUnit.Pixel);
            DrawTextAt(g, cfg.WatermarkTextValue.Trim(), f, PctX(cfg.WatermarkTextX), PctY(cfg.WatermarkTextY), 215);
        }
    }

    private float PctX(double pct) => (float)(pct / 100.0 * _w);
    private float PctY(double pct) => (float)(pct / 100.0 * _h);

    private static void DrawTextAt(Graphics g, string text, Font font, float x, float y, int alpha)
    {
        float off = Math.Max(1.5f, font.Size * 0.06f);
        using var shadow = new SolidBrush(Color.FromArgb(Math.Min(190, alpha), 0, 0, 0));
        using var brush = new SolidBrush(Color.FromArgb(alpha, 255, 255, 255));
        g.DrawString(text, font, shadow, x + off, y + off);
        g.DrawString(text, font, brush, x, y);
    }

    private void DrawFrame(Graphics g, int w, int h, float s, OverlaySettings cfg)
    {
        switch (cfg.FrameMode)
        {
            case "frame1": // «Тонкая» — одна светлая линия по краю
            {
                float m = 14f * s, thick = 7f * s;
                using var pen = new Pen(Color.FromArgb(215, 255, 255, 255), thick);
                g.DrawRectangle(pen, m, m, w - 2 * m, h - 2 * m);
                break;
            }
            case "frame2": // «Двойная» — толстая внешняя + тонкая внутренняя
            {
                float m1 = 12f * s, t1 = 9f * s, m2 = 30f * s, t2 = 3.5f * s;
                using var p1 = new Pen(Color.FromArgb(225, 255, 255, 255), t1);
                using var p2 = new Pen(Color.FromArgb(170, 255, 255, 255), t2);
                g.DrawRectangle(p1, m1, m1, w - 2 * m1, h - 2 * m1);
                g.DrawRectangle(p2, m2, m2, w - 2 * m2, h - 2 * m2);
                break;
            }
            case "frame3": // «Уголки» — акцентные L-образные уголки
            {
                float m = 22f * s, len = 120f * s, th = 14f * s;
                using var br = new SolidBrush(Color.FromArgb(225, 255, 255, 255));
                // левый верхний
                g.FillRectangle(br, m, m, len, th);
                g.FillRectangle(br, m, m, th, len);
                // правый верхний
                g.FillRectangle(br, w - m - len, m, len, th);
                g.FillRectangle(br, w - m - th, m, th, len);
                // левый нижний
                g.FillRectangle(br, m, h - m - th, len, th);
                g.FillRectangle(br, m, h - m - len, th, len);
                // правый нижний
                g.FillRectangle(br, w - m - len, h - m - th, len, th);
                g.FillRectangle(br, w - m - th, h - m - len, th, len);
                break;
            }
            case "custom": // своя PNG-рамка (растягивается на весь кадр)
            {
                if (_frameImg != null)
                {
                    try
                    {
                        g.DrawImage(_frameImg, new Rectangle(0, 0, w, h));
                    }
                    catch { }
                }
                break;
            }
        }
    }

    private void CopyPixels()
    {
        if (_canvas == null) return;
        var data = _canvas.LockBits(new Rectangle(0, 0, _w, _h), ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
        try
        {
            _stride = data.Stride;
            int size = _stride * _h;
            if (_pixels.Length != size) _pixels = new byte[size];
            for (int y = 0; y < _h; y++)
                Marshal.Copy(new IntPtr((long)data.Scan0 + (long)y * _stride), _pixels, y * _stride, _stride);
        }
        finally
        {
            _canvas.UnlockBits(data);
        }
    }

    /// <summary>Список плиток 32×32, в которых есть хотя бы один пиксель с ненулевой альфой.</summary>
    private void BuildTiles()
    {
        _tiles.Clear();
        if (_pixels.Length == 0) return;
        int w = _w, h = _h, stride = _stride;
        var px = _pixels;
        for (int ty = 0; ty < h; ty += TileSize)
        {
            int yEnd = Math.Min(ty + TileSize, h);
            for (int tx = 0; tx < w; tx += TileSize)
            {
                int xEnd = Math.Min(tx + TileSize, w);
                bool any = false;
                for (int y = ty; y < yEnd && !any; y++)
                {
                    int row = y * stride;
                    for (int x = tx; x < xEnd; x++)
                    {
                        if (px[row + x * 4 + 3] != 0)
                        {
                            any = true;
                            break;
                        }
                    }
                }
                if (any) _tiles.Add(new Rectangle(tx, ty, xEnd - tx, yEnd - ty));
            }
        }
    }

    // ------------------------------------------------------------- наложение на NV12

    private unsafe void Blend(byte[] nv12, int w, int h)
    {
        if (_tiles.Count == 0 || _pixels.Length == 0) return;

        fixed (byte* pn = nv12)
        fixed (byte* pp = _pixels)
        {
            byte* yPlane = pn;
            byte* uvPlane = pn + (long)w * h;
            foreach (var r in _tiles)
            {
                int x0 = r.Left;
                int y0 = r.Top;
                int x1 = r.Right;
                int y1 = r.Bottom;
                for (int y = y0; y < y1; y++)
                {
                    byte* prow = pp + (long)y * _stride + (long)x0 * 4;
                    byte* drow = yPlane + (long)y * w;
                    for (int x = x0; x < x1; x++, prow += 4)
                    {
                        int a = prow[3];
                        if (a == 0) continue;
                        int b = prow[0], g = prow[1], rr = prow[2];
                        int inv = 255 - a;
                        int yy = ((66 * rr + 129 * g + 25 * b + 128) >> 8) + 16;
                        drow[x] = (byte)((yy * a + drow[x] * inv + 127) / 255);

                        // Хрома — по одному значению на 2×2 пикселя (левый верхний пиксель блока).
                        if (((x & 1) == 0) && ((y & 1) == 0))
                        {
                            int u = ((-38 * rr - 74 * g + 112 * b + 128) >> 8) + 128;
                            int v = ((112 * rr - 94 * g - 18 * b + 128) >> 8) + 128;
                            byte* cuv = uvPlane + (long)(y >> 1) * w + x;
                            cuv[0] = (byte)((u * a + cuv[0] * inv + 127) / 255);
                            cuv[1] = (byte)((v * a + cuv[1] * inv + 127) / 255);
                        }
                    }
                }
            }
        }
    }

    public void Dispose()
    {
        ReleaseCanvas();
        try { _frameImg?.Dispose(); } catch { }
        try { _wmImg?.Dispose(); } catch { }
        _frameImg = null;
        _wmImg = null;
    }
}
