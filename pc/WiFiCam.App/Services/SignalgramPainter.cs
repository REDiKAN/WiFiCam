using System.Drawing;
using System.Drawing.Drawing2D;
using System.Globalization;
using WiFiCam.Models;

namespace WiFiCam.Services;

/// <summary>
/// Отрисовка сигналограммы голоса (общая для экрана шторки и для наложения поверх обычного видео):
/// три пресета — «Спектр» (столбики по частотам), «Волна» (осциллограмма), «Пульс» (радиальные столбики
/// по кругу с пульсирующим центром). Координаты — проценты кадра, размер — % ширины кадра, поворот — градусы.
/// </summary>
public sealed class SignalgramPainter
{
    private readonly float[] _bands = new float[MicrophoneMeter.BandCount];
    private readonly float[] _wave = new float[MicrophoneMeter.WaveCount];
    private static readonly SignalgramColors DefaultColors = new();

    public static (float W, float H, float Pad) WidgetSize(int frameW, string? preset, double sizePct)
    {
        float widthPx = (float)(sizePct / 100.0 * frameW);
        if (widthPx < 16f) widthPx = 16f;
        float sw, sh;
        switch (preset)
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
        float pad = Math.Max(5f, sw * 0.025f);
        return (sw, sh, pad);
    }

    /// <summary>Прямоугольник в координатах кадра, в который вписывается сигналограмма с учётом поворота и подложки.</summary>
    public static RectangleF ComputeBounds(int frameW, int frameH, string? preset, double xPct, double yPct, double sizePct, double rotation)
    {
        var (sw, sh, pad) = WidgetSize(frameW, preset, sizePct);
        float cx = (float)(xPct / 100.0 * frameW);
        float cy = (float)(yPct / 100.0 * frameH);
        float halfW = sw / 2f + pad + 3f;
        float halfH = sh / 2f + pad + 3f;
        double rad = rotation * Math.PI / 180.0;
        float c = (float)Math.Abs(Math.Cos(rad));
        float s = (float)Math.Abs(Math.Sin(rad));
        float bw = 2f * (halfW * c + halfH * s);
        float bh = 2f * (halfW * s + halfH * c);
        return new RectangleF(cx - bw / 2f, cy - bh / 2f, bw, bh);
    }

    /// <summary>Рисует сигналограмму на Graphics (координаты кадра frameW×frameH).</summary>
    public void Draw(Graphics g, int frameW, int frameH, string? preset, double xPct, double yPct,
        double sizePct, double rotation, MicrophoneMeter? meter, bool backdrop = true, SignalgramColors? colors = null)
    {
        colors ??= DefaultColors;
        var (sw, sh, _) = WidgetSize(frameW, preset, sizePct);
        float cx = (float)(xPct / 100.0 * frameW);
        float cy = (float)(yPct / 100.0 * frameH);

        Array.Clear(_bands, 0, _bands.Length);
        Array.Clear(_wave, 0, _wave.Length);
        float level = 0f;
        if (meter != null)
        {
            try
            {
                meter.CopyBands(_bands);
                meter.CopyWave(_wave);
                level = meter.Level;
            }
            catch { }
        }

        var state = g.Save();
        try
        {
            // Сначала поворот вокруг центра сигналограммы, затем перенос в точку (cx, cy).
            g.RotateTransform((float)rotation, MatrixOrder.Append);
            g.TranslateTransform(cx, cy, MatrixOrder.Append);
            switch (preset)
            {
                case "wave":
                    DrawWave(g, sw, sh, _wave, backdrop,
                        ParseColor(colors.WaveLine, SignalgramColors.DefaultWaveLine),
                        ParseColor(colors.WaveGlow, SignalgramColors.DefaultWaveGlow));
                    break;
                case "pulse":
                    DrawPulse(g, sw, _bands, level, backdrop,
                        ParseColor(colors.PulsePrimary, SignalgramColors.DefaultPulsePrimary),
                        ParseColor(colors.PulseSecondary, SignalgramColors.DefaultPulseSecondary));
                    break;
                default:
                    DrawBars(g, sw, sh, _bands, backdrop,
                        ParseColor(colors.SpectrumTop, SignalgramColors.DefaultSpectrumTop),
                        ParseColor(colors.SpectrumBottom, SignalgramColors.DefaultSpectrumBottom));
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

    private static Color ParseColor(string? hex, string fallback)
    {
        string h = hex ?? fallback;
        string s = h.Trim().TrimStart('#');
        if (s.Length == 6 && uint.TryParse(s, NumberStyles.HexNumber, CultureInfo.InvariantCulture, out uint v))
            return Color.FromArgb(255, (int)((v >> 16) & 0xFF), (int)((v >> 8) & 0xFF), (int)(v & 0xFF));
        s = fallback.TrimStart('#');
        uint fv = uint.Parse(s, NumberStyles.HexNumber, CultureInfo.InvariantCulture);
        return Color.FromArgb(255, (int)((fv >> 16) & 0xFF), (int)((fv >> 8) & 0xFF), (int)(fv & 0xFF));
    }

    /// <summary>Пресет «Спектр»: 20 столбиков по частотам, растут снизу вверх, градиент top → bottom.</summary>
    private static void DrawBars(Graphics g, float w, float h, float[] bands, bool backdrop, Color topColor, Color bottomColor)
    {
        float pad = Math.Max(5f, w * 0.025f);
        if (backdrop)
        {
            using var bg = new SolidBrush(Color.FromArgb(100, 0, 0, 0));
            FillRoundedRect(g, bg, new RectangleF(-w / 2f - pad, -h / 2f - pad, w + 2 * pad, h + 2 * pad), h * 0.22f);
        }

        int n = bands.Length;
        float slot = w / n;
        float barW = Math.Max(2f, slot * 0.62f);
        float minH = Math.Max(2f, h * 0.035f);
        using var fill = new LinearGradientBrush(new RectangleF(-w / 2f, -h / 2f, w, h),
            Color.FromArgb(255, topColor), Color.FromArgb(255, bottomColor), LinearGradientMode.Vertical);
        for (int i = 0; i < n; i++)
        {
            float v = Math.Clamp(bands[i], 0f, 1f);
            float bh = minH + (h - minH) * v;
            float x = -w / 2f + i * slot + (slot - barW) / 2f;
            float y = h / 2f - bh;
            FillRoundedRect(g, fill, new RectangleF(x, y, barW, bh), barW / 2f);
        }
    }

    /// <summary>Пресет «Волна»: осциллограмма последних отсчётов со свечением и осевой линией.</summary>
    private static void DrawWave(Graphics g, float w, float h, float[] wave, bool backdrop, Color lineColor, Color glowColor)
    {
        float pad = Math.Max(5f, w * 0.025f);
        if (backdrop)
        {
            using var bg = new SolidBrush(Color.FromArgb(100, 0, 0, 0));
            FillRoundedRect(g, bg, new RectangleF(-w / 2f - pad, -h / 2f - pad, w + 2 * pad, h + 2 * pad), h * 0.30f);
        }

        using (var mid = new Pen(Color.FromArgb(70, lineColor), Math.Max(1f, h * 0.015f)))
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
        using (var glow = new Pen(Color.FromArgb(80, glowColor), thick * 2.4f))
        {
            glow.LineJoin = LineJoin.Round;
            glow.StartCap = LineCap.Round;
            glow.EndCap = LineCap.Round;
            g.DrawLines(glow, pts);
        }
        using (var pen = new Pen(Color.FromArgb(255, lineColor), thick))
        {
            pen.LineJoin = LineJoin.Round;
            pen.StartCap = LineCap.Round;
            pen.EndCap = LineCap.Round;
            g.DrawLines(pen, pts);
        }
    }

    /// <summary>Пресет «Пульс»: радиальные столбики по кругу (чередование primary и secondary) и пульсирующий центр.</summary>
    private static void DrawPulse(Graphics g, float diameter, float[] bands, float level, bool backdrop, Color primaryColor, Color secondaryColor)
    {
        float r = diameter / 2f;
        if (backdrop)
        {
            using var bg = new SolidBrush(Color.FromArgb(100, 0, 0, 0));
            g.FillEllipse(bg, -r, -r, diameter, diameter);
        }

        float r0 = r * 0.50f;
        float maxLen = r * 0.36f;
        float thick = Math.Max(2f, r * 0.10f);
        using (var penCyan = new Pen(Color.FromArgb(255, primaryColor), thick) { StartCap = LineCap.Round, EndCap = LineCap.Round })
        using (var penViolet = new Pen(Color.FromArgb(255, secondaryColor), thick) { StartCap = LineCap.Round, EndCap = LineCap.Round })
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
        using (var core = new SolidBrush(Color.FromArgb(205, primaryColor)))
        using (var ring = new Pen(Color.FromArgb(235, 255, 255, 255), Math.Max(1.5f, r * 0.025f)))
        {
            g.FillEllipse(core, -cr, -cr, cr * 2f, cr * 2f);
            g.DrawEllipse(ring, -cr, -cr, cr * 2f, cr * 2f);
        }
    }
}
