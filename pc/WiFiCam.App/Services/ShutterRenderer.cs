using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Drawing.Text;
using System.IO;
using WiFiCam.Models;

namespace WiFiCam.Services;

/// <summary>
/// Отрисовка экрана приватной шторки: фоновая картинка (заполнить/вписать), произвольная надпись
/// (с переносом строк и автоподбором размера), таймер «сколько прошло с открытия шторки» (ЧЧ:ММ:СС)
/// и сигналограмма голоса с микрофона (3 пресета: спектр, волна, пульс; положение, размер и поворот).
/// Кадр рисуется в BGRA-холст и конвертируется в NV12 для виртуальной камеры. Без сигналограммы кадр
/// перерисовывается только при смене настроек/фона/секунды таймера; с сигналограммой — ~30 раз в секунду.
/// </summary>
public sealed class ShutterRenderer : IDisposable
{
    public const string DefaultTimerText = "00:00:00";
    private const long VisualIntervalMs = 30; // ~33 кадра/с для динамической сигналограммы

    private Bitmap? _canvas;
    private Graphics? _g;
    private int _w, _h;

    private Bitmap? _bg;          // исходная фоновая картинка
    private Bitmap? _bgScaled;    // заранее отмасштабированный фон размером кадра (быстрая отрисовка каждый кадр)
    private string _bgPath = "";
    private string _scaledKey = "";
    private long _bgStamp;

    private bool _hasCfg;
    private string _cfgText = "";
    private bool _cfgShowTimer;
    private string _cfgBgPath = "";
    private string _cfgBgMode = "";
    private string _cfgTimerText = "";
    private bool _cfgShowSig;
    private string _cfgSigPreset = "";
    private double _cfgSigX, _cfgSigY, _cfgSigSize, _cfgSigRot;
    private bool _cfgSigBackdrop = true;
    private SignalgramColors _cfgColors = new();
    private string _cfgColorsKey = "";
    private volatile bool _force = true;
    private long _lastVisualMs;

    private readonly SignalgramPainter _signalPainter = new();

    /// <summary>Форматирует прошедшее время как ЧЧ:ММ:СС (часы могут быть больше 24).</summary>
    public static string FormatElapsed(TimeSpan elapsed)
    {
        if (elapsed < TimeSpan.Zero) elapsed = TimeSpan.Zero;
        long totalHours = (long)elapsed.TotalHours;
        return $"{totalHours:00}:{elapsed.Minutes:00}:{elapsed.Seconds:00}";
    }

    /// <summary>Следующая отрисовка будет принудительной (например, шторку только что включили).</summary>
    public void Invalidate() => _force = true;

    /// <summary>
    /// Обновляет NV12-кадр экраном шторки. Возвращает true, если кадр перерисован;
    /// false — в nv12 уже лежит актуальный кадр шторки.
    /// </summary>
    public bool RenderNv12(byte[] nv12, int w, int h, ShutterSettings cfg, TimeSpan elapsed, MicrophoneMeter? meter = null)
    {
        if (!EnsureCanvas(w, h, cfg, elapsed, meter)) return false;
        ConvertCanvasToNv12(nv12, w, h);
        return true;
    }

    /// <summary>Рисует экран шторки в буфер BGRA32 (предпросмотр в настройках).</summary>
    public void RenderBgra(IntPtr dst, int dstStride, int w, int h, ShutterSettings cfg, TimeSpan elapsed, MicrophoneMeter? meter = null)
    {
        EnsureCanvas(w, h, cfg, elapsed, meter);
        CopyCanvasTo(dst, dstStride);
    }

    // ------------------------------------------------------------ кэш и перерисовка

    private bool EnsureCanvas(int w, int h, ShutterSettings cfg, TimeSpan elapsed, MicrophoneMeter? meter)
    {
        if (w <= 0 || h <= 0 || cfg == null) return false;

        string text = NormalizeText(cfg.Text);
        bool showTimer = cfg.ShowTimer;
        string bgPath = cfg.BackgroundPath ?? "";
        string bgMode = cfg.BackgroundMode == "fit" ? "fit" : "fill";
        string timerText = showTimer ? FormatElapsed(elapsed) : "";
        long bgStamp = BackgroundStamp(bgPath);
        bool showSig = cfg.ShowSignalgram;
        string sigPreset = cfg.SignalgramPreset == "wave" || cfg.SignalgramPreset == "pulse" ? cfg.SignalgramPreset : "bars";
        double sigX = cfg.SignalgramX, sigY = cfg.SignalgramY, sigSize = cfg.SignalgramSize, sigRot = cfg.SignalgramRotation;
        bool sigBackdrop = cfg.SignalgramBackdrop;
        var sigColors = (cfg.Colors ?? new SignalgramColors()).Clone();
        string sigColorsKey = sigColors.Key;

        bool force = _force;
        if (force) _force = false;
        long now = Environment.TickCount64;

        bool same = !force && _hasCfg && _canvas != null && _w == w && _h == h &&
                    _cfgText == text && _cfgShowTimer == showTimer &&
                    _cfgBgPath == bgPath && _cfgBgMode == bgMode &&
                    _cfgTimerText == timerText && _bgStamp == bgStamp &&
                    _cfgShowSig == showSig && _cfgSigPreset == sigPreset &&
                    _cfgSigX == sigX && _cfgSigY == sigY && _cfgSigSize == sigSize && _cfgSigRot == sigRot &&
                    _cfgSigBackdrop == sigBackdrop && _cfgColorsKey == sigColorsKey;
        if (same)
        {
            if (!showSig) return false;
            // Сигналограмма живая: перерисовываем не чаще ~33 раз в секунду.
            if (now - _lastVisualMs < VisualIntervalMs) return false;
        }

        _hasCfg = true;
        _cfgText = text;
        _cfgShowTimer = showTimer;
        _cfgBgPath = bgPath;
        _cfgBgMode = bgMode;
        _cfgTimerText = timerText;
        _cfgShowSig = showSig;
        _cfgSigPreset = sigPreset;
        _cfgSigX = sigX;
        _cfgSigY = sigY;
        _cfgSigSize = sigSize;
        _cfgSigRot = sigRot;
        _cfgSigBackdrop = sigBackdrop;
        _cfgColors = sigColors;
        _cfgColorsKey = sigColorsKey;
        _lastVisualMs = now;

        try
        {
            EnsureSurface(w, h);
            RenderToCanvas(w, h, meter);
        }
        catch (Exception ex)
        {
            // Любая ошибка отрисовки не должна ломать поток: показываем хотя бы чёрный кадр.
            Log.Write("ShutterRenderer error: " + ex.Message);
            try { _g?.Clear(Color.Black); } catch { }
        }
        return true;
    }

    private void EnsureSurface(int w, int h)
    {
        if (_canvas != null && _w == w && _h == h && _g != null) return;
        try { _g?.Dispose(); } catch { }
        try { _canvas?.Dispose(); } catch { }
        _w = w;
        _h = h;
        _canvas = new Bitmap(w, h, PixelFormat.Format32bppArgb);
        _g = Graphics.FromImage(_canvas);
        _g.SmoothingMode = SmoothingMode.AntiAlias;
        _g.InterpolationMode = InterpolationMode.HighQualityBicubic;
        _g.PixelOffsetMode = PixelOffsetMode.HighQuality;
        _g.TextRenderingHint = TextRenderingHint.AntiAliasGridFit;
    }

    private static string NormalizeText(string? raw)
    {
        if (string.IsNullOrEmpty(raw)) return "";
        return raw.Replace("\r\n", "\n").Replace('\r', '\n').Trim();
    }

    private static long BackgroundStamp(string path)
    {
        if (string.IsNullOrEmpty(path)) return 0;
        try
        {
            if (!File.Exists(path)) return -1;
            var fi = new FileInfo(path);
            long t = fi.LastWriteTimeUtc.Ticks;
            long stamp = (t ^ (t >> 32) ^ fi.Length) & 0x7FFFFFFFFFFFFFFFL;
            return stamp == 0 ? 1 : stamp;
        }
        catch
        {
            return -2;
        }
    }

    private void EnsureBackground(string path, long stamp)
    {
        if (_bgPath == path && _bgStamp == stamp) return;
        try { _bg?.Dispose(); } catch { }
        _bg = null;
        _bgPath = path;
        _bgStamp = stamp;
        _scaledKey = "";

        if (path.Length == 0 || stamp < 0) return;
        try
        {
            if (!File.Exists(path)) return;
            using var tmp = new Bitmap(path);
            _bg = new Bitmap(tmp);
        }
        catch
        {
            _bg = null;
        }
    }

    /// <summary>Готовит фон, уже вписанный в кадр w×h (fill/fit), чтобы каждый кадр не масштабировать картинку заново.</summary>
    private void EnsureScaledBackground(int w, int h, string bgPath, string bgMode, long bgStamp)
    {
        string key = w.ToString() + "x" + h + "|" + bgMode + "|" + bgPath + "|" + bgStamp;
        if (_bgScaled != null && _scaledKey == key) return;
        _scaledKey = key;
        try { _bgScaled?.Dispose(); } catch { }
        _bgScaled = null;
        if (_bg == null) return;
        try
        {
            var bmp = new Bitmap(w, h, PixelFormat.Format32bppPArgb);
            using (var g = Graphics.FromImage(bmp))
            {
                g.Clear(Color.Black);
                g.InterpolationMode = InterpolationMode.HighQualityBicubic;
                g.PixelOffsetMode = PixelOffsetMode.HighQuality;
                g.SmoothingMode = SmoothingMode.HighQuality;
                float iw = _bg.Width, ih = _bg.Height;
                if (iw > 0 && ih > 0)
                {
                    float scale = bgMode == "fit" ? Math.Min(w / iw, h / ih) : Math.Max(w / iw, h / ih);
                    float dw = iw * scale, dh = ih * scale;
                    float dx = (w - dw) / 2f, dy = (h - dh) / 2f;
                    using var attrs = new ImageAttributes();
                    attrs.SetWrapMode(WrapMode.TileFlipXY);
                    g.DrawImage(_bg,
                        new[] { new PointF(dx, dy), new PointF(dx + dw, dy), new PointF(dx, dy + dh) },
                        new RectangleF(0, 0, iw, ih), GraphicsUnit.Pixel, attrs);
                }
            }
            _bgScaled = bmp;
        }
        catch
        {
            _bgScaled = null;
        }
    }

    // ------------------------------------------------------------ отрисовка холста

    private void RenderToCanvas(int w, int h, MicrophoneMeter? meter)
    {
        var g = _g;
        if (g == null || _canvas == null) return;

        EnsureBackground(_cfgBgPath, _bgStamp);
        EnsureScaledBackground(w, h, _cfgBgPath, _cfgBgMode, _bgStamp);
        if (_bgScaled != null)
            g.DrawImageUnscaled(_bgScaled, 0, 0);
        else
            g.Clear(Color.Black);

        string text = _cfgText;
        bool showTimer = _cfgShowTimer;
        string timerText = _cfgTimerText;
        bool hasText = text.Length > 0;
        float s = h / 1080f;

        if (hasText || showTimer)
        {
            float marginX = w * 0.07f;
            float availW = w - marginX * 2f;
            float availH = h * 0.86f;
            float gap = 6f * s;

            using var sf = new StringFormat
            {
                Alignment = StringAlignment.Center,
                LineAlignment = StringAlignment.Center,
                Trimming = StringTrimming.None
            };

            Font? textFont = null;
            SizeF textSize = SizeF.Empty;
            if (hasText)
            {
                float size = (showTimer ? 76f : 96f) * s;
                float maxTextHeight = showTimer ? availH * 0.62f : availH;
                float minSize = Math.Max(9f, 13f * s);
                while (true)
                {
                    var f = new Font("Segoe UI", size, FontStyle.Bold, GraphicsUnit.Pixel);
                    var measured = g.MeasureString(text, f, new SizeF(availW, 100000f), sf);
                    if ((measured.Width <= availW + 0.5f && measured.Height <= maxTextHeight + 0.5f) || size <= minSize)
                    {
                        textFont = f;
                        textSize = measured;
                        break;
                    }
                    f.Dispose();
                    size *= 0.9f;
                }
            }

            Font? timerFont = null;
            SizeF timerSize = SizeF.Empty;
            if (showTimer)
            {
                float size = (hasText ? 58f : 104f) * s;
                float minSize = Math.Max(9f, 14f * s);
                while (true)
                {
                    var f = new Font("Consolas", size, FontStyle.Bold, GraphicsUnit.Pixel);
                    var measured = g.MeasureString(timerText, f, new SizeF(availW, 100000f), sf);
                    if ((measured.Width <= availW + 0.5f && measured.Height <= availH + 0.5f) || size <= minSize)
                    {
                        timerFont = f;
                        timerSize = measured;
                        break;
                    }
                    f.Dispose();
                    size *= 0.9f;
                }
            }

            try
            {
                float totalH = (hasText ? textSize.Height : 0f) + (showTimer ? timerSize.Height : 0f) +
                               (hasText && showTimer ? gap : 0f);
                float y = (h - totalH) / 2f;

                if (hasText && textFont != null)
                {
                    DrawWithShadow(g, text, textFont, new RectangleF(marginX, y, availW, textSize.Height), sf, s);
                    y += textSize.Height + (showTimer ? gap : 0f);
                }
                if (showTimer && timerFont != null)
                {
                    DrawWithShadow(g, timerText, timerFont, new RectangleF(marginX, y, availW, timerSize.Height), sf, s);
                }
            }
            finally
            {
                textFont?.Dispose();
                timerFont?.Dispose();
            }
        }

        if (_cfgShowSig)
            _signalPainter.Draw(g, w, h, _cfgSigPreset, _cfgSigX, _cfgSigY, _cfgSigSize, _cfgSigRot, meter, _cfgSigBackdrop, _cfgColors);

        g.Flush(FlushIntention.Sync);
    }

    private static void DrawWithShadow(Graphics g, string text, Font font, RectangleF rect, StringFormat sf, float s)
    {
        float off = Math.Max(1.5f, 3f * s);
        using var shadow = new SolidBrush(Color.FromArgb(210, 0, 0, 0));
        using var brush = new SolidBrush(Color.FromArgb(255, 255, 255, 255));
        // Тёмная обводка по четырём диагоналям — надпись читается на любом фоне.
        g.DrawString(text, font, shadow, new RectangleF(rect.X + off, rect.Y + off, rect.Width, rect.Height), sf);
        g.DrawString(text, font, shadow, new RectangleF(rect.X - off, rect.Y + off, rect.Width, rect.Height), sf);
        g.DrawString(text, font, shadow, new RectangleF(rect.X + off, rect.Y - off, rect.Width, rect.Height), sf);
        g.DrawString(text, font, shadow, new RectangleF(rect.X - off, rect.Y - off, rect.Width, rect.Height), sf);
        g.DrawString(text, font, brush, rect, sf);
    }

    // ------------------------------------------------------------ конвертация пикселей

    private unsafe void ConvertCanvasToNv12(byte[] nv12, int w, int h)
    {
        if (_canvas == null) return;
        var data = _canvas.LockBits(new Rectangle(0, 0, w, h), ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
        try
        {
            byte* basePtr = (byte*)data.Scan0;
            int stride = data.Stride;
            fixed (byte* dst = nv12)
            {
                byte* yPlane = dst;
                byte* uvPlane = dst + (long)w * h;

                for (int y = 0; y < h; y++)
                {
                    byte* row = basePtr + (long)y * stride;
                    byte* yRow = yPlane + (long)y * w;
                    for (int x = 0; x < w; x++)
                    {
                        int b = row[x * 4], g = row[x * 4 + 1], r = row[x * 4 + 2];
                        yRow[x] = (byte)(((66 * r + 129 * g + 25 * b + 128) >> 8) + 16);
                    }
                }

                // NV12: чередующиеся U,V на каждый блок 2×2 (усредняем пиксели блока — меньше «мыла» на цветном фоне).
                for (int y = 0; y < h; y += 2)
                {
                    byte* r0 = basePtr + (long)y * stride;
                    byte* r1 = r0 + stride;
                    byte* uvRow = uvPlane + (long)(y >> 1) * w;
                    for (int x = 0; x < w; x += 2)
                    {
                        int i0 = x * 4, i1 = i0 + 4;
                        int b = (r0[i0] + r0[i1] + r1[i0] + r1[i1] + 2) >> 2;
                        int g = (r0[i0 + 1] + r0[i1 + 1] + r1[i0 + 1] + r1[i1 + 1] + 2) >> 2;
                        int r = (r0[i0 + 2] + r0[i1 + 2] + r1[i0 + 2] + r1[i1 + 2] + 2) >> 2;
                        uvRow[x] = (byte)(((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128);
                        uvRow[x + 1] = (byte)(((112 * r - 94 * g - 18 * b + 128) >> 8) + 128);
                    }
                }
            }
        }
        finally
        {
            _canvas.UnlockBits(data);
        }
    }

    private unsafe void CopyCanvasTo(IntPtr dst, int dstStride)
    {
        if (_canvas == null || dst == IntPtr.Zero) return;
        var data = _canvas.LockBits(new Rectangle(0, 0, _w, _h), ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
        try
        {
            int rowBytes = _w * 4;
            if (dstStride < rowBytes) rowBytes = dstStride;
            for (int y = 0; y < _h; y++)
            {
                byte* src = (byte*)data.Scan0 + (long)y * data.Stride;
                byte* d = (byte*)dst + (long)y * dstStride;
                Buffer.MemoryCopy(src, d, rowBytes, rowBytes);
            }
        }
        finally
        {
            _canvas.UnlockBits(data);
        }
    }

    public void Dispose()
    {
        try { _g?.Dispose(); } catch { }
        try { _canvas?.Dispose(); } catch { }
        try { _bg?.Dispose(); } catch { }
        try { _bgScaled?.Dispose(); } catch { }
        _g = null;
        _canvas = null;
        _bg = null;
        _bgScaled = null;
    }
}
