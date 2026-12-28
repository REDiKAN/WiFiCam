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
    private volatile bool _force = true;
    private long _lastVisualMs;

    private readonly float[] _bandsScratch = new float[MicrophoneMeter.BandCount];
    private readonly float[] _waveScratch = new float[MicrophoneMeter.WaveCount];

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

        bool force = _force;
        if (force) _force = false;
        long now = Environment.TickCount64;

        bool same = !force && _hasCfg && _canvas != null && _w == w && _h == h &&
                    _cfgText == text && _cfgShowTimer == showTimer &&
                    _cfgBgPath == bgPath && _cfgBgMode == bgMode &&
                    _cfgTimerText == timerText && _bgStamp == bgStamp &&
                    _cfgShowSig == showSig && _cfgSigPreset == sigPreset &&
                    _cfgSigX == sigX && _cfgSigY == sigY && _cfgSigSize == sigSize && _cfgSigRot == sigRot;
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
            DrawSignalgram(g, w, h, meter, s);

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

    // ------------------------------------------------------------ сигналограмма голоса

    private void DrawSignalgram(Graphics g, int w, int h, MicrophoneMeter? meter, float s)
    {
        float widthPx = (float)(_cfgSigSize / 100.0 * w);
        if (widthPx < 16f) widthPx = 16f;
        float cx = (float)(_cfgSigX / 100.0 * w);
        float cy = (float)(_cfgSigY / 100.0 * h);

        float sw, sh;
        switch (_cfgSigPreset)
        {
            case "pulse":
                sw = widthPx * 0.5f;
                sh = sw;
                break;
            case "wave":
                sw = widthPx;
                sh = Math.Max(16f, widthPx * 0.28f);
                break;
            default:
                sw = widthPx;
                sh = Math.Max(16f, widthPx * 0.32f);
                break;
        }

        Array.Clear(_bandsScratch, 0, _bandsScratch.Length);
        Array.Clear(_waveScratch, 0, _waveScratch.Length);
        float level = 0f;
        if (meter != null)
        {
            try
            {
                meter.CopyBands(_bandsScratch);
                meter.CopyWave(_waveScratch);
                level = meter.Level;
            }
            catch { }
        }

        var state = g.Save();
        try
        {
            // Сначала поворот вокруг центра сигналограммы, затем перенос в точку (cx, cy).
            g.RotateTransform((float)_cfgSigRot, MatrixOrder.Append);
            g.TranslateTransform(cx, cy, MatrixOrder.Append);
            switch (_cfgSigPreset)
            {
                case "wave":
                    DrawWave(g, sw, sh, _waveScratch, s);
                    break;
                case "pulse":
                    DrawPulse(g, sw, _bandsScratch, level);
                    break;
                default:
                    DrawBars(g, sw, sh, _bandsScratch);
                    break;
            }
        }
        catch (Exception ex)
        {
            Log.Write("Signalgram draw error: " + ex.Message);
        }
        finally
        {
            g.Restore(state);
        }
    }

    private static void FillRoundedRect(Graphics g, Brush brush, RectangleF r, float radius)
    {
        if (r.Width <= 0 || r.Height <= 0) return;
        float d = Math.Min(radius * 2f, Math.Min(r.Width, r.Height));
        if (d <= 0.5f)
        {
            g.FillRectangle(brush, r);
            return;
        }
        using var path = new GraphicsPath();
        path.AddArc(r.X, r.Y, d, d, 180, 90);
        path.AddArc(r.Right - d, r.Y, d, d, 270, 90);
        path.AddArc(r.Right - d, r.Bottom - d, d, d, 0, 90);
        path.AddArc(r.X, r.Bottom - d, d, d, 90, 90);
        path.CloseFigure();
        g.FillPath(brush, path);
    }

    /// <summary>Пресет «Спектр»: 20 столбиков по частотам, растут снизу вверх, градиент фиолетовый → голубой.</summary>
    private static void DrawBars(Graphics g, float w, float h, float[] bands)
    {
        float pad = Math.Max(5f, w * 0.025f);
        using (var bg = new SolidBrush(Color.FromArgb(100, 0, 0, 0)))
            FillRoundedRect(g, bg, new RectangleF(-w / 2f - pad, -h / 2f - pad, w + 2 * pad, h + 2 * pad), h * 0.22f);

        int n = bands.Length;
        float slot = w / n;
        float barW = Math.Max(2f, slot * 0.62f);
        float minH = Math.Max(2f, h * 0.035f);
        using var fill = new LinearGradientBrush(new RectangleF(-w / 2f, -h / 2f, w, h),
            Color.FromArgb(255, 176, 150, 255), Color.FromArgb(255, 84, 226, 255), LinearGradientMode.Vertical);
        for (int i = 0; i < n; i++)
        {
            float v = Math.Clamp(bands[i], 0f, 1f);
            float bh = minH + (h - minH) * v;
            float x = -w / 2f + i * slot + (slot - barW) / 2f;
            float y = h / 2f - bh;
            FillRoundedRect(g, fill, new RectangleF(x, y, barW, bh), barW / 2f);
        }
    }

    /// <summary>Пресет «Волна»: осциллограмма последних отсчётов с мягким свечением и осевой линией.</summary>
    private static void DrawWave(Graphics g, float w, float h, float[] wave, float s)
    {
        float pad = Math.Max(5f, w * 0.025f);
        using (var bg = new SolidBrush(Color.FromArgb(100, 0, 0, 0)))
            FillRoundedRect(g, bg, new RectangleF(-w / 2f - pad, -h / 2f - pad, w + 2 * pad, h + 2 * pad), h * 0.30f);

        using (var mid = new Pen(Color.FromArgb(70, 255, 255, 255), Math.Max(1f, h * 0.015f)))
            g.DrawLine(mid, -w / 2f, 0f, w / 2f, 0f);

        int n = wave.Length;
        if (n < 2) return;
        var pts = new PointF[n];
        float amp = h * 0.44f;
        for (int i = 0; i < n; i++)
        {
            float x = -w / 2f + w * i / (n - 1);
            float v = Math.Clamp(wave[i] * 2.8f, -1f, 1f);
            pts[i] = new PointF(x, -v * amp);
        }

        float thick = Math.Max(2f, h * 0.055f);
        using (var glow = new Pen(Color.FromArgb(75, 96, 225, 255), thick * 2.4f))
        {
            glow.LineJoin = LineJoin.Round;
            glow.StartCap = LineCap.Round;
            glow.EndCap = LineCap.Round;
            g.DrawLines(glow, pts);
        }
        using (var pen = new Pen(Color.FromArgb(255, 235, 248, 255), thick))
        {
            pen.LineJoin = LineJoin.Round;
            pen.StartCap = LineCap.Round;
            pen.EndCap = LineCap.Round;
            g.DrawLines(pen, pts);
        }
    }

    /// <summary>Пресет «Пульс»: радиальные столбики по кругу (чередование голубого и сиреневого) и пульсирующий центр.</summary>
    private static void DrawPulse(Graphics g, float diameter, float[] bands, float level)
    {
        float r = diameter / 2f;
        using (var bg = new SolidBrush(Color.FromArgb(100, 0, 0, 0)))
            g.FillEllipse(bg, -r, -r, diameter, diameter);

        float r0 = r * 0.50f;
        float maxLen = r * 0.36f;
        float thick = Math.Max(2f, r * 0.10f);
        using (var penCyan = new Pen(Color.FromArgb(255, 104, 228, 255), thick) { StartCap = LineCap.Round, EndCap = LineCap.Round })
        using (var penViolet = new Pen(Color.FromArgb(255, 190, 160, 255), thick) { StartCap = LineCap.Round, EndCap = LineCap.Round })
        using (var baseRing = new Pen(Color.FromArgb(85, 255, 255, 255), Math.Max(1f, r * 0.02f)))
        {
            g.DrawEllipse(baseRing, -r0, -r0, r0 * 2f, r0 * 2f);
            int n = bands.Length;
            for (int i = 0; i < n; i++)
            {
                double a = -Math.PI / 2 + 2 * Math.PI * i / n;
                float cos = (float)Math.Cos(a), sin = (float)Math.Sin(a);
                float v = Math.Clamp(bands[i], 0f, 1f);
                float len = r * 0.05f + maxLen * v;
                g.DrawLine(i % 2 == 0 ? penCyan : penViolet, r0 * cos, r0 * sin, (r0 + len) * cos, (r0 + len) * sin);
            }
        }

        float cr = r * (0.20f + 0.10f * Math.Clamp(level, 0f, 1f));
        using (var core = new SolidBrush(Color.FromArgb(205, 104, 228, 255)))
        using (var ring = new Pen(Color.FromArgb(235, 255, 255, 255), Math.Max(1.5f, r * 0.025f)))
        {
            g.FillEllipse(core, -cr, -cr, cr * 2f, cr * 2f);
            g.DrawEllipse(ring, -cr, -cr, cr * 2f, cr * 2f);
        }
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
