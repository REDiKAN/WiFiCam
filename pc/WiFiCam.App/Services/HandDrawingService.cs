using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Drawing.Text;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using WiFiCam.Models;

namespace WiFiCam.Services;

/// <summary>Снимок состояния рисунка для отрисовки в конвейере (переиспользуется, без аллокаций на кадр).</summary>
public sealed class DrawingLayer
{
    public long Version;
    public PointF[][] Strokes = Array.Empty<PointF[]>(); // готовые ломаные (точки в долях кадра 0..1)
    public IReadOnlyList<PointF>? Live;                 // текущий штрих в режиме «линия» (ссылка, без копирования)
    public PointF? Anchor;                              // точка-якорь в режиме «по точкам»
    public PointF? Pointer;                             // интерполированный курсор (кончик указательного пальца)
    public bool PenDown;                                // «палец поднят» — идёт рисование
    public float DwellProgress;                         // 0..1 — прогресс удержания в режиме «по точкам»
    public bool ShowDwellRing;                          // рисовать кольцо прогресса вокруг курсора
}

/// <summary>
/// Рисует ломаные и предпросмотр на прозрачном BGRA-холсте размером с кадр и накладывает на NV12 только
/// плитки 32×32, в которых есть непрозрачные пиксели (как OverlayRenderer).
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

    // Переиспользуемые GDI-объекты и буфер точек: пересоздаются только при смене размера кадра, цвета или толщины
    private Pen? _darkPen, _pen, _dashPen, _outlinePen, _ringBgPen, _ringPen;
    private SolidBrush? _darkBrush, _strokeBrush, _cursorDownBrush, _cursorUpBrush;
    private PointF[] _scratch = Array.Empty<PointF>();
    private Color _gdiColor;
    private float _gdiThick = -1f;

    public void RenderAndBlend(byte[] nv12, int w, int h, DrawingLayer layer, string colorHex, double thickness)
    {
        if (w <= 0 || h <= 0) return;
        bool hasContent = layer.Strokes.Length > 0 || (layer.Live != null && layer.Live.Count > 0) ||
                          layer.Anchor.HasValue || layer.Pointer.HasValue;
        if (!hasContent)
        {
            _tiles.Clear();
            _lastVersion = -1; // следующий появившийся контент должен перерисовать холст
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

    private static Pen MakePen(Color color, float width)
    {
        return new Pen(color, width)
        {
            StartCap = LineCap.Round, EndCap = LineCap.Round, LineJoin = LineJoin.Round
        };
    }

    private void DisposeGdi()
    {
        _darkPen?.Dispose(); _pen?.Dispose(); _dashPen?.Dispose();
        _outlinePen?.Dispose(); _ringBgPen?.Dispose(); _ringPen?.Dispose();
        _darkBrush?.Dispose(); _strokeBrush?.Dispose();
        _cursorDownBrush?.Dispose(); _cursorUpBrush?.Dispose();
        _darkPen = _pen = _dashPen = _outlinePen = _ringBgPen = _ringPen = null;
        _darkBrush = _strokeBrush = _cursorDownBrush = _cursorUpBrush = null;
        _gdiThick = -1f;
    }

    private void EnsureGdi(Color color, float thick)
    {
        if (_pen != null && _gdiColor == color && Math.Abs(_gdiThick - thick) < 0.001f) return;
        DisposeGdi();
        _gdiColor = color;
        _gdiThick = thick;
        int cr = color.R, cg = color.G, cb = color.B;
        float darkW = thick + Math.Max(2f, thick * 0.5f);
        _darkPen = MakePen(Color.FromArgb(85, 0, 0, 0), darkW);
        _pen = MakePen(color, thick);
        _dashPen = MakePen(Color.FromArgb(185, cr, cg, cb), Math.Max(2f, thick * 0.8f));
        _dashPen.DashStyle = DashStyle.Dash;
        _dashPen.DashPattern = new[] { 2.2f, 1.6f };
        _outlinePen = MakePen(Color.FromArgb(235, 255, 255, 255), Math.Max(1.5f, thick * 0.25f));
        _ringBgPen = MakePen(Color.FromArgb(70, 255, 255, 255), Math.Max(2f, thick * 0.28f));
        _ringPen = MakePen(Color.FromArgb(235, cr, cg, cb), Math.Max(2.5f, thick * 0.42f));
        _darkBrush = new SolidBrush(Color.FromArgb(85, 0, 0, 0));
        _strokeBrush = new SolidBrush(color);
        _cursorDownBrush = new SolidBrush(Color.FromArgb(235, cr, cg, cb));
        _cursorUpBrush = new SolidBrush(Color.FromArgb(115, cr, cg, cb));
    }

    private void RenderCanvas(int w, int h, DrawingLayer layer, string colorHex, double thickness)
    {
        EnsureSurface(w, h);
        var g = _g!;
        var canvas = _canvas!;
        g.Clear(Color.Transparent);

        var color = ParseColor(colorHex);
        float thick = Math.Max(2f, (float)(Math.Clamp(thickness, 2, 24) * h / 1080.0));
        EnsureGdi(color, thick);

        // Готовые штрихи
        foreach (var stroke in layer.Strokes)
            DrawStroke(g, stroke, stroke.Length, w, h);
        // Текущий штрих (свободная линия)
        if (layer.Live is { Count: > 0 } live)
            DrawStroke(g, live, live.Count, w, h);

        // Точка-якорь и пунктирный предпросмотр линии до курсора
        if (layer.Anchor is PointF anchor)
        {
            var a = new PointF(anchor.X * w, anchor.Y * h);
            if (layer.Pointer is PointF ptr0)
                g.DrawLine(_dashPen!, a, new PointF(ptr0.X * w, ptr0.Y * h));
            float r = Math.Max(4f, thick * 1.0f);
            g.FillEllipse(_strokeBrush!, a.X - r, a.Y - r, r * 2, r * 2);
            g.DrawEllipse(_outlinePen!, a.X - r, a.Y - r, r * 2, r * 2);
        }

        // Курсор руки (интерполированный кончик указательного пальца)
        if (layer.Pointer is PointF ptr)
        {
            var q = new PointF(ptr.X * w, ptr.Y * h);
            float r = Math.Max(4f, thick * 0.9f);
            if (layer.ShowDwellRing)
            {
                // Кольцо прогресса удержания
                float rr = r + Math.Max(7f, thick * 1.1f);
                g.DrawEllipse(_ringBgPen!, q.X - rr, q.Y - rr, rr * 2, rr * 2);
                float prog = Math.Clamp(layer.DwellProgress, 0f, 1f);
                if (prog > 0.01f)
                    g.DrawArc(_ringPen!, q.X - rr, q.Y - rr, rr * 2, rr * 2, -90f, 360f * prog);
            }
            g.FillEllipse(layer.PenDown ? _cursorDownBrush! : _cursorUpBrush!, q.X - r, q.Y - r, r * 2, r * 2);
            g.DrawEllipse(_outlinePen!, q.X - r, q.Y - r, r * 2, r * 2);
        }

        g.Flush(FlushIntention.Sync);

        var data = canvas.LockBits(new Rectangle(0, 0, w, h), ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
        try
        {
            _stride = data.Stride;
            int size = _stride * h;
            if (_pixels.Length != size) _pixels = new byte[size];
            if (data.Stride == w * 4)
            {
                // одна непрерывная копия вместо построчной
                Marshal.Copy(data.Scan0, _pixels, 0, size);
            }
            else
            {
                for (int y = 0; y < h; y++)
                    Marshal.Copy(new IntPtr((long)data.Scan0 + (long)y * _stride), _pixels, y * _stride, _stride);
            }
        }
        finally
        {
            canvas.UnlockBits(data);
        }
        BuildTiles();
    }

    private void DrawStroke(Graphics g, IReadOnlyList<PointF> norm, int count, int w, int h)
    {
        if (count <= 0) return;
        if (count == 1)
        {
            float x = norm[0].X * w, y = norm[0].Y * h;
            float r = _gdiThick * 0.5f;
            float rd = (_gdiThick + Math.Max(2f, _gdiThick * 0.5f)) * 0.5f;
            g.FillEllipse(_darkBrush!, x - rd, y - rd, rd * 2, rd * 2);
            g.FillEllipse(_strokeBrush!, x - r, y - r, r * 2, r * 2);
            return;
        }
        if (_scratch.Length < count)
            _scratch = new PointF[Math.Max(count, _scratch.Length * 2)];
        var pts = _scratch;
        for (int i = 0; i < count; i++)
            pts[i] = new PointF(norm[i].X * w, norm[i].Y * h);
        var span = pts.AsSpan(0, count);
        g.DrawLines(_darkPen!, span);
        g.DrawLines(_pen!, span);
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
        DisposeGdi();
        try { _g?.Dispose(); } catch { }
        try { _canvas?.Dispose(); } catch { }
        _g = null;
        _canvas = null;
        _pixels = Array.Empty<byte>();
        _tiles.Clear();
    }
}

/// <summary>
/// Рисование жестами поверх видео (улучшенная версия):
///  • режим «Линия» (free): поднят только указательный палец — линия рисуется за его кончиком; кулак или открытая
///    ладонь — пауза (штрих завершается);
///  • режим «По точкам» (dwell): наведи указательный палец и подержи неподвижно — точка; переведи и снова подержи —
///    точки соединятся линией.
/// Кисть распознаётся на чистом кадре камеры (без оверлеев и рисунка) с трекингом по прошлой области ладони,
/// состояния пальцев — по 3D world landmarks с гистерезисом, курсор сглаживается, жесты подтверждаются несколькими кадрами.
/// </summary>
public sealed class HandDrawingService : IDisposable
{
    // Пороги сгиба пальцев (угол в сочленении PIP, градусы) с запасом на гистерезис
    private const float ExtendEnter = 150f;
    private const float ExtendExit = 115f;
    private const int FingerConfirmFrames = 2; // сколько кадров подряд держится новое состояние пальца
    // Подтверждение жеста «указательный палец» кадрами (антидребезг: 1–2 кадра сбоя не рвут линию)
    private const int PointFrames = 3;
    private const int NotPointFrames = 3;
    // Потеря руки: короткий пропуск распознавания не обрывает штрих и не сбрасывает удержание
    private const int LostPenUpFrames = 5;
    private const int LostHideFrames = 7;
    // Режим «по точкам»: радиус удержания и возврата (в долях высоты кадра, по осям с учётом пропорций)
    private const float DwellRadius = 0.035f;
    private const float DwellRearmRadius = 0.06f;
    private const float MinStrokeStep = 0.0015f; // минимальный шаг точки текущего штриха (≈1.6 px при 1080p)
    // Фильтр One-Euro для курсора (координаты в долях высоты кадра, скорость — высот/с)
    private const double OneEuroMinCutoff = 1.0;        // Гц: плавность в покое (сильнее гасит шум)
    private const double OneEuroBeta = 4.0;             // отзывчивость при движении: cutoff = minCutoff + beta·скорость
    private const double OneEuroDerivativeCutoff = 1.0; // Гц: сглаживание оценки скорости
    private const float PointerDeadZone = 0.0025f;      // мёртвая зона в покое, доля высоты кадра (≈2.5 px при 1080p)
    // Интерполяция курсора между кадрами распознавания: экспоненциальное приближение к цели с постоянной времени
    private const double RenderTauSeconds = 0.03;

    private readonly VideoPipeline _pipeline;
    private readonly HandGestureRecognizer _recognizer = new();
    private readonly DrawingRenderer _renderer = new();
    private readonly DrawingLayer _layer = new(); // переиспользуемый снимок для рендера
    private readonly object _sync = new();
    private Thread? _thread;
    private volatile bool _run = true;
    private volatile bool _enabled;

    private string _colorHex = DrawingSettings.DefaultColor;
    private double _thickness = 8;
    private string _mode = DrawingSettings.ModeFree;
    private double _dwellMs = 700;

    private readonly List<PointF[]> _strokes = new();
    private PointF[][] _strokesSnapshot = Array.Empty<PointF[]>();
    private bool _strokesDirty = true;
    private List<PointF>? _live;
    private PointF? _anchor;
    private PointF? _pointer;      // цель курсора (отфильтрованная точка от распознавания)
    private bool _penDown;
    private float _dwellProgress;
    private long _version;
    private string _status = "Рисование выключено";

    // Интерполируемый курсор для отрисовки (обновляется на каждом видеокадре в ApplyToFrame)
    private bool _renderVisible;
    private float _renderX, _renderY;
    private double _renderLastSec;
    private float _pointerAspect = 1f;

    // Состояние только фонового потока распознавания
    private bool _modelLoaded, _modelFailed;
    private bool _lastHandVisible;
    private int _lostFrames;
    private bool _hasPointer;
    private readonly Stopwatch _clock = Stopwatch.StartNew();
    private readonly OneEuroFilter2D _pointerFilter = new(OneEuroMinCutoff, OneEuroBeta, OneEuroDerivativeCutoff);
    private float _outAx, _outAy; // сглаженный курсор в координатах «доля высоты кадра» (x с учётом пропорций)
    private byte[] _nv12 = Array.Empty<byte>(); // переиспользуемый буфер чистого кадра
    private readonly bool[] _fingerExt = new bool[4]; // указательный, средний, безымянный, мизинец
    private readonly int[] _fingerHold = new int[4];  // счётчик подтверждения смены состояния пальца
    private bool _penDownState;
    private int _pointCount, _notPointCount;
    private string _modeSeen = "";
    private bool _dwellArmed = true;
    private long _dwellStartMs = -1;
    private float _dwellCenterAx, _dwellCenterAy;
    private bool _hasDwellTrigger;
    private float _dwellTriggerAx, _dwellTriggerAy;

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
                _penDown = false;
                _live = null;
                _anchor = null;
                _pointer = null;
                _renderVisible = false;
                _dwellProgress = 0f;
                _version++;
                _status = "Рисование выключено";
            }
            else
            {
                _status = _modelLoaded ? "Модель загружена" : (_modelFailed ? _status : "Загрузка модели…");
            }
        }
    }

    public void SetOptions(string colorHex, double thickness, string mode, double dwellMs)
    {
        lock (_sync)
        {
            bool modeChanged = mode != _mode;
            _colorHex = colorHex;
            _thickness = thickness;
            _mode = mode == DrawingSettings.ModeDwell ? DrawingSettings.ModeDwell : DrawingSettings.ModeFree;
            _dwellMs = Math.Clamp(dwellMs, 400, 2000);
            if (modeChanged)
            {
                if (_live != null && _live.Count > 0)
                {
                    if (_strokes.Count >= 500) _strokes.RemoveAt(0);
                    _strokes.Add(_live.ToArray());
                    _strokesDirty = true;
                }
                _live = null;
                _anchor = null;
                _penDown = false;
                _dwellProgress = 0f;
                _version++;
            }
        }
    }

    public void Undo()
    {
        lock (_sync)
        {
            if (_anchor != null) _anchor = null;
            else if (_live != null) { _live = null; _penDown = false; }
            else if (_strokes.Count > 0)
            {
                _strokes.RemoveAt(_strokes.Count - 1);
                _strokesDirty = true;
            }
            _version++;
        }
    }

    public void Clear()
    {
        lock (_sync)
        {
            _strokes.Clear();
            _strokesDirty = true;
            _live = null;
            _anchor = null;
            _penDown = false;
            _dwellProgress = 0f;
            _version++;
        }
    }

    /// <summary>Завершает текущий штрих (вызывается под _sync).</summary>
    private void EndLiveStrokeLocked()
    {
        if (_live == null) return;
        if (_live.Count > 0)
        {
            if (_strokes.Count >= 500) _strokes.RemoveAt(0);
            _strokes.Add(_live.ToArray());
            _strokesDirty = true;
        }
        _live = null;
    }

    /// <summary>
    /// Продвигает интерполированный курсор к цели (вызывается на каждом видеокадре под _sync):
    /// между кадрами распознавания (~20–30 раз/с) курсор плавно доезжает до новой точки на каждом кадре видео (30/60 раз/с),
    /// а текущий штрих растёт по этим промежуточным точкам.
    /// </summary>
    private void AdvanceRenderLocked()
    {
        if (_pointer is not PointF target)
        {
            if (_renderVisible)
            {
                _renderVisible = false;
                _version++;
            }
            return;
        }
        double now = _clock.Elapsed.TotalSeconds;
        float aspect = _pointerAspect > 0.01f ? _pointerAspect : 1f;
        if (!_renderVisible)
        {
            _renderVisible = true;
            _renderX = target.X;
            _renderY = target.Y;
            _renderLastSec = now;
            _version++;
        }
        else
        {
            double dt = now - _renderLastSec;
            _renderLastSec = now;
            if (dt > 0.25) dt = 0.25;
            if (dt > 1e-6)
            {
                float k = (float)(1.0 - Math.Exp(-dt / RenderTauSeconds));
                float cx = _renderX * aspect, cy = _renderY;
                float tx = target.X * aspect, ty = target.Y;
                float nx = cx + (tx - cx) * k;
                float ny = cy + (ty - cy) * k;
                if (MathF.Abs(nx - cx) + MathF.Abs(ny - cy) > 1e-5f)
                    _version++;
                _renderX = nx / aspect;
                _renderY = ny;
            }
        }

        // Текущий штрих растёт по интерполированному курсору (не по редким точкам распознавания)
        if (_penDown && _live != null)
        {
            var rp = new PointF(_renderX, _renderY);
            if (_live.Count == 0)
            {
                _live.Add(rp);
                _version++;
            }
            else
            {
                var last = _live[^1];
                float dx = (rp.X - last.X) * aspect, dy = rp.Y - last.Y;
                if (dx * dx + dy * dy >= MinStrokeStep * MinStrokeStep)
                {
                    _live.Add(rp);
                    _version++;
                }
            }
        }
    }

    /// <summary>Накладывает рисунок на итоговый NV12-кадр (вызывается из VideoPipeline после оверлеев и Ч/Б).</summary>
    public void ApplyToFrame(byte[] nv12, int w, int h)
    {
        string color;
        double thick;
        lock (_sync)
        {
            if (!_enabled) return;
            AdvanceRenderLocked();
            if (_strokes.Count == 0 && (_live == null || _live.Count == 0) && _anchor == null && !_renderVisible)
                return;
            if (_strokesDirty)
            {
                _strokesSnapshot = _strokes.Count > 0 ? _strokes.ToArray() : Array.Empty<PointF[]>();
                _strokesDirty = false;
            }
            var layer = _layer;
            layer.Version = _version;
            layer.Strokes = _strokesSnapshot;
            layer.Live = _live is { Count: > 0 } ? _live : null;
            layer.Anchor = _anchor;
            layer.Pointer = _renderVisible ? new PointF(_renderX, _renderY) : null;
            layer.PenDown = _penDown;
            layer.DwellProgress = _dwellProgress;
            layer.ShowDwellRing = _mode == DrawingSettings.ModeDwell;
            color = _colorHex;
            thick = _thickness;
        }
        _renderer.RenderAndBlend(nv12, w, h, _layer, color, thick);
    }

    // ------------------------------------------------------------ фоновый цикл распознавания (по одному разу на новый кадр, ~25–30 раз/с)

    private void Loop()
    {
        long lastSeq = -1;
        while (_run)
        {
            if (!_enabled)
            {
                ResetTransientState();
                lastSeq = -1;
                Thread.Sleep(30);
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
            if (!_modelLoaded)
            {
                Thread.Sleep(20);
                continue;
            }

            if (_pipeline.Shutter)
            {
                // Шторка: камера не идёт — рука считается потерянной
                UpdateGesture(null);
                lastSeq = -1;
                Thread.Sleep(10);
                continue;
            }

            // Берём чистый кадр в переиспользуемый буфер и распознаём только новый кадр (без лишних инференсов)
            if (!_pipeline.TryGetCleanNv12(ref _nv12, out int w, out int h, out long seq) || w <= 0 || h <= 0)
            {
                UpdateGesture(null);
                lastSeq = -1;
                Thread.Sleep(3);
                continue;
            }
            if (seq == lastSeq)
            {
                Thread.Sleep(1);
                continue;
            }
            lastSeq = seq;
            try
            {
                UpdateGesture(_recognizer.DetectNv12(_nv12, w, h));
            }
            catch (Exception ex)
            {
                Log.Write("HandDrawing error: " + ex.Message);
                Thread.Sleep(100);
            }
        }
    }

    private void ResetTransientState()
    {
        _lostFrames = 0;
        _lastHandVisible = false;
        _hasPointer = false;
        _pointerFilter.Reset();
        _penDownState = false;
        _pointCount = _notPointCount = 0;
        _dwellArmed = true;
        _dwellStartMs = -1;
        _hasDwellTrigger = false;
        Array.Clear(_fingerExt, 0, _fingerExt.Length);
        Array.Clear(_fingerHold, 0, _fingerHold.Length);
    }

    private void SetStatus(string status)
    {
        lock (_sync) _status = status;
    }

    private void UpdateGesture(HandResult? hand)
    {
        if (hand == null)
        {
            HandleHandLost();
            return;
        }

        _lostFrames = 0;
        string mode;
        double dwellMs;
        lock (_sync)
        {
            if (!_enabled) return;
            mode = _mode;
            dwellMs = _dwellMs;
        }
        if (mode != _modeSeen)
        {
            _modeSeen = mode;
            _penDownState = false;
            _pointCount = _notPointCount = 0;
            _dwellArmed = true;
            _dwellStartMs = -1;
            _hasDwellTrigger = false;
        }

        // 1. Сглаживание курсора (кончик указательного пальца, точка 8):
        //    One-Euro фильтр по времени (в покое почти фиксирует, при движении почти не отстаёт) + мёртвая зона.
        float rawX = Math.Clamp(hand.X[8] / hand.ImageW, 0f, 1f);
        float rawY = Math.Clamp(hand.Y[8] / hand.ImageH, 0f, 1f);
        float aspect = (float)hand.ImageW / hand.ImageH;
        float rawAx = rawX * aspect, rawAy = rawY; // изотропные координаты: единица = высота кадра
        double now = _clock.Elapsed.TotalSeconds;
        if (!_hasPointer)
        {
            _pointerFilter.Reset();
            var f0 = _pointerFilter.Filter(rawAx, rawAy, now);
            _outAx = (float)f0.X;
            _outAy = (float)f0.Y;
            _hasPointer = true;
        }
        else
        {
            var f = _pointerFilter.Filter(rawAx, rawAy, now);
            float dzx = rawAx - _outAx, dzy = rawAy - _outAy;
            // мёртвая зона: пока сырая точка в пределах радиуса от текущего курсора — курсор стоит на месте
            if (dzx * dzx + dzy * dzy >= PointerDeadZone * PointerDeadZone)
            {
                _outAx = (float)f.X;
                _outAy = (float)f.Y;
            }
        }
        var pointer = new PointF(_outAx / aspect, _outAy);
        float pointerAx = _outAx, pointerAy = _outAy;

        // 2. Состояние пальцев по 3D world landmarks (гистерезис + подтверждение кадрами)
        var (idxExt, midExt, ringExt, pinkyExt) = UpdateFingerStates(hand);

        // 3. Логика выбранного режима
        if (mode == DrawingSettings.ModeDwell)
        {
            UpdateDwellMode(pointer, pointerAx, pointerAy, idxExt, aspect, dwellMs);
        }
        else
        {
            UpdateFreeMode(pointer, idxExt, midExt, ringExt, pinkyExt, aspect);
        }

        if (!_lastHandVisible)
        {
            lock (_sync)
            {
                if (!_lastHandVisible)
                {
                    _lastHandVisible = true;
                    _status = "Рука найдена";
                }
            }
        }
    }

    private void HandleHandLost()
    {
        _lostFrames++;
        // Короткий пропуск распознавания (1–4 кадра): штрих, удержание и позиция курсора сохраняются
        if (_lostFrames < LostPenUpFrames) return;

        if (_lostFrames == LostPenUpFrames)
        {
            _pointCount = _notPointCount = 0;
            Array.Clear(_fingerExt, 0, _fingerExt.Length);
            Array.Clear(_fingerHold, 0, _fingerHold.Length);
            _penDownState = false;
            _dwellArmed = true;
            _dwellStartMs = -1;
            _hasDwellTrigger = false;
        }

        if (_lostFrames >= LostHideFrames)
        {
            _hasPointer = false;
            _pointerFilter.Reset();
        }

        lock (_sync)
        {
            if (!_enabled) return;
            if (_lostFrames == LostPenUpFrames)
            {
                _penDown = false;
                EndLiveStrokeLocked();
                _dwellProgress = 0f;
                if (_lastHandVisible)
                {
                    _lastHandVisible = false;
                    _status = "Рука не найдена";
                }
                _version++;
            }
            if (_lostFrames >= LostHideFrames && _pointer != null)
            {
                _pointer = null;
                _version++;
            }
        }
    }

    private void UpdateFreeMode(PointF pointer, bool idxExt, bool midExt, bool ringExt, bool pinkyExt, float aspect)
    {
        // «Указательный палец»: указательный поднят, остальные три согнуты (большой палец не важен)
        bool point = idxExt && !midExt && !ringExt && !pinkyExt;
        if (point)
        {
            _notPointCount = 0;
            _pointCount++;
        }
        else
        {
            _pointCount = 0;
            _notPointCount++;
        }
        if (!_penDownState && _pointCount >= PointFrames) _penDownState = true;
        else if (_penDownState && _notPointCount >= NotPointFrames) _penDownState = false;
        _dwellStartMs = -1;

        lock (_sync)
        {
            if (!_enabled) return;
            bool pointerChanged = !_pointer.HasValue || _pointer.Value != pointer;
            _pointer = pointer;
            _pointerAspect = aspect;
            _dwellProgress = 0f;
            if (_penDownState)
            {
                if (!_penDown || _live == null)
                {
                    // Новый штрих: точки будут добавляться в ApplyToFrame по интерполированному курсору
                    _live = new List<PointF>(64);
                    _penDown = true;
                    _version++;
                }
            }
            else if (_penDown || _live != null)
            {
                _penDown = false;
                EndLiveStrokeLocked();
                _version++;
            }
            else if (pointerChanged)
            {
                _version++;
            }
        }
    }

    private void UpdateDwellMode(PointF pointer, float pointerAx, float pointerAy, bool idxExt, float aspect, double dwellMs)
    {
        long now = Environment.TickCount64;
        float progress = 0f;
        bool pointerChanged;
        float prevProgress;
        lock (_sync)
        {
            if (!_enabled) return;
            pointerChanged = !_pointer.HasValue || _pointer.Value != pointer;
            _pointer = pointer;
            _pointerAspect = aspect;
            _penDown = false;
            prevProgress = _dwellProgress;
        }

        if (!idxExt)
        {
            // Указательный палец согнут — пауза, таймер удержания сбрасывается
            _dwellStartMs = -1;
            lock (_sync)
            {
                if (!_enabled) return;
                _dwellProgress = 0f;
                if (pointerChanged || prevProgress != 0f) _version++;
            }
            return;
        }

        // Возврат «взвода» после срабатывания: нужно отвести палец от точки
        if (!_dwellArmed && _hasDwellTrigger)
        {
            float dx = pointerAx - _dwellTriggerAx, dy = pointerAy - _dwellTriggerAy;
            if (dx * dx + dy * dy >= DwellRearmRadius * DwellRearmRadius)
            {
                _dwellArmed = true;
                _hasDwellTrigger = false;
                _dwellStartMs = -1;
            }
        }

        if (_dwellArmed)
        {
            if (_dwellStartMs < 0)
            {
                _dwellStartMs = now;
                _dwellCenterAx = pointerAx;
                _dwellCenterAy = pointerAy;
                progress = 0f;
            }
            else
            {
                float dx = pointerAx - _dwellCenterAx, dy = pointerAy - _dwellCenterAy;
                if (dx * dx + dy * dy > DwellRadius * DwellRadius)
                {
                    // Палец двигается — отсчёт задержки начинается заново в новой точке
                    _dwellCenterAx = pointerAx;
                    _dwellCenterAy = pointerAy;
                    _dwellStartMs = now;
                    progress = 0f;
                }
                else
                {
                    double elapsed = now - _dwellStartMs;
                    progress = (float)Math.Clamp(elapsed / Math.Max(1.0, dwellMs), 0.0, 1.0);
                    if (elapsed >= dwellMs)
                    {
                        lock (_sync)
                        {
                            if (_enabled)
                            {
                                if (_anchor == null)
                                {
                                    _anchor = pointer;
                                }
                                else
                                {
                                    if (_strokes.Count >= 500) _strokes.RemoveAt(0);
                                    _strokes.Add(new[] { _anchor.Value, pointer });
                                    _strokesDirty = true;
                                    _anchor = null;
                                }
                                _version++;
                            }
                        }
                        _dwellArmed = false;
                        _hasDwellTrigger = true;
                        _dwellTriggerAx = pointerAx;
                        _dwellTriggerAy = pointerAy;
                        _dwellStartMs = -1;
                        progress = 0f;
                    }
                }
            }
        }

        lock (_sync)
        {
            if (!_enabled) return;
            _dwellProgress = progress;
            // Перерисовка нужна, только когда курсор сдвинулся или изменился прогресс кольца (идёт удержание)
            if (pointerChanged || MathF.Abs(prevProgress - progress) > 1e-4f) _version++;
        }
    }

    // ------------------------------------------------------------ состояние пальцев по 21 точке

    private (bool index, bool middle, bool ring, bool pinky) UpdateFingerStates(HandResult h)
    {
        bool world = h.HasWorld;
        // Углы в PIP-сочленениях: MCP (5/9/13/17) — PIP (6/10/14/18) — TIP (8/12/16/20)
        float aIdx = AngleAt(h, 5, 6, 8, world);
        float aMid = AngleAt(h, 9, 10, 12, world);
        float aRing = AngleAt(h, 13, 14, 16, world);
        float aPinky = AngleAt(h, 17, 18, 20, world);
        UpdateFinger(0, aIdx);
        UpdateFinger(1, aMid);
        UpdateFinger(2, aRing);
        UpdateFinger(3, aPinky);
        return (_fingerExt[0], _fingerExt[1], _fingerExt[2], _fingerExt[3]);
    }

    private void UpdateFinger(int i, float angle)
    {
        // Гистерезис: разогнут → согнут только при угле ниже ExtendExit, обратно — только выше ExtendEnter.
        // Плюс подтверждение новым состоянием FingerConfirmFrames кадров подряд, чтобы одиночные выбросы не дёргали жест.
        bool wantExtended = _fingerExt[i] ? angle >= ExtendExit : angle > ExtendEnter;
        if (wantExtended == _fingerExt[i])
        {
            _fingerHold[i] = 0;
            return;
        }
        if (++_fingerHold[i] >= FingerConfirmFrames)
        {
            _fingerExt[i] = wantExtended;
            _fingerHold[i] = 0;
        }
    }

    private static float AngleAt(HandResult h, int a, int b, int c, bool world)
    {
        float ax, ay, az, bx, by, bz, cx, cy, cz;
        if (world)
        {
            ax = h.WorldX[a]; ay = h.WorldY[a]; az = h.WorldZ[a];
            bx = h.WorldX[b]; by = h.WorldY[b]; bz = h.WorldZ[b];
            cx = h.WorldX[c]; cy = h.WorldY[c]; cz = h.WorldZ[c];
        }
        else
        {
            ax = h.X[a]; ay = h.Y[a]; az = 0f;
            bx = h.X[b]; by = h.Y[b]; bz = 0f;
            cx = h.X[c]; cy = h.Y[c]; cz = 0f;
        }
        double v1x = ax - bx, v1y = ay - by, v1z = az - bz;
        double v2x = cx - bx, v2y = cy - by, v2z = cz - bz;
        double len1 = Math.Sqrt(v1x * v1x + v1y * v1y + v1z * v1z);
        double len2 = Math.Sqrt(v2x * v2x + v2y * v2y + v2z * v2z);
        if (len1 < 1e-9 || len2 < 1e-9) return 180f;
        double cos = (v1x * v2x + v1y * v2y + v1z * v2z) / (len1 * len2);
        cos = Math.Clamp(cos, -1.0, 1.0);
        return (float)(Math.Acos(cos) * 180.0 / Math.PI);
    }

    /// <summary>
    /// Двумерный фильтр One-Euro (Casiez et al., 2012): адаптивный низкочастотный фильтр с частотой среза
    /// cutoff = minCutoff + beta·|скорость|. В покое давит шум модели, при движении открывается и почти не даёт задержки.
    /// Работает по реальному времени между отсчётами, а не по номеру кадра.
    /// </summary>
    private sealed class OneEuroFilter2D
    {
        private readonly double _minCutoff, _beta, _dCutoff;
        private bool _init;
        private double _tPrev;
        private double _xPrev, _yPrev, _dxPrev, _dyPrev;

        public OneEuroFilter2D(double minCutoff, double beta, double dCutoff)
        {
            _minCutoff = minCutoff;
            _beta = beta;
            _dCutoff = dCutoff;
        }

        public void Reset()
        {
            _init = false;
            _dxPrev = _dyPrev = 0;
        }

        public (double X, double Y) Filter(double x, double y, double t)
        {
            if (!_init)
            {
                _init = true;
                _tPrev = t;
                _xPrev = x;
                _yPrev = y;
                _dxPrev = _dyPrev = 0;
                return (x, y);
            }
            double dt = t - _tPrev;
            if (dt <= 1e-6) return (_xPrev, _yPrev);
            if (dt > 0.25) dt = 0.25; // после долгой паузы не разгоняем производную

            double dx = (x - _xPrev) / dt;
            double dy = (y - _yPrev) / dt;
            double aD = Alpha(_dCutoff, dt);
            _dxPrev += aD * (dx - _dxPrev);
            _dyPrev += aD * (dy - _dyPrev);

            double speed = Math.Sqrt(_dxPrev * _dxPrev + _dyPrev * _dyPrev);
            double cutoff = _minCutoff + _beta * speed;
            double a = Alpha(cutoff, dt);
            _xPrev += a * (x - _xPrev);
            _yPrev += a * (y - _yPrev);
            _tPrev = t;
            return (_xPrev, _yPrev);
        }

        private static double Alpha(double cutoff, double dt)
        {
            double tau = 1.0 / (2.0 * Math.PI * cutoff);
            return 1.0 / (1.0 + tau / dt);
        }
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
