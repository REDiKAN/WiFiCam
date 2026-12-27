namespace WiFiCam.Services;

/// <summary>
/// Преобразования кадров: YUV420P/NV12 → NV12 (зеркало, поворот 0/90/180/270°, портретная вставка)
/// и NV12 → BGRA для превью.
/// </summary>
public static unsafe class Nv12Converter
{
    /// <summary>YUV420P (плоскости Y, U, V) → упакованный NV12 (Y, затем UV), с отражением.</summary>
    public static void FromYuv420p(byte* y, byte* u, byte* v, int ys, int us, int vs,
        int w, int h, byte[] dst, bool flipH, bool flipV)
    {
        fixed (byte* d = dst)
        {
            byte* dy = d;
            byte* duv = d + (long)w * h;

            for (int row = 0; row < h; row++)
            {
                int sr = flipV ? h - 1 - row : row;
                byte* s = y + (long)sr * ys;
                byte* dp = dy + (long)row * w;
                if (!flipH)
                {
                    Buffer.MemoryCopy(s, dp, w, w);
                }
                else
                {
                    for (int x = 0; x < w; x++) dp[x] = s[w - 1 - x];
                }
            }

            int cw = w / 2, ch = h / 2;
            for (int row = 0; row < ch; row++)
            {
                int sr = flipV ? ch - 1 - row : row;
                byte* su = u + (long)sr * us;
                byte* sv = v + (long)sr * vs;
                byte* dp = duv + (long)row * w;
                if (!flipH)
                {
                    for (int x = 0; x < cw; x++)
                    {
                        dp[2 * x] = su[x];
                        dp[2 * x + 1] = sv[x];
                    }
                }
                else
                {
                    for (int x = 0; x < cw; x++)
                    {
                        int sx = cw - 1 - x;
                        dp[2 * x] = su[sx];
                        dp[2 * x + 1] = sv[sx];
                    }
                }
            }
        }
    }

    /// <summary>NV12 → NV12 с отражением.</summary>
    public static void FromNv12(byte* src, int srcStride, int w, int h, byte[] dst, bool flipH, bool flipV)
    {
        fixed (byte* d = dst)
        {
            byte* dy = d;
            byte* duv = d + (long)w * h;

            for (int row = 0; row < h; row++)
            {
                int sr = flipV ? h - 1 - row : row;
                byte* s = src + (long)sr * srcStride;
                byte* dp = dy + (long)row * w;
                if (!flipH) Buffer.MemoryCopy(s, dp, w, w);
                else for (int x = 0; x < w; x++) dp[x] = s[w - 1 - x];
            }

            for (int row = 0; row < h / 2; row++)
            {
                int sr = flipV ? (h / 2 - 1 - row) : row;
                byte* s = src + (long)srcStride * h + (long)sr * srcStride;
                byte* dp = duv + (long)row * w;
                if (!flipH)
                {
                    Buffer.MemoryCopy(s, dp, w, w);
                }
                else
                {
                    for (int x = 0; x < w / 2; x++)
                    {
                        int sx = w / 2 - 1 - x;
                        dp[2 * x] = s[2 * sx];
                        dp[2 * x + 1] = s[2 * sx + 1];
                    }
                }
            }
        }
    }

    /// <summary>Приводит угол поворота к 0/90/180/270 (кратно 90°).</summary>
    public static int NormalizeRotation(int rotation)
    {
        int r = ((rotation % 360) + 360) % 360;
        return r == 90 || r == 180 || r == 270 ? r : 0;
    }

    /// <summary>
    /// YUV420P → NV12 с поворотом (0/90/180/270, 90° по часовой стрелке) и горизонтальным
    /// зеркалом итогового изображения. Для 90/270 вертикальная картинка билинейно вписывается
    /// по высоте в кадр w×h и центрируется на чёрном фоне (Y=16, UV=128).
    /// </summary>
    public static void ComposeYuv420ToNv12(byte* y, byte* u, byte* v, int ys, int us, int vs,
        int w, int h, byte[] dst, int rotation, bool mirror, byte[]? scratch = null)
    {
        rotation = NormalizeRotation(rotation);
        if (rotation == 0 || rotation == 180)
        {
            bool flipV = rotation == 180;
            bool flipH = mirror ^ flipV;
            FromYuv420p(y, u, v, ys, us, vs, w, h, dst, flipH, flipV);
            return;
        }

        int len = w * h * 3 / 2;
        byte[] rot = scratch != null && scratch.Length >= len ? scratch : new byte[len];
        fixed (byte* d = dst)
        fixed (byte* r = rot)
        {
            // Повёрнутый кадр имеет размеры h×w (ширина×высота).
            RotatePlane(y, ys, w, h, r, rotation, mirror);
            RotateChromaYuv420(u, v, us, vs, w / 2, h / 2, r + (long)w * h, rotation, mirror);
            ScaleRotatedNv12(r, h, w, d, w, h);
        }
    }

    /// <summary>
    /// NV12 → NV12 с поворотом (0/90/180/270, 90° по часовой стрелке) и горизонтальным
    /// зеркалом итогового изображения. Для 90/270 — вписывание по высоте на чёрном фоне.
    /// </summary>
    public static void ComposeNv12(byte* src, int srcStride, int w, int h, byte[] dst,
        int rotation, bool mirror, byte[]? scratch = null)
    {
        rotation = NormalizeRotation(rotation);
        if (rotation == 0 || rotation == 180)
        {
            bool flipV = rotation == 180;
            bool flipH = mirror ^ flipV;
            FromNv12(src, srcStride, w, h, dst, flipH, flipV);
            return;
        }

        int len = w * h * 3 / 2;
        byte[] rot = scratch != null && scratch.Length >= len ? scratch : new byte[len];
        fixed (byte* d = dst)
        fixed (byte* r = rot)
        {
            RotatePlane(src, srcStride, w, h, r, rotation, mirror);
            byte* srcUv = src + (long)srcStride * h;
            RotateChromaNv12(srcUv, srcStride, w / 2, h / 2, r + (long)w * h, rotation, mirror);
            ScaleRotatedNv12(r, h, w, d, w, h);
        }
    }

    // ------------------------------------------------- поворот 90°/270° (тайлами)

    /// <summary>Поворот плоскости (Y или отдельной плоскости) с зеркалом итогового изображения.</summary>
    private static void RotatePlane(byte* src, int srcStride, int sw, int sh, byte* dst,
        int rotation, bool mirror)
    {
        // При повороте на 90/270 dst имеет размеры sh×sw (ширина×высота).
        int dw = sh, dh = sw;
        const int Tile = 32;
        for (int dy0 = 0; dy0 < dh; dy0 += Tile)
        {
            int dyEnd = Math.Min(dy0 + Tile, dh);
            for (int dx0 = 0; dx0 < dw; dx0 += Tile)
            {
                int dxEnd = Math.Min(dx0 + Tile, dw);
                for (int dy = dy0; dy < dyEnd; dy++)
                {
                    byte* drow = dst + (long)dy * dw;
                    if (rotation == 90)
                    {
                        int srcX = dy;
                        if (!mirror)
                        {
                            // dest(dx,dy) = src(dy, sh-1-dx)
                            byte* sp = src + (long)(sh - 1 - dx0) * srcStride + srcX;
                            for (int dx = dx0; dx < dxEnd; dx++, sp -= srcStride)
                                drow[dx] = *sp;
                        }
                        else
                        {
                            // зеркало: dest(dx,dy) = src(dy, dx)
                            byte* sp = src + (long)dx0 * srcStride + srcX;
                            for (int dx = dx0; dx < dxEnd; dx++, sp += srcStride)
                                drow[dx] = *sp;
                        }
                    }
                    else // 270
                    {
                        int srcX = sw - 1 - dy;
                        if (!mirror)
                        {
                            // dest(dx,dy) = src(sw-1-dy, dx)
                            byte* sp = src + (long)dx0 * srcStride + srcX;
                            for (int dx = dx0; dx < dxEnd; dx++, sp += srcStride)
                                drow[dx] = *sp;
                        }
                        else
                        {
                            // зеркало: dest(dx,dy) = src(sw-1-dy, sh-1-dx)
                            byte* sp = src + (long)(sh - 1 - dx0) * srcStride + srcX;
                            for (int dx = dx0; dx < dxEnd; dx++, sp -= srcStride)
                                drow[dx] = *sp;
                        }
                    }
                }
            }
        }
    }

    /// <summary>Поворот хромы YUV420P (раздельные U/V) в упакованную UV-плоскость NV12.</summary>
    private static void RotateChromaYuv420(byte* u, byte* v, int us, int vs, int sw, int sh,
        byte* dst, int rotation, bool mirror)
    {
        int dw = sh, dh = sw;
        const int Tile = 32;
        for (int dy0 = 0; dy0 < dh; dy0 += Tile)
        {
            int dyEnd = Math.Min(dy0 + Tile, dh);
            for (int dx0 = 0; dx0 < dw; dx0 += Tile)
            {
                int dxEnd = Math.Min(dx0 + Tile, dw);
                for (int dy = dy0; dy < dyEnd; dy++)
                {
                    byte* drow = dst + (long)dy * dw * 2;
                    if (rotation == 90)
                    {
                        int srcX = dy;
                        if (!mirror)
                        {
                            byte* up = u + (long)(sh - 1 - dx0) * us + srcX;
                            byte* vp = v + (long)(sh - 1 - dx0) * vs + srcX;
                            for (int dx = dx0; dx < dxEnd; dx++, up -= us, vp -= vs)
                            {
                                drow[2 * dx] = *up;
                                drow[2 * dx + 1] = *vp;
                            }
                        }
                        else
                        {
                            byte* up = u + (long)dx0 * us + srcX;
                            byte* vp = v + (long)dx0 * vs + srcX;
                            for (int dx = dx0; dx < dxEnd; dx++, up += us, vp += vs)
                            {
                                drow[2 * dx] = *up;
                                drow[2 * dx + 1] = *vp;
                            }
                        }
                    }
                    else // 270
                    {
                        int srcX = sw - 1 - dy;
                        if (!mirror)
                        {
                            byte* up = u + (long)dx0 * us + srcX;
                            byte* vp = v + (long)dx0 * vs + srcX;
                            for (int dx = dx0; dx < dxEnd; dx++, up += us, vp += vs)
                            {
                                drow[2 * dx] = *up;
                                drow[2 * dx + 1] = *vp;
                            }
                        }
                        else
                        {
                            byte* up = u + (long)(sh - 1 - dx0) * us + srcX;
                            byte* vp = v + (long)(sh - 1 - dx0) * vs + srcX;
                            for (int dx = dx0; dx < dxEnd; dx++, up -= us, vp -= vs)
                            {
                                drow[2 * dx] = *up;
                                drow[2 * dx + 1] = *vp;
                            }
                        }
                    }
                }
            }
        }
    }

    /// <summary>Поворот хромы NV12 (интерлив U/V) в UV-плоскость результата.</summary>
    private static void RotateChromaNv12(byte* srcUv, int stride, int sw, int sh, byte* dst,
        int rotation, bool mirror)
    {
        int dw = sh, dh = sw;
        const int Tile = 32;
        for (int dy0 = 0; dy0 < dh; dy0 += Tile)
        {
            int dyEnd = Math.Min(dy0 + Tile, dh);
            for (int dx0 = 0; dx0 < dw; dx0 += Tile)
            {
                int dxEnd = Math.Min(dx0 + Tile, dw);
                for (int dy = dy0; dy < dyEnd; dy++)
                {
                    byte* drow = dst + (long)dy * dw * 2;
                    if (rotation == 90)
                    {
                        int srcX = dy;
                        if (!mirror)
                        {
                            byte* sp = srcUv + (long)(sh - 1 - dx0) * stride + srcX * 2;
                            for (int dx = dx0; dx < dxEnd; dx++, sp -= stride)
                            {
                                drow[2 * dx] = sp[0];
                                drow[2 * dx + 1] = sp[1];
                            }
                        }
                        else
                        {
                            byte* sp = srcUv + (long)dx0 * stride + srcX * 2;
                            for (int dx = dx0; dx < dxEnd; dx++, sp += stride)
                            {
                                drow[2 * dx] = sp[0];
                                drow[2 * dx + 1] = sp[1];
                            }
                        }
                    }
                    else // 270
                    {
                        int srcX = sw - 1 - dy;
                        if (!mirror)
                        {
                            byte* sp = srcUv + (long)dx0 * stride + srcX * 2;
                            for (int dx = dx0; dx < dxEnd; dx++, sp += stride)
                            {
                                drow[2 * dx] = sp[0];
                                drow[2 * dx + 1] = sp[1];
                            }
                        }
                        else
                        {
                            byte* sp = srcUv + (long)(sh - 1 - dx0) * stride + srcX * 2;
                            for (int dx = dx0; dx < dxEnd; dx++, sp -= stride)
                            {
                                drow[2 * dx] = sp[0];
                                drow[2 * dx + 1] = sp[1];
                            }
                        }
                    }
                }
            }
        }
    }

    // ------------------------------------- билинейное масштабирование NV12 → NV12

    private sealed class AxisTable
    {
        public readonly int[] I0;
        public readonly int[] I1;
        public readonly int[] W;

        public AxisTable(int[] i0, int[] i1, int[] w)
        {
            I0 = i0;
            I1 = i1;
            W = w;
        }
    }

    private static readonly object AxisLock = new();
    private static readonly Dictionary<(int Src, int Dst), AxisTable> AxisCache = new();

    private static AxisTable GetAxisTable(int srcLen, int dstLen)
    {
        var key = (srcLen, dstLen);
        lock (AxisLock)
        {
            if (AxisCache.TryGetValue(key, out var t)) return t;
            t = BuildAxisTable(srcLen, dstLen);
            AxisCache[key] = t;
            return t;
        }
    }

    private static AxisTable BuildAxisTable(int srcLen, int dstLen)
    {
        var i0 = new int[dstLen];
        var i1 = new int[dstLen];
        var w = new int[dstLen];
        double scale = (double)dstLen / srcLen;
        for (int i = 0; i < dstLen; i++)
        {
            // Центр пикселя назначения → центр пикселя источника
            double pos = (i + 0.5) / scale - 0.5;
            if (pos <= 0)
            {
                i0[i] = 0;
                i1[i] = 0;
                w[i] = 0;
                continue;
            }
            if (pos >= srcLen - 1)
            {
                i0[i] = srcLen - 1;
                i1[i] = srcLen - 1;
                w[i] = 0;
                continue;
            }
            int s0 = (int)pos;
            int wi = (int)Math.Round((pos - s0) * 256.0);
            if (wi <= 0)
            {
                i0[i] = s0;
                i1[i] = s0;
                w[i] = 0;
            }
            else if (wi >= 256)
            {
                i0[i] = s0 + 1;
                i1[i] = s0 + 1;
                w[i] = 0;
            }
            else
            {
                i0[i] = s0;
                i1[i] = s0 + 1;
                w[i] = wi;
            }
        }
        return new AxisTable(i0, i1, w);
    }

    /// <summary>Округляет до ближайшего чётного (для выравнивания хромы 4:2:0).</summary>
    private static int RoundEven(double v)
    {
        int n = (int)Math.Round(v, MidpointRounding.AwayFromZero);
        if ((n & 1) != 0)
            n += n > v ? -1 : 1;
        return n;
    }

    /// <summary>
    /// Вписывает повёрнутый NV12 (rw×rh) в canvasW×canvasH по высоте (или по ширине, если
    /// картинка шире кадра), центрирует на чёрном фоне (Y=16, UV=128), масштабирует билинейно.
    /// </summary>
    private static void ScaleRotatedNv12(byte* src, int rw, int rh, byte* dst, int canvasW, int canvasH)
    {
        double scale = Math.Min((double)canvasW / rw, (double)canvasH / rh);
        int dstW = RoundEven(rw * scale);
        int dstH = RoundEven(rh * scale);
        int maxW = canvasW & ~1;
        int maxH = canvasH & ~1;
        if (dstW > maxW) dstW = maxW;
        if (dstH > maxH) dstH = maxH;
        if (dstW < 2) dstW = 2;
        if (dstH < 2) dstH = 2;
        int x0 = ((canvasW - dstW) / 2) & ~1;
        int y0 = ((canvasH - dstH) / 2) & ~1;
        if (x0 < 0) x0 = 0;
        if (y0 < 0) y0 = 0;

        long ySize = (long)canvasW * canvasH;
        new Span<byte>(dst, (int)ySize).Fill(16);
        new Span<byte>(dst + ySize, (int)(ySize / 2)).Fill(128);

        // Y-плоскость
        AxisTable tx = GetAxisTable(rw, dstW);
        AxisTable ty = GetAxisTable(rh, dstH);
        int[] ix0 = tx.I0, ix1 = tx.I1, iwx = tx.W;
        for (int oy = 0; oy < dstH; oy++)
        {
            int sy0 = ty.I0[oy], sy1 = ty.I1[oy], wy = ty.W[oy];
            byte* s0 = src + (long)sy0 * rw;
            byte* s1 = src + (long)sy1 * rw;
            byte* drow = dst + (long)(y0 + oy) * canvasW + x0;
            if (wy == 0)
            {
                for (int ox = 0; ox < dstW; ox++)
                {
                    int wx = iwx[ox];
                    int v = s0[ix0[ox]] * (256 - wx) + s0[ix1[ox]] * wx;
                    drow[ox] = (byte)((v + 128) >> 8);
                }
            }
            else
            {
                int wy1 = 256 - wy;
                for (int ox = 0; ox < dstW; ox++)
                {
                    int sx0 = ix0[ox], sx1 = ix1[ox], wx = iwx[ox], wx1 = 256 - wx;
                    int a = s0[sx0] * wx1 + s0[sx1] * wx;
                    int b = s1[sx0] * wx1 + s1[sx1] * wx;
                    drow[ox] = (byte)((a * wy1 + b * wy + 32768) >> 16);
                }
            }
        }

        // UV-плоскость (интерлив, шаг строки результата = canvasW байт)
        int cdw = dstW >> 1, cdh = dstH >> 1;
        AxisTable cx = GetAxisTable(rw >> 1, cdw);
        AxisTable cy = GetAxisTable(rh >> 1, cdh);
        byte* suv = src + (long)rw * rh;
        byte* duv = dst + ySize;
        int uvX = x0; // x0 чётный: смещение в байтах UV-строки = 2*(x0/2) = x0
        int uvY = y0 >> 1;
        for (int oy = 0; oy < cdh; oy++)
        {
            int sy0 = cy.I0[oy], sy1 = cy.I1[oy], wy = cy.W[oy];
            int wy1 = 256 - wy;
            byte* s0 = suv + (long)sy0 * rw;
            byte* s1 = suv + (long)sy1 * rw;
            byte* drow = duv + (long)(uvY + oy) * canvasW + uvX;
            for (int ox = 0; ox < cdw; ox++)
            {
                int sx0 = cx.I0[ox] * 2, sx1 = cx.I1[ox] * 2;
                int wx = cx.W[ox], wx1 = 256 - wx;
                int aU = s0[sx0] * wx1 + s0[sx1] * wx;
                int aV = s0[sx0 + 1] * wx1 + s0[sx1 + 1] * wx;
                int bU = s1[sx0] * wx1 + s1[sx1] * wx;
                int bV = s1[sx0 + 1] * wx1 + s1[sx1 + 1] * wx;
                int uu = (aU * wy1 + bU * wy + 32768) >> 16;
                int vv = (aV * wy1 + bV * wy + 32768) >> 16;
                drow[2 * ox] = (byte)uu;
                drow[2 * ox + 1] = (byte)vv;
            }
        }
    }

    /// <summary>NV12 (w×h) → BGRA32 (dw×dh) методом ближайшего соседа (для превью).</summary>
    public static void ToBgraScaled(byte* nv12, int sw, int sh, byte* dst, int dstStride, int dw, int dh)
    {
        byte* uvBase = nv12 + (long)sw * sh;
        for (int y = 0; y < dh; y++)
        {
            int sy = (int)((long)y * sh / dh);
            if (sy >= sh) sy = sh - 1;
            byte* yRow = nv12 + (long)sy * sw;
            byte* uvRow = uvBase + (long)(sy >> 1) * sw;
            byte* dRow = dst + (long)y * dstStride;
            for (int x = 0; x < dw; x++)
            {
                int sx = (int)((long)x * sw / dw);
                if (sx >= sw) sx = sw - 1;
                int yy = yRow[sx];
                int uvx = sx & ~1;
                int uu = uvRow[uvx];
                int vv = uvRow[uvx + 1];

                int c = yy - 16;
                int d = uu - 128;
                int e = vv - 128;
                int r = (298 * c + 409 * e + 128) >> 8;
                int g = (298 * c - 100 * d - 208 * e + 128) >> 8;
                int b = (298 * c + 516 * d + 128) >> 8;
                if (r < 0) r = 0; else if (r > 255) r = 255;
                if (g < 0) g = 0; else if (g > 255) g = 255;
                if (b < 0) b = 0; else if (b > 255) b = 255;

                dRow[x * 4] = (byte)b;
                dRow[x * 4 + 1] = (byte)g;
                dRow[x * 4 + 2] = (byte)r;
                dRow[x * 4 + 3] = 255;
            }
        }
    }
}
