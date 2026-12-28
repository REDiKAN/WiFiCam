using System.Drawing;
using System.IO;
using Microsoft.ML.OnnxRuntime;
using Microsoft.ML.OnnxRuntime.Tensors;

namespace WiFiCam.Services;

/// <summary>Результат распознавания кисти: 21 точка (x,y в пикселях входного изображения детектора), уверенность.</summary>
public sealed class HandResult
{
    public float[] X { get; } = new float[21];
    public float[] Y { get; } = new float[21];
    // Метрические 3D-координаты кисти (world landmarks) — не зависят от расстояния до камеры и перспективы
    public float[] WorldX { get; } = new float[21];
    public float[] WorldY { get; } = new float[21];
    public float[] WorldZ { get; } = new float[21];
    public bool HasWorld { get; set; }
    public float Confidence { get; set; }
    public int ImageW { get; set; }
    public int ImageH { get; set; }
}

/// <summary>
/// Распознавание кисти и 21 точки MediaPipe Hands на кадрах с камеры (OpenCV Zoo ONNX-модели:
/// palm_detection_mediapipe_2023feb + handpose_estimation_mediapipe_2023feb, Apache 2.0, инференс через
/// Microsoft.ML.OnnxRuntime). Пайплайн повторяет OpenCV Zoo demo: детектор ладони 192×192 → кроп/поворот
/// области ладони → модель 21 точки 224×224 → обратное преобразование координат в пиксели кадра.
/// </summary>
public sealed class HandGestureRecognizer : IDisposable
{
    private const int PalmSize = 192;
    private const int HandSize = 224;
    private const int DetectLongSide = 960;
    private const float PalmScoreThreshold = 0.5f;
    private const float PalmNmsThreshold = 0.3f;
    private const float HandConfidenceThreshold = 0.55f;
    // Если уверенность трека долго держится чуть выше порога — считаем трек ненадёжным и ищем ладонь заново
    private const float TrackedReliableConfidence = 0.60f;
    private const int TrackedLowConfidenceFrames = 4;

    private InferenceSession? _palmSession;
    private InferenceSession? _handSession;
    private bool _disposed;

    // Трекинг: пока трек живой, модель 21 точки запускается по прошлой области ладони каждый кадр;
    // детектор ладони — только когда трека нет (потеря руки, падение уверенности ниже порога).
    private PalmCandidate? _trackedPalm;
    private int _lowConfidenceFrames;

    // Кадр детектора (уменьшенный RGB, максимум 960 по длинной стороне)
    private byte[] _rgb = Array.Empty<byte>();
    private int _rw, _rh;
    private float[] _palmInput = new float[PalmSize * PalmSize * 3];
    private float[] _handInput = new float[HandSize * HandSize * 3];

    private sealed class PalmCandidate
    {
        public float Score;
        public float X1, Y1, X2, Y2;
        public float[] Landmarks = new float[14]; // 7 точек × (x,y) в пикселях входного кадра детектора
    }

    private readonly struct CropResult
    {
        public readonly byte[] Rgb;
        public readonly int Size;
        public readonly float X1, Y1, X2, Y2; // обрезанный (увеличенный) bbox в координатах исходного изображения
        public readonly float BiasX, BiasY;
        public CropResult(byte[] rgb, int size, float x1, float y1, float x2, float y2, float biasX, float biasY)
        {
            Rgb = rgb; Size = size; X1 = x1; Y1 = y1; X2 = x2; Y2 = y2; BiasX = biasX; BiasY = biasY;
        }
    }

    public bool IsLoaded => _palmSession != null && _handSession != null;

    /// <summary>Загружает ONNX-модели из папки Models рядом с приложением. Бросает исключение при ошибке.</summary>
    public void Load(string modelsDir)
    {
        if (IsLoaded) return;
        string palmPath = Path.Combine(modelsDir, "palm_detection_mediapipe_2023feb.onnx");
        string handPath = Path.Combine(modelsDir, "handpose_estimation_mediapipe_2023feb.onnx");
        if (!File.Exists(palmPath)) throw new FileNotFoundException("Не найдена модель детектора ладони", palmPath);
        if (!File.Exists(handPath)) throw new FileNotFoundException("Не найдена модель кисти", handPath);

        var opts = new SessionOptions
        {
            GraphOptimizationLevel = GraphOptimizationLevel.ORT_ENABLE_ALL,
            IntraOpNumThreads = Math.Clamp(Environment.ProcessorCount / 2, 1, 4),
            InterOpNumThreads = 1
        };
        _palmSession = new InferenceSession(palmPath, opts);
        _handSession = new InferenceSession(handPath, opts);
        Log.Write("HandGestureRecognizer: models loaded");
    }

    /// <summary>
    /// Находит руку на чистом NV12-кадре (без оверлеев и рисунка) и возвращает 21 точку или null.
    /// Пока трек живой, модель 21 точки работает по прошлой области ладони каждый кадр (быстро, ~20–30 раз/с)
    /// и детектор ладони не запускается. Детектор ладони перезапускается только при потере руки
    /// (модель не нашла кисть / уверенность ниже порога).
    /// </summary>
    public HandResult? DetectNv12(byte[] nv12, int width, int height)
    {
        if (_disposed || _palmSession == null || _handSession == null) return null;
        if (nv12.Length < width * height * 3 / 2 || width <= 0 || height <= 0 || (width & 1) != 0 || (height & 1) != 0) return null;

        PrepareRgbFromNv12(nv12, width, height);

        if (_trackedPalm != null)
        {
            var tracked = EstimateHand(_trackedPalm);
            if (tracked != null)
            {
                bool lowConfidence = tracked.Confidence < TrackedReliableConfidence;
                _lowConfidenceFrames = lowConfidence ? _lowConfidenceFrames + 1 : 0;
                if (_lowConfidenceFrames < TrackedLowConfidenceFrames)
                {
                    UpdateTrackedPalm(_trackedPalm, tracked, true);
                    return tracked;
                }
                // трек долго еле проходит порог — сбрасываем и ниже ищем ладонь детектором
            }
            // трек потерян — ищем ладонь заново
            _trackedPalm = null;
            _lowConfidenceFrames = 0;
        }

        var palms = DetectPalms();
        if (palms.Count == 0) return null;
        HandResult? best = null;
        PalmCandidate? bestPalm = null;
        foreach (var palm in palms)
        {
            var h = EstimateHand(palm);
            if (h != null && (best == null || h.Confidence > best.Confidence))
            {
                best = h;
                bestPalm = palm;
            }
        }
        if (best == null || bestPalm == null) return null;
        UpdateTrackedPalm(bestPalm, best, false);
        _trackedPalm = bestPalm;
        _lowConfidenceFrames = 0;
        return best;
    }

    /// <summary>
    /// Пересчитывает область ладони и 7 опорных точек по результату модели 21 точки (для трекинга).
    /// При обновлении существующего трека опорные точки слегка сглаживаются (EMA с адаптивным коэффициентом),
    /// чтобы кроп для следующего кадра не дёргался от покадрового шума модели.
    /// </summary>
    private static void UpdateTrackedPalm(PalmCandidate palm, HandResult h, bool smooth)
    {
        // Индексы MediaPipe: 0 — запястье, 5,9,13,17 — основания пальцев, 1,2 — большой палец
        ReadOnlySpan<int> ids = stackalloc int[] { 0, 5, 9, 13, 17, 1, 2 };
        Span<float> nx = stackalloc float[7];
        Span<float> ny = stackalloc float[7];
        float minX = float.MaxValue, minY = float.MaxValue, maxX = float.MinValue, maxY = float.MinValue;
        for (int k = 0; k < 7; k++)
        {
            int id = ids[k];
            float x = h.X[id], y = h.Y[id];
            nx[k] = x;
            ny[k] = y;
            if (x < minX) minX = x;
            if (x > maxX) maxX = x;
            if (y < minY) minY = y;
            if (y > maxY) maxY = y;
        }

        if (smooth)
        {
            float shift = 0f;
            float oldMinX = float.MaxValue, oldMaxX = float.MinValue, oldMinY = float.MaxValue, oldMaxY = float.MinValue;
            for (int k = 0; k < 7; k++)
            {
                float ox = palm.Landmarks[k * 2], oy = palm.Landmarks[k * 2 + 1];
                float dx = nx[k] - ox, dy = ny[k] - oy;
                float d = MathF.Sqrt(dx * dx + dy * dy);
                if (d > shift) shift = d;
                if (ox < oldMinX) oldMinX = ox;
                if (ox > oldMaxX) oldMaxX = ox;
                if (oy < oldMinY) oldMinY = oy;
                if (oy > oldMaxY) oldMaxY = oy;
            }
            float oldSize = Math.Max(8f, Math.Max(oldMaxX - oldMinX, oldMaxY - oldMinY));
            // мелкие сдвиги (шум) сглаживаются сильнее, быстрое движение руки проходит почти без задержки
            float alpha = Math.Clamp(0.4f + (shift / oldSize) * 3f, 0.4f, 1f);
            for (int k = 0; k < 7; k++)
            {
                palm.Landmarks[k * 2] = palm.Landmarks[k * 2] + (nx[k] - palm.Landmarks[k * 2]) * alpha;
                palm.Landmarks[k * 2 + 1] = palm.Landmarks[k * 2 + 1] + (ny[k] - palm.Landmarks[k * 2 + 1]) * alpha;
            }
        }
        else
        {
            for (int k = 0; k < 7; k++)
            {
                palm.Landmarks[k * 2] = nx[k];
                palm.Landmarks[k * 2 + 1] = ny[k];
            }
        }

        minX = float.MaxValue; minY = float.MaxValue; maxX = float.MinValue; maxY = float.MinValue;
        for (int k = 0; k < 7; k++)
        {
            float x = palm.Landmarks[k * 2], y = palm.Landmarks[k * 2 + 1];
            if (x < minX) minX = x;
            if (x > maxX) maxX = x;
            if (y < minY) minY = y;
            if (y > maxY) maxY = y;
        }
        float bw = Math.Max(8f, maxX - minX), bh = Math.Max(8f, maxY - minY);
        float ex = bw * 0.35f, ey = bh * 0.35f;
        palm.X1 = minX - ex;
        palm.X2 = maxX + ex;
        palm.Y1 = minY - ey;
        palm.Y2 = maxY + ey;
        palm.Score = h.Confidence;
    }

    // ------------------------------------------------------------ подготовка уменьшенного RGB-кадра

    private void PrepareRgbFromNv12(byte[] nv12, int w, int h)
    {
        float scale = Math.Min(1f, (float)DetectLongSide / Math.Max(w, h));
        int dw = Math.Max(8, (int)Math.Round(w * scale));
        int dh = Math.Max(8, (int)Math.Round(h * scale));
        if (_rw != dw || _rh != dh || _rgb.Length != dw * dh * 3)
        {
            _rw = dw;
            _rh = dh;
            _rgb = new byte[dw * dh * 3];
        }

        var rgb = _rgb;
        float sxStep = (float)w / dw;
        float syStep = (float)h / dh;
        int di = 0;
        for (int y = 0; y < dh; y++)
        {
            float sy = (y + 0.5f) * syStep - 0.5f;
            if (sy < 0) sy = 0; else if (sy > h - 1) sy = h - 1;
            for (int x = 0; x < dw; x++)
            {
                float sx = (x + 0.5f) * sxStep - 0.5f;
                if (sx < 0) sx = 0; else if (sx > w - 1) sx = w - 1;
                SampleNv12ToRgb(nv12, w, h, sx, sy, out byte r, out byte g, out byte b);
                rgb[di++] = r;
                rgb[di++] = g;
                rgb[di++] = b;
            }
        }
    }

    /// <summary>NV12 (limited range) → RGB, билинейная выборка яркости и цветности.</summary>
    private static void SampleNv12ToRgb(byte[] nv12, int w, int h, float sx, float sy, out byte rOut, out byte gOut, out byte bOut)
    {
        int x0 = (int)sx, y0 = (int)sy;
        int x1 = x0 + 1 < w ? x0 + 1 : x0;
        int y1 = y0 + 1 < h ? y0 + 1 : y0;
        float fx = sx - x0, fy = sy - y0;
        int yRow0 = y0 * w, yRow1 = y1 * w;
        float yv = nv12[yRow0 + x0] * (1 - fx) * (1 - fy) + nv12[yRow0 + x1] * fx * (1 - fy) +
                   nv12[yRow1 + x0] * (1 - fx) * fy + nv12[yRow1 + x1] * fx * fy;

        int uw = w >> 1, uh = h >> 1;
        float ux = sx * 0.5f, uy = sy * 0.5f;
        if (ux > uw - 1) ux = uw - 1;
        if (uy > uh - 1) uy = uh - 1;
        if (ux < 0) ux = 0;
        if (uy < 0) uy = 0;
        int ux0 = (int)ux, uy0 = (int)uy;
        int ux1 = ux0 + 1 < uw ? ux0 + 1 : ux0;
        int uy1 = uy0 + 1 < uh ? uy0 + 1 : uy0;
        float fux = ux - ux0, fuy = uy - uy0;
        int uvBase = w * h;
        int uv00 = uvBase + uy0 * w + ux0 * 2;
        int uv10 = uvBase + uy0 * w + ux1 * 2;
        int uv01 = uvBase + uy1 * w + ux0 * 2;
        int uv11 = uvBase + uy1 * w + ux1 * 2;
        float w00 = (1 - fux) * (1 - fuy), w10 = fux * (1 - fuy), w01 = (1 - fux) * fuy, w11 = fux * fuy;
        float u = nv12[uv00] * w00 + nv12[uv10] * w10 + nv12[uv01] * w01 + nv12[uv11] * w11;
        float v = nv12[uv00 + 1] * w00 + nv12[uv10 + 1] * w10 + nv12[uv01 + 1] * w01 + nv12[uv11 + 1] * w11;

        float c = yv - 16f, d = u - 128f, e = v - 128f;
        float r = (298f * c + 409f * e + 128f) / 256f;
        float g = (298f * c - 100f * d - 208f * e + 128f) / 256f;
        float b = (298f * c + 516f * d + 128f) / 256f;
        rOut = (byte)(r < 0 ? 0 : r > 255 ? 255 : (int)MathF.Round(r));
        gOut = (byte)(g < 0 ? 0 : g > 255 ? 255 : (int)MathF.Round(g));
        bOut = (byte)(b < 0 ? 0 : b > 255 ? 255 : (int)MathF.Round(b));
    }

    private static void SampleRgb(byte[] rgb, int w, int h, float sx, float sy, out float r, out float g, out float b, bool zeroOutOfBounds)
    {
        if (sx < 0 || sy < 0 || sx > w - 1 || sy > h - 1)
        {
            if (zeroOutOfBounds)
            {
                r = g = b = 0;
                return;
            }
            if (sx < 0) sx = 0; else if (sx > w - 1) sx = w - 1;
            if (sy < 0) sy = 0; else if (sy > h - 1) sy = h - 1;
        }
        int x0 = (int)sx, y0 = (int)sy;
        int x1 = x0 + 1 < w ? x0 + 1 : x0;
        int y1 = y0 + 1 < h ? y0 + 1 : y0;
        float fx = sx - x0, fy = sy - y0;
        int i00 = (y0 * w + x0) * 3, i10 = (y0 * w + x1) * 3, i01 = (y1 * w + x0) * 3, i11 = (y1 * w + x1) * 3;
        float w00 = (1 - fx) * (1 - fy), w10 = fx * (1 - fy), w01 = (1 - fx) * fy, w11 = fx * fy;
        r = rgb[i00] * w00 + rgb[i10] * w10 + rgb[i01] * w01 + rgb[i11] * w11;
        g = rgb[i00 + 1] * w00 + rgb[i10 + 1] * w10 + rgb[i01 + 1] * w01 + rgb[i11 + 1] * w11;
        b = rgb[i00 + 2] * w00 + rgb[i10 + 2] * w10 + rgb[i01 + 2] * w01 + rgb[i11 + 2] * w11;
    }

    // ------------------------------------------------------------ детектор ладони (192×192)

    private List<PalmCandidate> DetectPalms()
    {
        int dw = _rw, dh = _rh;
        float ratio = Math.Min((float)PalmSize / dw, (float)PalmSize / dh);
        int rw = Math.Max(1, (int)(dw * ratio));
        int rh = Math.Max(1, (int)(dh * ratio));
        int left = (PalmSize - rw) / 2;
        int top = (PalmSize - rh) / 2;
        float padBiasX = left / ratio;
        float padBiasY = top / ratio;

        Array.Clear(_palmInput, 0, _palmInput.Length);
        int di = 0;
        for (int y = 0; y < PalmSize; y++)
        {
            bool inY = y >= top && y < top + rh;
            float sy = (y - top + 0.5f) / ratio - 0.5f;
            for (int x = 0; x < PalmSize; x++, di += 3)
            {
                if (!inY || x < left || x >= left + rw) continue;
                float sx = (x - left + 0.5f) / ratio - 0.5f;
                SampleRgb(_rgb, dw, dh, sx, sy, out float r, out float g, out float b, false);
                _palmInput[di] = r * (1f / 255f);
                _palmInput[di + 1] = g * (1f / 255f);
                _palmInput[di + 2] = b * (1f / 255f);
            }
        }

        float[] raw;
        float[] scores;
        var tensor = new DenseTensor<float>(new Memory<float>(_palmInput), new[] { 1, PalmSize, PalmSize, 3 });
        using (var results = _palmSession!.Run(new[] { NamedOnnxValue.CreateFromTensor("input_1", tensor) }))
        {
            var boxesT = results.First(o => o.Name == "Identity").AsTensor<float>();
            var scoresT = results.First(o => o.Name == "Identity_1").AsTensor<float>();
            raw = boxesT.ToArray();       // [1, 2016, 18]
            scores = scoresT.ToArray();   // [1, 2016, 1]
        }

        float scale = Math.Max(dw, dh);
        float scaleX = scale, scaleY = scale;
        var candidates = new List<PalmCandidate>();
        for (int i = 0; i < PalmAnchors.Count; i++)
        {
            float logit = scores[i];
            float score = 1f / (1f + MathF.Exp(-logit));
            if (score < PalmScoreThreshold) continue;

            int off = i * 18;
            float cxyX = raw[off] / PalmSize, cxyY = raw[off + 1] / PalmSize;
            float whX = raw[off + 2] / PalmSize, whY = raw[off + 3] / PalmSize;
            float ax = PalmAnchors.Values[i * 2], ay = PalmAnchors.Values[i * 2 + 1];
            float x1 = (cxyX - whX * 0.5f + ax) * scaleX - padBiasX;
            float y1 = (cxyY - whY * 0.5f + ay) * scaleY - padBiasY;
            float x2 = (cxyX + whX * 0.5f + ax) * scaleX - padBiasX;
            float y2 = (cxyY + whY * 0.5f + ay) * scaleY - padBiasY;

            var c = new PalmCandidate { Score = score, X1 = x1, Y1 = y1, X2 = x2, Y2 = y2 };
            for (int k = 0; k < 7; k++)
            {
                float lx = raw[off + 4 + k * 2] / PalmSize;
                float ly = raw[off + 5 + k * 2] / PalmSize;
                c.Landmarks[k * 2] = (lx + ax) * scaleX - padBiasX;
                c.Landmarks[k * 2 + 1] = (ly + ay) * scaleY - padBiasY;
            }
            candidates.Add(c);
        }

        if (candidates.Count <= 1)
            return candidates;

        // NMS (IoU 0.3), максимум 2 руки
        candidates.Sort((a, b) => b.Score.CompareTo(a.Score));
        var kept = new List<PalmCandidate>();
        foreach (var c in candidates)
        {
            bool ok = true;
            foreach (var k in kept)
            {
                if (IoU(c, k) >= PalmNmsThreshold)
                {
                    ok = false;
                    break;
                }
            }
            if (ok)
            {
                kept.Add(c);
                if (kept.Count >= 2) break;
            }
        }
        return kept;
    }

    private static float IoU(PalmCandidate a, PalmCandidate b)
    {
        float ix1 = Math.Max(a.X1, b.X1), iy1 = Math.Max(a.Y1, b.Y1);
        float ix2 = Math.Min(a.X2, b.X2), iy2 = Math.Min(a.Y2, b.Y2);
        float iw = Math.Max(0, ix2 - ix1), ih = Math.Max(0, iy2 - iy1);
        float inter = iw * ih;
        float areaA = Math.Max(0, a.X2 - a.X1) * Math.Max(0, a.Y2 - a.Y1);
        float areaB = Math.Max(0, b.X2 - b.X1) * Math.Max(0, b.Y2 - b.Y1);
        float uni = areaA + areaB - inter;
        return uni > 1e-6f ? inter / uni : 0f;
    }

    // ------------------------------------------------------------ модель 21 точки (224×224)

    private HandResult? EstimateHand(PalmCandidate palm)
    {
        int sw = _rw, sh = _rh;
        var first = CropAndPad(_rgb, sw, sh, palm.X1, palm.Y1, palm.X2, palm.Y2, true);
        if (first.Size <= 0) return null;

        float padBiasX = first.BiasX, padBiasY = first.BiasY;
        // bbox и 7 точек ладони в координатах первого квадратного кропа
        float bx1 = palm.X1 - padBiasX, by1 = palm.Y1 - padBiasY;
        float bx2 = palm.X2 - padBiasX, by2 = palm.Y2 - padBiasY;
        var lm = new float[14];
        for (int i = 0; i < 14; i += 2)
        {
            lm[i] = palm.Landmarks[i] - padBiasX;
            lm[i + 1] = palm.Landmarks[i + 1] - padBiasY;
        }

        // поворот кисти: ось от основания ладони (0) к основанию среднего пальца (2 из 7)
        float p1x = lm[0], p1y = lm[1];
        float p2x = lm[4], p2y = lm[5];
        double radians = Math.PI / 2.0 - Math.Atan2(-(p2y - p1y), p2x - p1x);
        radians -= 2.0 * Math.PI * Math.Floor((radians + Math.PI) / (2.0 * Math.PI));
        double angleDeg = radians * 180.0 / Math.PI;
        double angleRad = angleDeg * Math.PI / 180.0;
        double ca = Math.Cos(angleRad), sa = Math.Sin(angleRad);
        double cx = (bx1 + bx2) / 2.0, cy = (by1 + by2) / 2.0;
        // cv2.getRotationMatrix2D(center, angleDeg, 1.0)
        double m00 = ca, m01 = sa, m02 = (1 - ca) * cx - sa * cy;
        double m10 = -sa, m11 = ca, m12 = sa * cx + (1 - ca) * cy;

        int side = first.Size;
        var rotated = RotateRgb(first.Rgb, side, side, m00, m01, m02, m10, m11, m12);
        var rlm = new float[14];
        float rminX = float.MaxValue, rminY = float.MaxValue, rmaxX = float.MinValue, rmaxY = float.MinValue;
        for (int i = 0; i < 14; i += 2)
        {
            double x = lm[i], y = lm[i + 1];
            double rx = m00 * x + m01 * y + m02;
            double ry = m10 * x + m11 * y + m12;
            rlm[i] = (float)rx;
            rlm[i + 1] = (float)ry;
            if (rx < rminX) rminX = (float)rx;
            if (rx > rmaxX) rmaxX = (float)rx;
            if (ry < rminY) rminY = (float)ry;
            if (ry > rmaxY) rmaxY = (float)ry;
        }

        var second = CropAndPad(rotated, side, side, rminX, rminY, rmaxX, rmaxY, false);
        if (second.Size <= 0) return null;

        // resize кропа в 224×224 (билинейно) → RGB float / 255
        int di = 0;
        float srcScale = (float)second.Size / HandSize;
        for (int y = 0; y < HandSize; y++)
        {
            float sy = (y + 0.5f) * srcScale - 0.5f;
            for (int x = 0; x < HandSize; x++, di += 3)
            {
                float sx = (x + 0.5f) * srcScale - 0.5f;
                SampleRgb(second.Rgb, second.Size, second.Size, sx, sy, out float r, out float g, out float b, false);
                _handInput[di] = r * (1f / 255f);
                _handInput[di + 1] = g * (1f / 255f);
                _handInput[di + 2] = b * (1f / 255f);
            }
        }

        float[] rawLm, rawWorld;
        float conf, handedness;
        var tensor = new DenseTensor<float>(new Memory<float>(_handInput), new[] { 1, HandSize, HandSize, 3 });
        using (var results = _handSession!.Run(new[] { NamedOnnxValue.CreateFromTensor("input_1", tensor) }))
        {
            rawLm = results.First(o => o.Name == "Identity").AsTensor<float>().ToArray();     // [1,63]
            conf = results.First(o => o.Name == "Identity_1").AsTensor<float>().ToArray()[0];
            handedness = results.First(o => o.Name == "Identity_2").AsTensor<float>().ToArray()[0];
            rawWorld = results.First(o => o.Name == "Identity_3").AsTensor<float>().ToArray(); // [1,63]
        }
        if (conf < HandConfidenceThreshold) return null;

        // Постобработка (как в mp_handpose.py): нормализованные координаты 224×224 → пиксели исходного кадра
        double bwhx = second.X2 - second.X1, bwhy = second.Y2 - second.Y1;
        double scaleFactor = Math.Max(bwhx / HandSize, bwhy / HandSize);
        if (scaleFactor <= 1e-9) return null;

        // Обратная матрица вращения первого кропа
        double invTx = -(ca * m02 - sa * m12);
        double invTy = -(sa * m02 + ca * m12);
        double ocx = ca * cx - sa * cy + invTx;
        double ocy = sa * cx + ca * cy + invTy;

        var result = new HandResult { Confidence = conf, ImageW = sw, ImageH = sh };
        float worldEnergy = 0f;
        for (int i = 0; i < 21; i++)
        {
            double lx = (rawLm[i * 3] - HandSize / 2.0) * scaleFactor;
            double ly = (rawLm[i * 3 + 1] - HandSize / 2.0) * scaleFactor;
            // поворот обратно (координатная матрица поворота на угол angleDeg)
            double rlx = lx * ca - ly * sa;
            double rly = lx * sa + ly * ca;
            result.X[i] = (float)(rlx + ocx + padBiasX);
            result.Y[i] = (float)(rly + ocy + padBiasY);
            float wx = rawWorld[i * 3], wy = rawWorld[i * 3 + 1], wz = rawWorld[i * 3 + 2];
            result.WorldX[i] = wx;
            result.WorldY[i] = wy;
            result.WorldZ[i] = wz;
            worldEnergy += Math.Abs(wx) + Math.Abs(wy) + Math.Abs(wz);
        }
        result.HasWorld = worldEnergy > 1e-4f;
        _ = handedness;
        return result;
    }

    /// <summary>Кроп области ладони с расширением и дополнением до квадрата (аналог _cropAndPadFromPalm).</summary>
    private static CropResult CropAndPad(byte[] rgb, int w, int h, float x1, float y1, float x2, float y2, bool forRotation)
    {
        float shiftX = 0f;
        float shiftY = forRotation ? 0f : -0.4f;
        float whX = x2 - x1, whY = y2 - y1;
        x1 += shiftX * whX; x2 += shiftX * whX;
        y1 += shiftY * whY; y2 += shiftY * whY;
        float cx = (x1 + x2) / 2f, cy = (y1 + y2) / 2f;
        whX = x2 - x1; whY = y2 - y1;
        float enlarge = forRotation ? 4f : 3f;
        float halfX = whX * enlarge / 2f, halfY = whY * enlarge / 2f;
        x1 = cx - halfX; x2 = cx + halfX; y1 = cy - halfY; y2 = cy + halfY;
        int ix1 = Math.Clamp((int)x1, 0, w);
        int iy1 = Math.Clamp((int)y1, 0, h);
        int ix2 = Math.Clamp((int)x2, 0, w);
        int iy2 = Math.Clamp((int)y2, 0, h);
        int cropW = ix2 - ix1, cropH = iy2 - iy1;
        if (cropW <= 0 || cropH <= 0)
            return new CropResult(Array.Empty<byte>(), 0, 0, 0, 0, 0, 0, 0);

        int side = forRotation ? (int)Math.Sqrt((double)cropW * cropW + (double)cropH * cropH) : Math.Max(cropW, cropH);
        if (side < 1) side = 1;
        int padW = side - cropW, padH = side - cropH;
        int left = padW / 2, top = padH / 2;
        var dst = new byte[side * side * 3];
        for (int row = 0; row < cropH; row++)
        {
            int srcRow = ((iy1 + row) * w + ix1) * 3;
            int dstRow = ((top + row) * side + left) * 3;
            Buffer.BlockCopy(rgb, srcRow, dst, dstRow, cropW * 3);
        }
        return new CropResult(dst, side, ix1, iy1, ix2, iy2, ix1 - left, iy1 - top);
    }

    /// <summary>Аффинное вращение RGB-изображения (билинейно, за границами — чёрный).</summary>
    private static byte[] RotateRgb(byte[] src, int w, int h, double m00, double m01, double m02, double m10, double m11, double m12)
    {
        // Inverse of [[m00, m01, m02], [m10, m11, m12]] with rotation matrix scale 1
        double det = m00 * m11 - m01 * m10;
        if (Math.Abs(det) < 1e-12) det = 1e-12;
        double i00 = m11 / det, i01 = -m01 / det;
        double i10 = -m10 / det, i11 = m00 / det;
        double itx = -(i00 * m02 + i01 * m12);
        double ity = -(i10 * m02 + i11 * m12);

        var dst = new byte[w * h * 3];
        int di = 0;
        for (int y = 0; y < h; y++)
        {
            for (int x = 0; x < w; x++, di += 3)
            {
                double sx = i00 * x + i01 * y + itx;
                double sy = i10 * x + i11 * y + ity;
                if (sx < 0 || sy < 0 || sx > w - 1 || sy > h - 1) continue;
                SampleRgb(src, w, h, (float)sx, (float)sy, out float r, out float g, out float b, false);
                dst[di] = (byte)Math.Clamp((int)MathF.Round(r), 0, 255);
                dst[di + 1] = (byte)Math.Clamp((int)MathF.Round(g), 0, 255);
                dst[di + 2] = (byte)Math.Clamp((int)MathF.Round(b), 0, 255);
            }
        }
        return dst;
    }

    public void Dispose()
    {
        if (_disposed) return;
        _disposed = true;
        try { _palmSession?.Dispose(); } catch { }
        try { _handSession?.Dispose(); } catch { }
        _palmSession = null;
        _handSession = null;
    }
}
