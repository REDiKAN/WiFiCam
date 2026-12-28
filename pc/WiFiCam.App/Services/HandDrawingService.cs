using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Drawing.Text;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using WiFiCam.Models;

namespace WiFiCam.Services;

/// <summary>Отрезок рисунка в нормализованных координатах кадра (0..1).</summary>
public readonly record struct DrawStroke(PointF A, PointF B);

/// <summary>Снимок состояния рисунка для отрисовки в конвейере (без блокировок).</summary>
public sealed class DrawingLayer
{
    public long Version;
    public DrawStroke[] Strokes = Array.Empty<DrawStroke>();
    public PointF? Pending;
    public PointF? Pointer;
    public bool Pinched;
}

/// <summary>
/// Рисует отрезки и предпросмотр линии на прозрачном BGRA-холсте размером с кадр и накладывает на NV12
/// только плитки 32×32, в которых есть непрозрачные пиксели (как OverlayRenderer).
/// </summary>
public sealed class DrawingRenderer : IDisposable
{
    private const int TileSize = 32;

    private Bitmap? _canvas;
    private Graphics? _g;
    private int _w, _h;
    private byte[] _pixels = Array.Empty<byte>();
    private int _stride;
    private readonly List<Rectangle> _tiles = new();
    private long _lastVersion = -1;
    private string _colorKey = "";
    private double _thickKey = -1;

    public void RenderAndBlend(byte[] nv12, int w, int h, DrawingLayer layer, string colorHex, double thickness)
    {
        if (w <= 0 || h <= 0) return;
        bool hasContent = layer.Strokes.Length > 0 || layer.Pending.HasValue || layer.Pointer.HasValue;
        if (!hasContent)
        {
            _tiles.Clear();
            return;
        }

        bool cfgChanged = _canvas == null || _w != w || _h != h ||
                          _colorKey != colorHex || Math.Abs(_thickKey - thickness) > 0.0001;
        if (cfgChanged || layer.Version != _lastVersion)
        {
            RenderCanvas(w, h, layer, colorHex, thickness);
            _lastVersion = layer.Version;
            _colorKey = colorHex;
            _thickKey = thickness;
        }
        if (_tiles.Count > 0)
            Blend(nv12, w, h);
    }

    private void EnsureSurface(int w, int h)
    {
        if (_canvas != null && _g != null && _w == w && _h == h) return;
        try { _g?.Dispose(); } catch { }
        try { _canvas?.Dispose(); } catch { }
        _w = w;
        _h = h;
        _canvas = new Bitmap(w, h, PixelFormat.Format32bppArgb);
        _g = Graphics.FromImage(_canvas);
        _g.SmoothingMode = SmoothingMode.AntiAlias;
        _g.PixelOffsetMode = PixelOffsetMode.HighQuality;
        _g.TextRenderingHint = TextRenderingHint.AntiAliasGridFit;
        _pixels = Array.Empty<byte>();
        _stride = 0;
        _tiles.Clear();
    }

    private static Color ParseColor(string? hex)
    {
        string s = (hex ?? "").Trim().TrimStart('#');
        if (s.Length == 6 && uint.TryParse(s, NumberStyles.HexNumber, CultureInfo.InvariantCulture, out uint v))
            return Color.FromArgb(255, (int)((v >> 16) & 0xFF), (int)((v >> 8) & 0xFF), (int)(v & 0xFF));
        s = DrawingSettings.DefaultColor.TrimStart('#');
        uint f = uint.Parse(s, NumberStyles.HexNumber, CultureInfo.InvariantCulture);
        return Color.FromArgb(255, (int)((f >> 16) & 0xFF), (int)((f >> 8) & 0xFF), (int)(f & 0xFF));
    }

    private void RenderCanvas(int w, int h, DrawingLayer layer, string colorHex, double thickness)
    {
        EnsureSurface(w, h);
        var g = _g!;
        var canvas = _canvas!;
        g.Clear(Color.Transparent);

        var color = ParseColor(colorHex);
        float thick = Math.Max(2f, (float)(Math.Clamp(thickness, 2, 24) * h / 1080.0));
        float darkW = thick + Math.Max(2f, thick * 0.5f);

        if (layer.Strokes.Length > 0)
        {
            using var darkPen = new Pen(Color.FromArgb(85, 0, 0, 0), darkW)
            {
                StartCap = LineCap.Round, EndCap = LineCap.Round, LineJoin = LineJoin.Round
            };
            foreach (var s in layer.Strokes)
            {
                var a = new PointF(s.A.X * w, s.A.Y * h);
                var b = new PointF(s.B.X * w, s.B.Y * h);
                g.DrawLine(darkPen, a, b);
            }
            using var pen = new Pen(color, thick)
            {
                StartCap = LineCap.Round, EndCap = LineCap.Round, LineJoin = LineJoin.Round
            };
            foreach (var s in layer.Strokes)
            {
                var a = new PointF(s.A.X * w, s.A.Y * h);
                var b = new PointF(s.B.X * w, s.B.Y * h);
                g.DrawLine(pen, a, b);
            }
        }

        // Точка-якорь и пунктирный предпросмотр будущей линии
        if (layer.Pending is PointF pend)
        {
            var p = new PointF(pend.X * w, pend.Y * h);
            if (layer.Pointer is PointF ptr0)
            {
                var q = new PointF(ptr0.X * w, ptr0.Y * h);
                using var dash = new Pen(Color.FromArgb(185, color), Math.Max(2f, thick * 0.8f))
                {
                    StartCap = LineCap.Round, EndCap = LineCap.Round, DashStyle = DashStyle.Dash, DashPattern = new[] { 2.2f, 1.6f }
                };
                g.DrawLine(dash, p, q);
            }
            float r = Math.Max(4f, thick * 1.0f);
            using var fill = new SolidBrush(color);
            using var outline = new Pen(Color.FromArgb(235, 255, 255, 255), Math.Max(1.5f, thick * 0.25f));
            g.FillEllipse(fill, p.X - r, p.Y - r, r * 2, r * 2);
            g.DrawEllipse(outline, p.X - r, p.Y - r, r * 2, r * 2);
        }

        // Курсор руки (центр трёх ближайших кончиков пальцев)
        if (layer.Pointer is PointF ptr)
        {
            var q = new PointF(ptr.X * w, ptr.Y * h);
            float r = Math.Max(4f, thick * 0.95f);
            using var fill = new SolidBrush(Color.FromArgb(layer.Pinched ? 230 : 110, color));
            using var outline = new Pen(Color.FromArgb(235, 255, 255, 255), Math.Max(1.5f, thick * 0.25f));
            g.FillEllipse(fill, q.X - r, q.Y - r, r * 2, r * 2);
            g.DrawEllipse(outline, q.X - r, q.Y - r, r * 2, r * 2);
        }

        g.Flush(FlushIntention.Sync);

        var data = canvas.LockBits(new Rectangle(0, 0, w, h), ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
        try
        {
            _stride = data.Stride;
            int size = _stride * h;
            if (_pixels.Length != size) _pixels = new byte[size];
            for (int y = 0; y < h; y++)
                Marshal.Copy(new IntPtr((long)data.Scan0 + (long)y * _stride), _pixels, y * _stride, _stride);
        }
        finally
        {
            canvas.UnlockBits(data);
        }
        BuildTiles();
    }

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
                int x0 = r.Left, y0 = r.Top, x1 = r.Right, y1 = r.Bottom;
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
        try { _g?.Dispose(); } catch { }
        try { _canvas?.Dispose(); } catch { }
        _g = null;
        _canvas = null;
        _pixels = Array.Empty<byte>();
        _tiles.Clear();
    }
}

/// <summary>
/// Рисование жестами «три пальца вместе»: фоновый поток распознаёт кисть на кадре (HandGestureRecognizer),
/// первое схлопывание трёх пальцев ставит точку, второе — соединяет её линией с новой точкой.
/// Готовые отрезки и предпросмотр накладываются на кадр в VideoPipeline (превью, виртуальная камера,
/// снимок, запись); при включённой шторке не рисуются. Состояние рисунка хранится в памяти до очистки.
/// </summary>
public sealed class HandDrawingService : IDisposable
{
    private const float CloseFactor = 0.32f;   // порог «три кончика вместе» (доля длины ладони)
    private const float ReleaseFactor = 0.46f; // порог разжатия (гистерезис)
    private const int CloseFrames = 2;         // сколько кадров подряд нужно для срабатывания
    private const int OpenFrames = 2;
    private static readonly int[] TipIdx = { 4, 8, 12, 16, 20 };

    private readonly VideoPipeline _pipeline;
    private readonly HandGestureRecognizer _recognizer = new();
    private readonly DrawingRenderer _renderer = new();
    private readonly object _sync = new();
    private Thread? _thread;
    private volatile bool _run = true;
    private volatile bool _enabled;
    private string _colorHex = DrawingSettings.DefaultColor;
    private double _thickness = 8;

    private readonly List<DrawStroke> _strokes = new();
    private PointF? _pending;
    private PointF? _pointer;
    private bool _pinched;
    private long _version;
    private string _status = "Рисование выключено";

    private bool _modelLoaded, _modelFailed;
    private bool _lastHandVisible;
    private int _closeCount, _openCount, _lostFrames;

    public HandDrawingService(VideoPipeline pipeline)
    {
        _pipeline = pipeline;
        _thread = new Thread(Loop) { IsBackground = true, Name = "WiFiCamHandDrawing" };
        _thread.Start();
    }

    public bool Enabled => _enabled;

    public string Status
    {
        get { lock (_sync) return _status; }
    }

    public int StrokeCount
    {
        get { lock (_sync) return _strokes.Count; }
    }

    public void SetEnabled(bool enabled)
    {
        lock (_sync)
        {
            if (_enabled == enabled) return;
            _enabled = enabled;
            if (!enabled)
            {
                _pending = null;
                _pointer = null;
                _pinched = false;
                _closeCount = _openCount = _lostFrames = 0;
                _version++;
                _status = "Рисование выключено";
            }
            else
            {
                _status = _modelLoaded ? "Модель загружена" : (_modelFailed ? _status : "Загрузка модели…");
            }
        }
    }

    public void SetStyle(string colorHex, double thickness)
    {
        lock (_sync)
        {
            _colorHex = colorHex;
            _thickness = thickness;
        }
    }

    public void Undo()
    {
        lock (_sync)
        {
            if (_pending != null) _pending = null;
            else if (_strokes.Count > 0) _strokes.RemoveAt(_strokes.Count - 1);
            _version++;
        }
    }

    public void Clear()
    {
        lock (_sync)
        {
            _strokes.Clear();
            _pending = null;
            _version++;
        }
    }

    /// <summary>Накладывает рисунок на итоговый NV12-кадр (вызывается из VideoPipeline после оверлеев и Ч/Б).</summary>
    public void ApplyToFrame(byte[] nv12, int w, int h)
    {
        DrawingLayer layer;
        string color;
        double thick;
        lock (_sync)
        {
            if (!_enabled) return;
            if (_strokes.Count == 0 && _pending == null && _pointer == null) return;
            layer = new DrawingLayer
            {
                Version = _version,
                Strokes = _strokes.Count > 0 ? _strokes.ToArray() : Array.Empty<DrawStroke>(),
                Pending = _pending,
                Pointer = _pointer,
                Pinched = _pinched
            };
            color = _colorHex;
            thick = _thickness;
        }
        _renderer.RenderAndBlend(nv12, w, h, layer, color, thick);
    }

    // ------------------------------------------------------------ фоновый цикл распознавания

    private void Loop()
    {
        while (_run)
        {
            if (!_enabled)
            {
                _pinched = false;
                _closeCount = _openCount = _lostFrames = 0;
                _lastHandVisible = false;
                Thread.Sleep(60);
                continue;
            }

            if (!_modelLoaded && !_modelFailed)
            {
                SetStatus("Загрузка модели…");
                try
                {
                    string modelsDir = Path.Combine(AppContext.BaseDirectory, "Models");
                    _recognizer.Load(modelsDir);
                    _modelLoaded = true;
                    SetStatus("Модель загружена");
                }
                catch (Exception ex)
                {
                    _modelFailed = true;
                    Log.Write("HandDrawing model load error: " + ex.Message);
                    SetStatus("Ошибка модели распознавания рук: " + ex.Message);
                    Thread.Sleep(500);
                    continue;
                }
            }

            if (_modelLoaded && !_pipeline.Shutter)
            {
                try
                {
                    if (_pipeline.TryGetSnapshot(out byte[] bgra, out int w, out int h) && w > 0 && h > 0)
                        UpdateGesture(_recognizer.Detect(bgra, w, h));
                    else
                        UpdateGesture(null);
                }
                catch (Exception ex)
                {
                    Log.Write("HandDrawing error: " + ex.Message);
                    Thread.Sleep(250);
                }
            }
            Thread.Sleep(55);
        }
    }

    private void SetStatus(string status)
    {
        lock (_sync) _status = status;
    }

    private void UpdateGesture(HandResult? hand)
    {
        if (hand == null)
        {
            _lostFrames++;
            _closeCount = 0;
            _openCount = 0;
            if (_pinched && _lostFrames >= 4) _pinched = false;
            lock (_sync)
            {
                if (!_enabled) return;
                if (_lostFrames >= 6 && _pointer != null)
                {
                    _pointer = null;
                    _version++;
                }
                if (_lastHandVisible)
                {
                    _lastHandVisible = false;
                    _status = "Рука не найдена";
                }
            }
            return;
        }

        _lostFrames = 0;
        Span<float> tx = stackalloc float[5];
        Span<float> ty = stackalloc float[5];
        for (int k = 0; k < 5; k++)
        {
            int id = TipIdx[k];
            tx[k] = hand.X[id];
            ty[k] = hand.Y[id];
        }

        // Три ближайших кончика пальцев: минимизируем максимальное попарное расстояние в тройке
        float bestMax = float.MaxValue;
        int bi = 0, bj = 1, bk = 2;
        for (int i = 0; i < 5; i++)
        {
            for (int j = i + 1; j < 5; j++)
            {
                float dij = Dist(tx[i], ty[i], tx[j], ty[j]);
                for (int k = j + 1; k < 5; k++)
                {
                    float m = Math.Max(dij, Math.Max(Dist(tx[i], ty[i], tx[k], ty[k]), Dist(tx[j], ty[j], tx[k], ty[k])));
                    if (m < bestMax)
                    {
                        bestMax = m;
                        bi = i; bj = j; bk = k;
                    }
                }
            }
        }

        float handSpan = Math.Max(1f, Math.Max(Dist(hand.X[0], hand.Y[0], hand.X[9], hand.Y[9]),
            Dist(hand.X[5], hand.Y[5], hand.X[17], hand.Y[17])));
        bool closed = _pinched ? bestMax < ReleaseFactor * handSpan : bestMax < CloseFactor * handSpan;
        if (closed)
        {
            _openCount = 0;
            _closeCount = Math.Min(CloseFrames + 1, _closeCount + 1);
        }
        else
        {
            _closeCount = 0;
            _openCount = Math.Min(OpenFrames + 1, _openCount + 1);
        }

        bool toggled = false;
        if (!_pinched && _closeCount >= CloseFrames)
        {
            _pinched = true;
            toggled = true;
        }
        else if (_pinched && _openCount >= OpenFrames)
        {
            _pinched = false;
        }

        float cx = (tx[bi] + tx[bj] + tx[bk]) / 3f;
        float cy = (ty[bi] + ty[bj] + ty[bk]) / 3f;
        var p = new PointF(Math.Clamp(cx / hand.ImageW, 0f, 1f), Math.Clamp(cy / hand.ImageH, 0f, 1f));

        lock (_sync)
        {
            if (!_enabled) return;
            _pointer = p;
            if (toggled)
            {
                if (_pending == null)
                {
                    _pending = p;
                }
                else
                {
                    if (_strokes.Count >= 500) _strokes.RemoveAt(0);
                    _strokes.Add(new DrawStroke(_pending.Value, p));
                    _pending = null;
                }
            }
            _version++;
            if (!_lastHandVisible)
            {
                _lastHandVisible = true;
                _status = "Рука найдена";
            }
        }
    }

    private static float Dist(float x1, float y1, float x2, float y2)
    {
        float dx = x1 - x2, dy = y1 - y2;
        return MathF.Sqrt(dx * dx + dy * dy);
    }

    public void Dispose()
    {
        _run = false;
        try { _thread?.Join(3000); } catch { }
        _thread = null;
        try { _recognizer.Dispose(); } catch { }
        try { _renderer.Dispose(); } catch { }
    }
}
