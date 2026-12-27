namespace WiFiCam.Services;

/// <summary>Преобразования кадров: YUV420P/NV12 → NV12 (с зеркалом/поворотом 180°) и NV12 → BGRA для превью.</summary>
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
