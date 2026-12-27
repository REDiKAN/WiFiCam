// WiFiCamVirtualCam.cpp
//
// DirectShow source filter "WiFiCam Virtual Camera" (x64, in-proc COM server).
// Забирает последний кадр NV12 из разделяемой памяти (Local\WiFiCamFrames_v1),
// которую заполняет приложение WiFiCam.App, и отдаёт его как веб-камеру.
//
// Регистрация: regsvr32 /s WiFiCamVirtualCam.dll (нужны права администратора).
// Сборка: см. build.ps1 рядом.

#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>
#include <dshow.h>
#include <vector>
#include <cmath>
#include <cstring>

#pragma comment(lib, "strmiids.lib")
#pragma comment(lib, "ole32.lib")
#pragma comment(lib, "oleaut32.lib")
#pragma comment(lib, "advapi32.lib")
#pragma comment(lib, "user32.lib")

// {8E1B7C4A-6D2F-4A93-B5C8-1F7E9D3A2B64}
static const GUID CLSID_WiFiCamVCam =
    {0x8e1b7c4a, 0x6d2f, 0x4a93, {0xb5, 0xc8, 0x1f, 0x7e, 0x9d, 0x3a, 0x2b, 0x64}};

// MEDIASUBTYPE_NV12 = FOURCC 'NV12'
static const GUID MEDIASUBTYPE_NV12_X =
    {0x3231564e, 0x0000, 0x0010, {0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71}};
// MEDIASUBTYPE_I420 = FOURCC 'I420', MEDIASUBTYPE_YUY2 = FOURCC 'YUY2'
static const GUID MEDIASUBTYPE_I420_X =
    {0x30323449, 0x0000, 0x0010, {0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71}};
static const GUID MEDIASUBTYPE_YUY2_X =
    {0x32595559, 0x0000, 0x0010, {0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71}};

static const wchar_t* kFilterName = L"WiFiCam Virtual Camera";
static const wchar_t* kShmName = L"Local\\WiFiCamFrames_v1";
static const wchar_t* kEventName = L"Local\\WiFiCamNewFrame_v1";

// Разделяемая память: заголовок 64 байта + максимум 1920x1080 NV12 (4 МиБ буфер).
static const int kHeaderSize = 64;
static const int kMaxFrameBytes = 4 * 1024 * 1024;

static HINSTANCE g_hInst = nullptr;
static volatile LONG g_cDllRef = 0;
static volatile LONG g_cObj = 0;

enum VCamPixelFormat { kPixNv12 = 0, kPixI420 = 1, kPixYuy2 = 2 };

struct VCamFormat {
    int width;
    int height;
    int format;
};

// Порядок важен: Chromium/Discord (SinkInputPin) понимает I420 и YUY2, но НЕ NV12,
// поэтому I420 идёт первым. NV12 оставлен для ffmpeg и других приложений.
static const VCamFormat kFormats[] = {
    {1920, 1080, kPixI420}, {1280, 720, kPixI420},
    {1920, 1080, kPixYuy2}, {1280, 720, kPixYuy2},
    {1920, 1080, kPixNv12}, {1280, 720, kPixNv12},
};
static const int kFormatCount = (int)(sizeof(kFormats) / sizeof(kFormats[0]));
static const REFERENCE_TIME kFrameDuration = 166667; // 60 к/с в единицах 100 нс (источник 30 к/с повторяется)

static int FormatBytes(int w, int h, int format) {
    return format == kPixYuy2 ? w * h * 2 : w * h * 3 / 2;
}

static const GUID& SubtypeForFormat(int format) {
    if (format == kPixI420) return MEDIASUBTYPE_I420_X;
    if (format == kPixYuy2) return MEDIASUBTYPE_YUY2_X;
    return MEDIASUBTYPE_NV12_X;
}

static DWORD CompressionForFormat(int format) {
    if (format == kPixI420) return MAKEFOURCC('I', '4', '2', '0');
    if (format == kPixYuy2) return MAKEFOURCC('Y', 'U', 'Y', '2');
    return MAKEFOURCC('N', 'V', '1', '2');
}

// ---------------------------------------------------------------------------
// Вспомогательные функции для AM_MEDIA_TYPE
// ---------------------------------------------------------------------------

static AM_MEDIA_TYPE* AllocMediaType(const VCamFormat& f) {
    AM_MEDIA_TYPE* pmt = (AM_MEDIA_TYPE*)CoTaskMemAlloc(sizeof(AM_MEDIA_TYPE));
    if (!pmt) return nullptr;
    ZeroMemory(pmt, sizeof(*pmt));
    VIDEOINFOHEADER* pvi = (VIDEOINFOHEADER*)CoTaskMemAlloc(sizeof(VIDEOINFOHEADER));
    if (!pvi) {
        CoTaskMemFree(pmt);
        return nullptr;
    }
    ZeroMemory(pvi, sizeof(*pvi));
    pvi->AvgTimePerFrame = kFrameDuration;
    pvi->rcSource.right = f.width;
    pvi->rcSource.bottom = f.height;
    pvi->rcTarget = pvi->rcSource;
    pvi->bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    pvi->bmiHeader.biWidth = f.width;
    pvi->bmiHeader.biHeight = f.height; // bottom-up not relevant for NV12; положительное значение
    const int bytes = FormatBytes(f.width, f.height, f.format);
    pvi->bmiHeader.biPlanes = 1;
    pvi->bmiHeader.biBitCount = f.format == kPixYuy2 ? 16 : 12;
    pvi->bmiHeader.biCompression = CompressionForFormat(f.format);
    pvi->bmiHeader.biSizeImage = bytes;

    pmt->majortype = MEDIATYPE_Video;
    pmt->subtype = SubtypeForFormat(f.format);
    pmt->bFixedSizeSamples = TRUE;
    pmt->bTemporalCompression = FALSE;
    pmt->lSampleSize = bytes;
    pmt->formattype = FORMAT_VideoInfo;
    pmt->pUnk = nullptr;
    pmt->cbFormat = sizeof(VIDEOINFOHEADER);
    pmt->pbFormat = (BYTE*)pvi;
    return pmt;
}

static void FreeMediaType(AM_MEDIA_TYPE* pmt) {
    if (!pmt) return;
    if (pmt->pbFormat) CoTaskMemFree(pmt->pbFormat);
    CoTaskMemFree(pmt);
}

static bool MatchFormat(const AM_MEDIA_TYPE* pmt, VCamFormat* out) {
    if (!pmt) return false;
    if (pmt->majortype != MEDIATYPE_Video) return false;
    if (pmt->formattype != FORMAT_VideoInfo || !pmt->pbFormat ||
        pmt->cbFormat < sizeof(VIDEOINFOHEADER))
        return false;
    const VIDEOINFOHEADER* pvi = (const VIDEOINFOHEADER*)pmt->pbFormat;
    for (int i = 0; i < kFormatCount; ++i) {
        const VCamFormat& f = kFormats[i];
        if (f.width != pvi->bmiHeader.biWidth || f.height != pvi->bmiHeader.biHeight) continue;
        if (pmt->subtype == SubtypeForFormat(f.format) ||
            pvi->bmiHeader.biCompression == CompressionForFormat(f.format)) {
            if (out) *out = f;
            return true;
        }
    }
    return false;
}

// ---------------------------------------------------------------------------
// Чтение разделяемой памяти (seqlock)
// ---------------------------------------------------------------------------

struct FrameHeader {
    volatile LONG64 seq; // нечётное = идёт запись
    LONG width;
    LONG height;
    LONG active;    // 1, пока приложение-источник живо и передаёт кадры
    LONG reserved;
    LONGLONG timestampUs;
    LONG reserved2[4];
};

static_assert(sizeof(FrameHeader) <= kHeaderSize, "FrameHeader must fit in kHeaderSize");

class SharedFrameReader {
public:
    SharedFrameReader() {}
    ~SharedFrameReader() { Close(); }

    int Width() const { return m_lastW; }
    int Height() const { return m_lastH; }
    const BYTE* Data() const { return m_last.empty() ? nullptr : m_last.data(); }

    // 1 = получен валидный кадр (m_last, m_lastW, m_lastH), 0 = кадра нет.
    int ReadLatest() {
        if (!m_view && !EnsureOpen()) return 0;
        FrameHeader* hdr = (FrameHeader*)m_view;
        const int dstBytes = kMaxFrameBytes;
        for (int attempt = 0; attempt < 20; ++attempt) {
            // Только чтение: отображение открыто FILE_MAP_READ, поэтому Interlocked* использовать нельзя.
            LONG64 s1 = *(volatile LONG64*)&hdr->seq;
            if (s1 & 1) {
                Sleep(1); // писатель как раз копирует кадр (доли миллисекунды)
                continue;
            }
            MemoryBarrier();
            const LONG w = hdr->width;
            const LONG h = hdr->height;
            const LONG active = hdr->active;
            if (!active || w <= 0 || h <= 0 || w > 1920 || h > 1080 || (w & 1) || (h & 1)) {
                return 0;
            }
            const int frameBytes = w * h * 3 / 2;
            if (frameBytes > dstBytes) return 0;
            if ((int)m_last.size() < frameBytes) m_last.resize(frameBytes);
            memcpy(m_last.data(), m_view + kHeaderSize, (size_t)frameBytes);
            MemoryBarrier();
            LONG64 s2 = *(volatile LONG64*)&hdr->seq;
            if (s1 == s2) {
                m_lastW = w;
                m_lastH = h;
                return 1;
            }
            Sleep(1); // кадр перезаписан во время чтения — пробуем ещё раз
        }
        return 0;
    }

    void Close() {
        if (m_view) {
            UnmapViewOfFile(m_view);
            m_view = nullptr;
        }
        if (m_hMap) {
            CloseHandle(m_hMap);
            m_hMap = nullptr;
        }
    }

private:
    bool EnsureOpen() {
        m_hMap = OpenFileMappingW(FILE_MAP_READ, FALSE, kShmName);
        if (!m_hMap) return false;
        m_view = (BYTE*)MapViewOfFile(m_hMap, FILE_MAP_READ, 0, 0, kHeaderSize + kMaxFrameBytes);
        if (!m_view) {
            Close();
            return false;
        }
        return true;
    }

    HANDLE m_hMap = nullptr;
    BYTE* m_view = nullptr;
    std::vector<BYTE> m_last;
    int m_lastW = 0;
    int m_lastH = 0;
};

// ---------------------------------------------------------------------------
// Масштабирование NV12 (билинейное), если формат виртуальной камеры отличается
// от разрешения входящего потока.
// ---------------------------------------------------------------------------

static void ScalePlane(const BYTE* src, int sw, int sh, int sStride, BYTE* dst, int dw, int dh,
                       int dStride) {
    std::vector<int> x0(dw), x1(dw);
    std::vector<float> wx(dw);
    for (int x = 0; x < dw; ++x) {
        float fx = ((float)x + 0.5f) * (float)sw / (float)dw - 0.5f;
        if (fx < 0) fx = 0;
        if (fx > (float)(sw - 1)) fx = (float)(sw - 1);
        int ix = (int)fx;
        int ix1 = ix + 1 < sw ? ix + 1 : ix;
        x0[x] = ix;
        x1[x] = ix1;
        wx[x] = fx - (float)ix;
    }
    for (int y = 0; y < dh; ++y) {
        float fy = ((float)y + 0.5f) * (float)sh / (float)dh - 0.5f;
        if (fy < 0) fy = 0;
        if (fy > (float)(sh - 1)) fy = (float)(sh - 1);
        int iy = (int)fy;
        int iy1 = iy + 1 < sh ? iy + 1 : iy;
        float wy = fy - (float)iy;
        const BYTE* r0 = src + iy * sStride;
        const BYTE* r1 = src + iy1 * sStride;
        BYTE* d = dst + y * dStride;
        for (int x = 0; x < dw; ++x) {
            float top = r0[x0[x]] * (1.0f - wx[x]) + r0[x1[x]] * wx[x];
            float bot = r1[x0[x]] * (1.0f - wx[x]) + r1[x1[x]] * wx[x];
            float v = top * (1.0f - wy) + bot * wy;
            d[x] = (BYTE)(v + 0.5f);
        }
    }
}

// Хроматическая плоскость NV12 — чередующиеся пары U,V; масштабируем пары как пиксели.
static void ScaleChroma(const BYTE* src, int cw, int ch, int sStride, BYTE* dst, int dcw, int dch,
                        int dStride) {
    std::vector<int> x0(dcw), x1(dcw);
    std::vector<float> wx(dcw);
    for (int x = 0; x < dcw; ++x) {
        float fx = ((float)x + 0.5f) * (float)cw / (float)dcw - 0.5f;
        if (fx < 0) fx = 0;
        if (fx > (float)(cw - 1)) fx = (float)(cw - 1);
        int ix = (int)fx;
        x0[x] = ix;
        x1[x] = ix + 1 < cw ? ix + 1 : ix;
        wx[x] = fx - (float)ix;
    }
    for (int y = 0; y < dch; ++y) {
        float fy = ((float)y + 0.5f) * (float)ch / (float)dch - 0.5f;
        if (fy < 0) fy = 0;
        if (fy > (float)(ch - 1)) fy = (float)(ch - 1);
        int iy = (int)fy;
        int iy1 = iy + 1 < ch ? iy + 1 : iy;
        float wy = fy - (float)iy;
        const BYTE* r0 = src + iy * sStride;
        const BYTE* r1 = src + iy1 * sStride;
        BYTE* d = dst + y * dStride;
        for (int x = 0; x < dcw; ++x) {
            const int a = x0[x] * 2, b = x1[x] * 2;
            const float topU = r0[a] * (1.0f - wx[x]) + r0[b] * wx[x];
            const float botU = r1[a] * (1.0f - wx[x]) + r1[b] * wx[x];
            const float topV = r0[a + 1] * (1.0f - wx[x]) + r0[b + 1] * wx[x];
            const float botV = r1[a + 1] * (1.0f - wx[x]) + r1[b + 1] * wx[x];
            d[2 * x] = (BYTE)(topU * (1.0f - wy) + botU * wy + 0.5f);
            d[2 * x + 1] = (BYTE)(topV * (1.0f - wy) + botV * wy + 0.5f);
        }
    }
}

static void ScaleNV12(const BYTE* src, int sw, int sh, BYTE* dst, int dw, int dh) {
    ScalePlane(src, sw, sh, sw, dst, dw, dh, dw);
    ScaleChroma(src + sw * sh, sw / 2, sh / 2, sw, dst + dw * dh, dw / 2, dh / 2, dw);
}

static void FillBlack(BYTE* dst, int w, int h, int format) {
    // Ограниченный диапазон (studio swing): Y = 16, U/V = 128.
    if (format == kPixYuy2) {
        for (int i = 0; i < w * h * 2; i += 4) {
            dst[i + 0] = 16;
            dst[i + 1] = 128;
            dst[i + 2] = 16;
            dst[i + 3] = 128;
        }
        return;
    }
    // I420 (Y, затем U и V подряд) и NV12 (Y, затем чередующиеся UV): байты хромы = 128.
    memset(dst, 16, (size_t)w * h);
    memset(dst + w * h, 128, (size_t)w * h / 2);
}

// NV12 (w×h) → I420: Y подряд, затем U (w/2 × h/2), затем V (w/2 × h/2).
static void Nv12ToI420(const BYTE* src, int w, int h, BYTE* dst) {
    const int ySize = w * h;
    memcpy(dst, src, (size_t)ySize);
    const BYTE* uv = src + ySize;
    BYTE* du = dst + ySize;
    BYTE* dv = du + ySize / 4;
    const int pairs = w / 2;
    const int rows = h / 2;
    for (int r = 0; r < rows; ++r) {
        const BYTE* s = uv + (size_t)r * w;
        BYTE* u = du + (size_t)r * pairs;
        BYTE* v = dv + (size_t)r * pairs;
        for (int x = 0; x < pairs; ++x) {
            u[x] = s[2 * x];
            v[x] = s[2 * x + 1];
        }
    }
}

// NV12 (w×h) → YUY2: пары пикселей Y0 U Y1 V.
static void Nv12ToYuy2(const BYTE* src, int w, int h, BYTE* dst) {
    const BYTE* yPlane = src;
    const BYTE* uvPlane = src + (size_t)w * h;
    const int pairs = w / 2;
    for (int r = 0; r < h; ++r) {
        const BYTE* yRow = yPlane + (size_t)r * w;
        const BYTE* uvRow = uvPlane + (size_t)(r / 2) * w;
        BYTE* d = dst + (size_t)r * w * 2;
        for (int x = 0; x < pairs; ++x) {
            d[4 * x + 0] = yRow[2 * x];
            d[4 * x + 1] = uvRow[2 * x];
            d[4 * x + 2] = yRow[2 * x + 1];
            d[4 * x + 3] = uvRow[2 * x + 1];
        }
    }
}

// ---------------------------------------------------------------------------
// Простейший аллокатор памяти (запасной, если принимающий пин не даёт свой)
// ---------------------------------------------------------------------------

class CMemAllocator;

class CMediaSample : public IMediaSample {
public:
    CMediaSample(CMemAllocator* owner, LONG size);
    ~CMediaSample();

    STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override;
    STDMETHODIMP_(ULONG) AddRef() override;
    STDMETHODIMP_(ULONG) Release() override;

    STDMETHODIMP GetPointer(BYTE** ppBuffer) override {
        if (!ppBuffer) return E_POINTER;
        *ppBuffer = m_buf;
        return S_OK;
    }
    STDMETHODIMP_(LONG) GetSize() override { return m_size; }
    STDMETHODIMP GetTime(REFERENCE_TIME* pTimeStart, REFERENCE_TIME* pTimeEnd) override;
    STDMETHODIMP SetTime(REFERENCE_TIME* pTimeStart, REFERENCE_TIME* pTimeEnd) override;
    STDMETHODIMP IsSyncPoint() override { return m_sync ? S_OK : S_FALSE; }
    STDMETHODIMP SetSyncPoint(BOOL bIsSyncPoint) override {
        m_sync = bIsSyncPoint != FALSE;
        return S_OK;
    }
    STDMETHODIMP IsPreroll() override { return m_preroll ? S_OK : S_FALSE; }
    STDMETHODIMP SetPreroll(BOOL bIsPreroll) override {
        m_preroll = bIsPreroll != FALSE;
        return S_OK;
    }
    STDMETHODIMP_(LONG) GetActualDataLength() override { return m_len; }
    STDMETHODIMP SetActualDataLength(LONG len) override {
        m_len = len;
        return S_OK;
    }
    STDMETHODIMP GetMediaType(AM_MEDIA_TYPE** ppMediaType) override {
        if (ppMediaType) *ppMediaType = nullptr;
        return S_FALSE;
    }
    STDMETHODIMP SetMediaType(AM_MEDIA_TYPE*) override { return S_OK; }
    STDMETHODIMP IsDiscontinuity() override { return m_discontinuity ? S_OK : S_FALSE; }
    STDMETHODIMP SetDiscontinuity(BOOL bDiscontinuity) override {
        m_discontinuity = bDiscontinuity != FALSE;
        return S_OK;
    }
    STDMETHODIMP GetMediaTime(LONGLONG* pTimeStart, LONGLONG* pTimeEnd) override {
        if (pTimeStart) *pTimeStart = 0;
        if (pTimeEnd) *pTimeEnd = 0;
        return S_OK;
    }
    STDMETHODIMP SetMediaTime(LONGLONG*, LONGLONG*) override { return S_OK; }

private:
    LONG m_ref = 1;
    BYTE* m_buf = nullptr;
    LONG m_size = 0;
    LONG m_len = 0;
    REFERENCE_TIME m_timeStart = 0;
    REFERENCE_TIME m_timeEnd = 0;
    bool m_sync = false;
    bool m_preroll = false;
    bool m_discontinuity = false;
};

class CMemAllocator : public IMemAllocator {
public:
    CMemAllocator() {}
    ~CMemAllocator() {}

    STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override {
        if (!ppv) return E_POINTER;
        if (riid == IID_IUnknown || riid == IID_IMemAllocator) {
            *ppv = (IMemAllocator*)this;
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    STDMETHODIMP_(ULONG) AddRef() override { return InterlockedIncrement(&m_ref); }
    STDMETHODIMP_(ULONG) Release() override {
        LONG r = InterlockedDecrement(&m_ref);
        if (r == 0) delete this;
        return r;
    }

    STDMETHODIMP SetProperties(ALLOCATOR_PROPERTIES* pRequest,
                               ALLOCATOR_PROPERTIES* pActual) override {
        if (!pRequest) return E_POINTER;
        ALLOCATOR_PROPERTIES a = *pRequest;
        if (a.cBuffers < 1) a.cBuffers = 1;
        if (a.cbBuffer < 1024) a.cbBuffer = 1024;
        if (a.cbAlign < 1) a.cbAlign = 1;
        if (a.cbPrefix < 0) a.cbPrefix = 0;
        m_props = a;
        if (pActual) *pActual = a;
        return S_OK;
    }
    STDMETHODIMP Commit() override { return S_OK; }
    STDMETHODIMP Decommit() override { return S_OK; }
    STDMETHODIMP GetBuffer(IMediaSample** ppBuffer, REFERENCE_TIME*, REFERENCE_TIME*, DWORD) override {
        if (!ppBuffer) return E_POINTER;
        *ppBuffer = new CMediaSample(this, m_props.cbBuffer);
        return S_OK;
    }
    STDMETHODIMP ReleaseBuffer(IMediaSample* pBuffer) override {
        if (pBuffer) pBuffer->Release();
        return S_OK;
    }
    STDMETHODIMP GetProperties(ALLOCATOR_PROPERTIES* pProps) override {
        if (!pProps) return E_POINTER;
        *pProps = m_props;
        return S_OK;
    }

private:
    LONG m_ref = 1;
    ALLOCATOR_PROPERTIES m_props = {1, 1920 * 1080 * 3 / 2, 4, 1};
};

CMediaSample::CMediaSample(CMemAllocator* /*owner*/, LONG size) : m_size(size) {
    m_buf = new BYTE[(size_t)size];
    if (m_buf) memset(m_buf, 0, (size_t)size);
}

CMediaSample::~CMediaSample() { delete[] m_buf; }

STDMETHODIMP CMediaSample::QueryInterface(REFIID riid, void** ppv) {
    if (!ppv) return E_POINTER;
    if (riid == IID_IUnknown || riid == IID_IMediaSample) {
        *ppv = (IMediaSample*)this;
        AddRef();
        return S_OK;
    }
    *ppv = nullptr;
    return E_NOINTERFACE;
}

STDMETHODIMP_(ULONG) CMediaSample::AddRef() { return InterlockedIncrement(&m_ref); }

STDMETHODIMP_(ULONG) CMediaSample::Release() {
    LONG r = InterlockedDecrement(&m_ref);
    if (r == 0) delete this;
    return r;
}

STDMETHODIMP CMediaSample::GetTime(REFERENCE_TIME* pTimeStart, REFERENCE_TIME* pTimeEnd) {
    if (!pTimeStart || !pTimeEnd) return E_POINTER;
    *pTimeStart = m_timeStart;
    *pTimeEnd = m_timeEnd;
    return S_OK;
}

STDMETHODIMP CMediaSample::SetTime(REFERENCE_TIME* pTimeStart, REFERENCE_TIME* pTimeEnd) {
    if (pTimeStart) m_timeStart = *pTimeStart;
    if (pTimeEnd) m_timeEnd = *pTimeEnd;
    return S_OK;
}

// ---------------------------------------------------------------------------
// Перечисления: IEnumPins, IEnumMediaTypes
// ---------------------------------------------------------------------------

class CVCFilter;
class CVCPin;

class CEnumPins : public IEnumPins {
public:
    explicit CEnumPins(CVCFilter* filter);
    ~CEnumPins();
    STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override;
    STDMETHODIMP_(ULONG) AddRef() override { return InterlockedIncrement(&m_ref); }
    STDMETHODIMP_(ULONG) Release() override {
        LONG r = InterlockedDecrement(&m_ref);
        if (r == 0) delete this;
        return r;
    }
    STDMETHODIMP Next(ULONG cPins, IPin** ppPins, ULONG* pcFetched) override;
    STDMETHODIMP Skip(ULONG cPins) override {
        m_pos += (LONG)cPins;
        return S_OK;
    }
    STDMETHODIMP Reset() override {
        m_pos = 0;
        return S_OK;
    }
    STDMETHODIMP Clone(IEnumPins** ppEnum) override;

private:
    LONG m_ref = 1;
    CVCFilter* m_filter;
    LONG m_pos = 0;
};

class CEnumMediaTypes : public IEnumMediaTypes {
public:
    CEnumMediaTypes() {}
    STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override {
        if (!ppv) return E_POINTER;
        if (riid == IID_IUnknown || riid == IID_IEnumMediaTypes) {
            *ppv = (IEnumMediaTypes*)this;
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    STDMETHODIMP_(ULONG) AddRef() override { return InterlockedIncrement(&m_ref); }
    STDMETHODIMP_(ULONG) Release() override {
        LONG r = InterlockedDecrement(&m_ref);
        if (r == 0) delete this;
        return r;
    }
    STDMETHODIMP Next(ULONG cMediaTypes, AM_MEDIA_TYPE** ppMediaTypes, ULONG* pcFetched) override {
        if (!ppMediaTypes) return E_POINTER;
        ULONG fetched = 0;
        while (fetched < cMediaTypes && m_pos < kFormatCount) {
            ppMediaTypes[fetched] = AllocMediaType(kFormats[m_pos]);
            if (!ppMediaTypes[fetched]) break;
            ++fetched;
            ++m_pos;
        }
        if (pcFetched) *pcFetched = fetched;
        return (fetched == cMediaTypes) ? S_OK : S_FALSE;
    }
    STDMETHODIMP Skip(ULONG cMediaTypes) override {
        m_pos += (LONG)cMediaTypes;
        return S_OK;
    }
    STDMETHODIMP Reset() override {
        m_pos = 0;
        return S_OK;
    }
    STDMETHODIMP Clone(IEnumMediaTypes** ppEnum) override {
        if (!ppEnum) return E_POINTER;
        CEnumMediaTypes* e = new CEnumMediaTypes();
        e->m_pos = m_pos;
        *ppEnum = e;
        return S_OK;
    }

private:
    LONG m_ref = 1;
    LONG m_pos = 0;
};

// ---------------------------------------------------------------------------
// CVCPin
// ---------------------------------------------------------------------------

class CVCPin : public IPin, public IAMStreamConfig, public IKsPropertySet {
public:
    explicit CVCPin(CVCFilter* filter);
    ~CVCPin();

    // IUnknown
    STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override;
    STDMETHODIMP_(ULONG) AddRef() override { return InterlockedIncrement(&m_ref); }
    STDMETHODIMP_(ULONG) Release() override;

    // IPin
    STDMETHODIMP Connect(IPin* pReceivePin, const AM_MEDIA_TYPE* pmt) override;
    STDMETHODIMP ReceiveConnection(IPin* pConnector, const AM_MEDIA_TYPE* pmt) override;
    STDMETHODIMP Disconnect() override;
    STDMETHODIMP ConnectedTo(IPin** ppPin) override;
    STDMETHODIMP ConnectionMediaType(AM_MEDIA_TYPE* pmt) override;
    STDMETHODIMP QueryPinInfo(PIN_INFO* pInfo) override;
    STDMETHODIMP QueryDirection(PIN_DIRECTION* pPinDir) override {
        if (!pPinDir) return E_POINTER;
        *pPinDir = PINDIR_OUTPUT;
        return S_OK;
    }
    STDMETHODIMP QueryId(LPWSTR* Id) override;
    STDMETHODIMP QueryAccept(const AM_MEDIA_TYPE* pmt) override {
        return MatchFormat(pmt, nullptr) ? S_OK : S_FALSE;
    }
    STDMETHODIMP EnumMediaTypes(IEnumMediaTypes** ppEnum) override;
    STDMETHODIMP QueryInternalConnections(IPin** apPin, ULONG* nPin) override {
        if (nPin) *nPin = 0;
        return S_OK;
    }
    STDMETHODIMP EndOfStream() override { return E_UNEXPECTED; }
    STDMETHODIMP BeginFlush() override { return S_OK; }
    STDMETHODIMP EndFlush() override { return S_OK; }
    STDMETHODIMP NewSegment(REFERENCE_TIME, REFERENCE_TIME, double) override { return S_OK; }

    // IAMStreamConfig
    STDMETHODIMP SetFormat(AM_MEDIA_TYPE* pmt) override;
    STDMETHODIMP GetFormat(AM_MEDIA_TYPE** ppmt) override;
    STDMETHODIMP GetNumberOfCapabilities(int* piCount, int* piSize) override;
    STDMETHODIMP GetStreamCaps(int iIndex, AM_MEDIA_TYPE** ppmt, BYTE* pSCC) override;

    // IKsPropertySet (нужен ffmpeg/DirectShow-приложениям, чтобы опознать пин как видеозахват)
    STDMETHODIMP Set(REFGUID, DWORD, LPVOID, DWORD, LPVOID, DWORD) override { return E_NOTIMPL; }
    STDMETHODIMP Get(REFGUID guidPropSet, DWORD dwPropID, LPVOID, DWORD, LPVOID pPropData,
                     DWORD cbPropData, DWORD* pcbReturned) override;
    STDMETHODIMP QuerySupported(REFGUID guidPropSet, DWORD dwPropID, DWORD* pTypeSupport) override;

    // Управление потоком (вызывается из CVCFilter)
    void StartStreaming();
    void StopStreaming();

private:
    static DWORD WINAPI ThreadProc(LPVOID param) { return ((CVCPin*)param)->DeliverLoop(); }
    DWORD DeliverLoop();
    void FillFrame(BYTE* dst, int dw, int dh, int format);

    LONG m_ref = 1;
    CRITICAL_SECTION m_cs;
    CVCFilter* m_filter;

    IPin* m_receivePin = nullptr;
    IMemInputPin* m_memInput = nullptr;
    IMemAllocator* m_alloc = nullptr;
    CVCPin* m_selfAllocRef = nullptr; // не используется, оставлено для ясности

    bool m_connected = false;
    VCamFormat m_fmt = {1920, 1080, kPixI420};
    volatile LONG m_dstW = 1920;
    volatile LONG m_dstH = 1080;
    volatile LONG m_dstFormat = kPixI420;
    std::vector<BYTE> m_scratch; // промежуточный NV12, если нужно масштабирование

    HANDLE m_thread = nullptr;
    HANDLE m_stopEvent = nullptr;
    SharedFrameReader m_reader;
};

// ---------------------------------------------------------------------------
// CVCFilter
// ---------------------------------------------------------------------------

class CVCFilter : public IBaseFilter {
public:
    CVCFilter();
    ~CVCFilter();

    STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override;
    STDMETHODIMP_(ULONG) AddRef() override { return InterlockedIncrement(&m_ref); }
    STDMETHODIMP_(ULONG) Release() override;

    // IPersist
    STDMETHODIMP GetClassID(CLSID* pClsID) override {
        if (!pClsID) return E_POINTER;
        *pClsID = CLSID_WiFiCamVCam;
        return S_OK;
    }
    // IMediaFilter
    STDMETHODIMP Stop() override;
    STDMETHODIMP Pause() override;
    STDMETHODIMP Run(REFERENCE_TIME tStart) override;
    STDMETHODIMP GetState(DWORD dwMilliSecsTimeout, FILTER_STATE* State) override;
    STDMETHODIMP SetSyncSource(IReferenceClock* pClock) override;
    STDMETHODIMP GetSyncSource(IReferenceClock** ppClock) override;
    // IBaseFilter
    STDMETHODIMP EnumPins(IEnumPins** ppEnum) override;
    STDMETHODIMP FindPin(LPCWSTR Id, IPin** ppPin) override;
    STDMETHODIMP QueryFilterInfo(FILTER_INFO* pInfo) override;
    STDMETHODIMP JoinFilterGraph(IFilterGraph* pGraph, LPCWSTR pName) override;
    STDMETHODIMP QueryVendorInfo(LPWSTR* ppVendorInfo) override {
        if (ppVendorInfo) *ppVendorInfo = nullptr;
        return E_NOTIMPL;
    }

    const wchar_t* Name() const { return kFilterName; }

private:
    LONG m_ref = 1;
    CRITICAL_SECTION m_cs;
    CVCPin* m_pin = nullptr;
    FILTER_STATE m_state = State_Stopped;
    IFilterGraph* m_graph = nullptr;
    IReferenceClock* m_clock = nullptr;
};

// ---- CVCPin implementation ----

CVCPin::CVCPin(CVCFilter* filter) : m_filter(filter) {
    InitializeCriticalSection(&m_cs);
}

CVCPin::~CVCPin() {
    StopStreaming();
    if (m_alloc) m_alloc->Release();
    if (m_receivePin) {
        m_receivePin->Disconnect();
        m_receivePin->Release();
    }
    if (m_memInput) m_memInput->Release();
    DeleteCriticalSection(&m_cs);
}

STDMETHODIMP CVCPin::QueryInterface(REFIID riid, void** ppv) {
    if (!ppv) return E_POINTER;
    if (riid == IID_IUnknown || riid == IID_IPin) {
        *ppv = (IPin*)this;
    } else if (riid == IID_IAMStreamConfig) {
        *ppv = (IAMStreamConfig*)this;
    } else if (riid == IID_IKsPropertySet) {
        *ppv = (IKsPropertySet*)this;
    } else {
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    AddRef();
    return S_OK;
}

STDMETHODIMP CVCPin::Get(REFGUID guidPropSet, DWORD dwPropID, LPVOID, DWORD, LPVOID pPropData,
                         DWORD cbPropData, DWORD* pcbReturned) {
    if (pcbReturned) *pcbReturned = 0;
    if (guidPropSet != AMPROPSETID_Pin) return E_PROP_SET_UNSUPPORTED;
    if (dwPropID != AMPROPERTY_PIN_CATEGORY) return E_PROP_ID_UNSUPPORTED;

    if (pcbReturned) *pcbReturned = sizeof(GUID);
    if (!pPropData) return S_OK;
    if (cbPropData < sizeof(GUID)) return E_UNEXPECTED;
    *(GUID*)pPropData = PIN_CATEGORY_CAPTURE;
    return S_OK;
}

STDMETHODIMP CVCPin::QuerySupported(REFGUID guidPropSet, DWORD dwPropID, DWORD* pTypeSupport) {
    if (guidPropSet != AMPROPSETID_Pin) return E_PROP_SET_UNSUPPORTED;
    if (dwPropID == AMPROPERTY_PIN_CATEGORY) {
        if (pTypeSupport) *pTypeSupport = KSPROPERTY_SUPPORT_GET;
        return S_OK;
    }
    return E_PROP_ID_UNSUPPORTED;
}

STDMETHODIMP_(ULONG) CVCPin::Release() {
    LONG r = InterlockedDecrement(&m_ref);
    if (r == 0) delete this;
    return r;
}

STDMETHODIMP CVCPin::Connect(IPin* pReceivePin, const AM_MEDIA_TYPE* pmt) {
    if (!pReceivePin) return E_POINTER;
    EnterCriticalSection(&m_cs);
    if (m_receivePin) {
        LeaveCriticalSection(&m_cs);
        return VFW_E_ALREADY_CONNECTED;
    }
    PIN_DIRECTION dir;
    if (FAILED(pReceivePin->QueryDirection(&dir)) || dir != PINDIR_INPUT) {
        LeaveCriticalSection(&m_cs);
        return VFW_E_INVALID_DIRECTION;
    }
    VCamFormat chosen = m_fmt;
    if (pmt && !MatchFormat(pmt, &chosen)) {
        LeaveCriticalSection(&m_cs);
        return VFW_E_TYPE_NOT_ACCEPTED;
    }

    AM_MEDIA_TYPE* mt = AllocMediaType(chosen);
    if (!mt) {
        LeaveCriticalSection(&m_cs);
        return E_OUTOFMEMORY;
    }
    HRESULT hr = pReceivePin->ReceiveConnection(this, mt);
    FreeMediaType(mt);
    if (FAILED(hr)) {
        LeaveCriticalSection(&m_cs);
        return hr;
    }

    IMemInputPin* memInput = nullptr;
    hr = pReceivePin->QueryInterface(IID_IMemInputPin, (void**)&memInput);
    if (FAILED(hr) || !memInput) {
        pReceivePin->Disconnect();
        LeaveCriticalSection(&m_cs);
        return E_NOINTERFACE;
    }

    IMemAllocator* alloc = nullptr;
    hr = memInput->GetAllocator(&alloc);
    if (FAILED(hr) || !alloc) {
        alloc = new CMemAllocator();
        memInput->NotifyAllocator(alloc, FALSE);
    }

    const LONG needBytes = FormatBytes(chosen.width, chosen.height, chosen.format);
    ALLOCATOR_PROPERTIES req, actual;
    ZeroMemory(&req, sizeof(req));
    ZeroMemory(&actual, sizeof(actual));
    alloc->GetProperties(&actual);
    req = actual;
    req.cbBuffer = needBytes;
    if (req.cBuffers < 2) req.cBuffers = 4;
    if (req.cbAlign < 1) req.cbAlign = 1;
    alloc->SetProperties(&req, &actual);
    hr = alloc->Commit();
    if (FAILED(hr)) {
        alloc->Release();
        memInput->Release();
        pReceivePin->Disconnect();
        LeaveCriticalSection(&m_cs);
        return hr;
    }

    m_receivePin = pReceivePin;
    m_receivePin->AddRef();
    m_memInput = memInput;
    m_alloc = alloc;
    m_connected = true;
    m_fmt = chosen;
    m_dstW = chosen.width;
    m_dstH = chosen.height;
    m_dstFormat = chosen.format;
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVCPin::ReceiveConnection(IPin*, const AM_MEDIA_TYPE*) {
    return VFW_E_INVALID_DIRECTION;
}

STDMETHODIMP CVCPin::Disconnect() {
    StopStreaming();
    EnterCriticalSection(&m_cs);
    if (m_alloc) {
        m_alloc->Decommit();
        m_alloc->Release();
        m_alloc = nullptr;
    }
    if (m_memInput) {
        m_memInput->Release();
        m_memInput = nullptr;
    }
    if (m_receivePin) {
        m_receivePin->Disconnect();
        m_receivePin->Release();
        m_receivePin = nullptr;
    }
    m_connected = false;
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVCPin::ConnectedTo(IPin** ppPin) {
    if (!ppPin) return E_POINTER;
    EnterCriticalSection(&m_cs);
    if (m_receivePin) {
        *ppPin = m_receivePin;
        m_receivePin->AddRef();
    } else {
        *ppPin = nullptr;
    }
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVCPin::ConnectionMediaType(AM_MEDIA_TYPE* pmt) {
    if (!pmt) return E_POINTER;
    EnterCriticalSection(&m_cs);
    if (!m_connected) {
        ZeroMemory(pmt, sizeof(*pmt));
        LeaveCriticalSection(&m_cs);
        return VFW_E_NOT_CONNECTED;
    }
    AM_MEDIA_TYPE* src = AllocMediaType(m_fmt);
    if (!src) {
        LeaveCriticalSection(&m_cs);
        return E_OUTOFMEMORY;
    }
    *pmt = *src;
    CoTaskMemFree(src); // освобождаем только оболочку, pbFormat переходит вызывающему
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVCPin::QueryPinInfo(PIN_INFO* pInfo) {
    if (!pInfo) return E_POINTER;
    pInfo->pFilter = (IBaseFilter*)m_filter;
    if (pInfo->pFilter) pInfo->pFilter->AddRef();
    pInfo->dir = PINDIR_OUTPUT;
    lstrcpynW(pInfo->achName, L"Output", 128);
    return S_OK;
}

STDMETHODIMP CVCPin::QueryId(LPWSTR* Id) {
    if (!Id) return E_POINTER;
    const wchar_t* name = L"Output";
    size_t len = (wcslen(name) + 1) * sizeof(wchar_t);
    *Id = (LPWSTR)CoTaskMemAlloc(len);
    if (!*Id) return E_OUTOFMEMORY;
    memcpy(*Id, name, len);
    return S_OK;
}

STDMETHODIMP CVCPin::EnumMediaTypes(IEnumMediaTypes** ppEnum) {
    if (!ppEnum) return E_POINTER;
    *ppEnum = new CEnumMediaTypes();
    return S_OK;
}

STDMETHODIMP CVCPin::SetFormat(AM_MEDIA_TYPE* pmt) {
    VCamFormat f;
    if (!MatchFormat(pmt, &f)) return VFW_E_TYPE_NOT_ACCEPTED;
    EnterCriticalSection(&m_cs);
    m_fmt = f;
    m_dstW = f.width;
    m_dstH = f.height;
    m_dstFormat = f.format;
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVCPin::GetFormat(AM_MEDIA_TYPE** ppmt) {
    if (!ppmt) return E_POINTER;
    EnterCriticalSection(&m_cs);
    *ppmt = AllocMediaType(m_fmt);
    LeaveCriticalSection(&m_cs);
    return *ppmt ? S_OK : E_OUTOFMEMORY;
}

STDMETHODIMP CVCPin::GetNumberOfCapabilities(int* piCount, int* piSize) {
    if (!piCount || !piSize) return E_POINTER;
    *piCount = kFormatCount;
    *piSize = (int)sizeof(VIDEO_STREAM_CONFIG_CAPS);
    return S_OK;
}

STDMETHODIMP CVCPin::GetStreamCaps(int iIndex, AM_MEDIA_TYPE** ppmt, BYTE* pSCC) {
    if (!ppmt || !pSCC) return E_POINTER;
    if (iIndex < 0 || iIndex >= kFormatCount) return S_FALSE;
    const VCamFormat& f = kFormats[iIndex];
    *ppmt = AllocMediaType(f);
    if (!*ppmt) return E_OUTOFMEMORY;
    VIDEO_STREAM_CONFIG_CAPS* caps = (VIDEO_STREAM_CONFIG_CAPS*)pSCC;
    ZeroMemory(caps, sizeof(*caps));
    caps->guid = FORMAT_VideoInfo;
    caps->VideoStandard = 0;
    caps->InputSize.cx = f.width;
    caps->InputSize.cy = f.height;
    caps->MinCroppingSize = caps->InputSize;
    caps->MaxCroppingSize = caps->InputSize;
    caps->CropGranularityX = 1;
    caps->CropGranularityY = 1;
    caps->CropAlignX = 1;
    caps->CropAlignY = 1;
    caps->MinOutputSize = caps->InputSize;
    caps->MaxOutputSize = caps->InputSize;
    caps->OutputGranularityX = 1;
    caps->OutputGranularityY = 1;
    caps->MinFrameInterval = kFrameDuration;
    caps->MaxFrameInterval = kFrameDuration;
    const long long bytesPerSec = (long long)FormatBytes(f.width, f.height, f.format) * 60;
    caps->MinBitsPerSecond = (LONG)(bytesPerSec * 8 / 2);
    caps->MaxBitsPerSecond = (LONG)(bytesPerSec * 8 * 2);
    return S_OK;
}

void CVCPin::StartStreaming() {
    EnterCriticalSection(&m_cs);
    if (m_receivePin && m_alloc && !m_thread) {
        m_stopEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        m_thread = CreateThread(nullptr, 0, ThreadProc, this, 0, nullptr);
    }
    LeaveCriticalSection(&m_cs);
}

void CVCPin::StopStreaming() {
    HANDLE th = nullptr;
    HANDLE ev = nullptr;
    EnterCriticalSection(&m_cs);
    th = m_thread;
    ev = m_stopEvent;
    m_thread = nullptr;
    m_stopEvent = nullptr;
    if (ev) SetEvent(ev);
    LeaveCriticalSection(&m_cs);
    if (th) {
        WaitForSingleObject(th, 3000);
        CloseHandle(th);
    }
    if (ev) CloseHandle(ev);
}

void CVCPin::FillFrame(BYTE* dst, int dw, int dh, int format) {
    if (!m_reader.ReadLatest()) {
        FillBlack(dst, dw, dh, format);
        return;
    }
    const int sw = m_reader.Width();
    const int sh = m_reader.Height();
    const BYTE* src = m_reader.Data();

    if (format == kPixNv12) {
        if (sw == dw && sh == dh) memcpy(dst, src, (size_t)FormatBytes(dw, dh, format));
        else ScaleNV12(src, sw, sh, dst, dw, dh);
        return;
    }

    if (sw != dw || sh != dh) {
        const int tmpSize = dw * dh * 3 / 2;
        if ((int)m_scratch.size() < tmpSize) m_scratch.resize(tmpSize);
        ScaleNV12(src, sw, sh, m_scratch.data(), dw, dh);
        src = m_scratch.data();
    }
    if (format == kPixI420) Nv12ToI420(src, dw, dh, dst);
    else Nv12ToYuy2(src, dw, dh, dst);
}

DWORD CVCPin::DeliverLoop() {
    REFERENCE_TIME mediaTime = 0;
    DWORD nextTick = GetTickCount();
    while (true) {
        if (WaitForSingleObject(m_stopEvent, 0) == WAIT_OBJECT_0) break;

        const int dw = (int)m_dstW;
        const int dh = (int)m_dstH;
        const int format = (int)m_dstFormat;
        const int need = FormatBytes(dw, dh, format);

        // Убеждаемся, что ссылки ещё живы (они меняются только после остановки потока).
        IMemAllocator* alloc = m_alloc;
        IMemInputPin* memInput = m_memInput;
        if (alloc && memInput) {
            IMediaSample* sample = nullptr;
            HRESULT hr = alloc->GetBuffer(&sample, nullptr, nullptr, 0);
            if (SUCCEEDED(hr) && sample) {
                BYTE* ptr = nullptr;
                sample->GetPointer(&ptr);
                LONG size = sample->GetSize();
                if (ptr && size >= need) {
                    FillFrame(ptr, dw, dh, format);
                    sample->SetActualDataLength(need);
                    REFERENCE_TIME t0 = mediaTime;
                    REFERENCE_TIME t1 = mediaTime + kFrameDuration;
                    sample->SetTime(&t0, &t1);
                    sample->SetSyncPoint(TRUE);
                    sample->SetDiscontinuity(FALSE);
                    sample->SetPreroll(FALSE);
                    hr = memInput->Receive(sample);
                }
                sample->Release();
            }
        }
        mediaTime += kFrameDuration;

        // Выдерживаем 60 к/с (16 мс); ожидание прерывается событием остановки.
        nextTick += (DWORD)(kFrameDuration / 10000); // 16 мс
        DWORD now = GetTickCount();
        LONG waitMs = (LONG)(nextTick - now);
        if (waitMs < 0) {
            nextTick = now;
            waitMs = 0;
        }
        if (waitMs > 0) {
            if (WaitForSingleObject(m_stopEvent, (DWORD)waitMs) == WAIT_OBJECT_0) break;
        } else {
            if (WaitForSingleObject(m_stopEvent, 0) == WAIT_OBJECT_0) break;
        }
    }
    return 0;
}

// ---- CVCFilter implementation ----

CVCFilter::CVCFilter() {
    InitializeCriticalSection(&m_cs);
    m_pin = new CVCPin(this);
    InterlockedIncrement(&g_cObj);
}

CVCFilter::~CVCFilter() {
    if (m_clock) m_clock->Release();
    if (m_pin) {
        m_pin->StopStreaming();
        // Пин не должен пережить фильтр (граф держит ссылку на фильтр, пока использует пины).
        while (m_pin->Release() > 0) {
        }
    }
    DeleteCriticalSection(&m_cs);
    InterlockedDecrement(&g_cObj);
}

STDMETHODIMP CVCFilter::QueryInterface(REFIID riid, void** ppv) {
    if (!ppv) return E_POINTER;
    if (riid == IID_IUnknown || riid == IID_IPersist || riid == IID_IMediaFilter ||
        riid == IID_IBaseFilter) {
        *ppv = (IBaseFilter*)this;
    } else {
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    AddRef();
    return S_OK;
}

STDMETHODIMP_(ULONG) CVCFilter::Release() {
    LONG r = InterlockedDecrement(&m_ref);
    if (r == 0) delete this;
    return r;
}

STDMETHODIMP CVCFilter::Stop() {
    if (m_pin) m_pin->StopStreaming();
    EnterCriticalSection(&m_cs);
    m_state = State_Stopped;
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVCFilter::Pause() {
    if (m_pin) m_pin->StopStreaming();
    EnterCriticalSection(&m_cs);
    m_state = State_Paused;
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVCFilter::Run(REFERENCE_TIME) {
    if (m_pin) m_pin->StartStreaming();
    EnterCriticalSection(&m_cs);
    m_state = State_Running;
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVCFilter::GetState(DWORD, FILTER_STATE* State) {
    if (!State) return E_POINTER;
    EnterCriticalSection(&m_cs);
    *State = m_state;
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVCFilter::SetSyncSource(IReferenceClock* pClock) {
    EnterCriticalSection(&m_cs);
    if (m_clock) m_clock->Release();
    m_clock = pClock;
    if (m_clock) m_clock->AddRef();
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVCFilter::GetSyncSource(IReferenceClock** ppClock) {
    if (!ppClock) return E_POINTER;
    EnterCriticalSection(&m_cs);
    *ppClock = m_clock;
    if (m_clock) m_clock->AddRef();
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVCFilter::EnumPins(IEnumPins** ppEnum) {
    if (!ppEnum) return E_POINTER;
    *ppEnum = new CEnumPins(this);
    return S_OK;
}

STDMETHODIMP CVCFilter::FindPin(LPCWSTR Id, IPin** ppPin) {
    if (!ppPin) return E_POINTER;
    *ppPin = nullptr;
    if (Id && lstrcmpW(Id, L"Output") == 0) {
        *ppPin = m_pin;
        m_pin->AddRef();
        return S_OK;
    }
    return VFW_E_NOT_FOUND;
}

STDMETHODIMP CVCFilter::QueryFilterInfo(FILTER_INFO* pInfo) {
    if (!pInfo) return E_POINTER;
    lstrcpynW(pInfo->achName, kFilterName, 128);
    pInfo->pGraph = m_graph;
    if (pInfo->pGraph) pInfo->pGraph->AddRef();
    return S_OK;
}

STDMETHODIMP CVCFilter::JoinFilterGraph(IFilterGraph* pGraph, LPCWSTR) {
    EnterCriticalSection(&m_cs);
    m_graph = pGraph;
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

CEnumPins::CEnumPins(CVCFilter* filter) : m_filter(filter) {
    if (m_filter) m_filter->AddRef();
}

CEnumPins::~CEnumPins() {
    if (m_filter) m_filter->Release();
}

STDMETHODIMP CEnumPins::QueryInterface(REFIID riid, void** ppv) {
    if (!ppv) return E_POINTER;
    if (riid == IID_IUnknown || riid == IID_IEnumPins) {
        *ppv = (IEnumPins*)this;
        AddRef();
        return S_OK;
    }
    *ppv = nullptr;
    return E_NOINTERFACE;
}

STDMETHODIMP CEnumPins::Clone(IEnumPins** ppEnum) {
    if (!ppEnum) return E_POINTER;
    CEnumPins* e = new CEnumPins(m_filter);
    e->m_pos = m_pos;
    *ppEnum = e;
    return S_OK;
}

STDMETHODIMP CEnumPins::Next(ULONG cPins, IPin** ppPins, ULONG* pcFetched) {
    if (!ppPins) return E_POINTER;
    ULONG fetched = 0;
    if (cPins > 0 && m_pos == 0 && m_filter) {
        IPin* pin = nullptr;
        if (SUCCEEDED(m_filter->FindPin(L"Output", &pin))) {
            ppPins[0] = pin;
            fetched = 1;
            ++m_pos;
        }
    }
    if (pcFetched) *pcFetched = fetched;
    return (cPins == fetched) ? S_OK : S_FALSE;
}

// ---------------------------------------------------------------------------
// Фабрика классов и экспорт
// ---------------------------------------------------------------------------

class CVCFactory : public IClassFactory {
public:
    STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override {
        if (!ppv) return E_POINTER;
        if (riid == IID_IUnknown || riid == IID_IClassFactory) {
            *ppv = (IClassFactory*)this;
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    STDMETHODIMP_(ULONG) AddRef() override { return InterlockedIncrement(&m_ref); }
    STDMETHODIMP_(ULONG) Release() override {
        LONG r = InterlockedDecrement(&m_ref);
        if (r == 0) delete this;
        return r;
    }
    STDMETHODIMP CreateInstance(IUnknown* pUnkOuter, REFIID riid, void** ppv) override {
        if (pUnkOuter) return CLASS_E_NOAGGREGATION;
        if (!ppv) return E_POINTER;
        CVCFilter* f = new CVCFilter();
        HRESULT hr = f->QueryInterface(riid, ppv);
        f->Release();
        return hr;
    }
    STDMETHODIMP LockServer(BOOL fLock) override {
        if (fLock)
            InterlockedIncrement(&g_cDllRef);
        else
            InterlockedDecrement(&g_cDllRef);
        return S_OK;
    }

private:
    LONG m_ref = 1;
};

// ---------------------------------------------------------------------------
// Регистрация в реестре
// ---------------------------------------------------------------------------

static LONG SetRegString(HKEY root, LPCWSTR subKey, LPCWSTR valueName, LPCWSTR data) {
    HKEY hk = nullptr;
    LONG rc = RegCreateKeyExW(root, subKey, 0, nullptr, 0, KEY_WRITE, nullptr, &hk, nullptr);
    if (rc != ERROR_SUCCESS) return rc;
    rc = RegSetValueExW(hk, valueName, 0, REG_SZ, (const BYTE*)data,
                        (DWORD)((wcslen(data) + 1) * sizeof(wchar_t)));
    RegCloseKey(hk);
    return rc;
}

static LONG SetRegDword(HKEY root, LPCWSTR subKey, LPCWSTR valueName, DWORD data) {
    HKEY hk = nullptr;
    LONG rc = RegCreateKeyExW(root, subKey, 0, nullptr, 0, KEY_WRITE, nullptr, &hk, nullptr);
    if (rc != ERROR_SUCCESS) return rc;
    rc = RegSetValueExW(hk, valueName, 0, REG_DWORD, (const BYTE*)&data, sizeof(data));
    RegCloseKey(hk);
    return rc;
}

static void DeleteRegTree(HKEY root, LPCWSTR subKey) {
    RegDeleteTreeW(root, subKey);
}

extern "C" HRESULT STDAPICALLTYPE DllRegisterServer() {
    wchar_t dllPath[MAX_PATH];
    if (!GetModuleFileNameW(g_hInst, dllPath, MAX_PATH)) return HRESULT_FROM_WIN32(GetLastError());

    wchar_t clsid[64];
    if (!StringFromGUID2(CLSID_WiFiCamVCam, clsid, 64)) return E_FAIL;

    wchar_t key[256];
    LONG rc;

    // HKCR\CLSID\{...} = Имя
    wsprintfW(key, L"CLSID\\%s", clsid);
    rc = SetRegString(HKEY_CLASSES_ROOT, key, nullptr, kFilterName);
    if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);

    // InprocServer32
    wchar_t sub[256];
    wsprintfW(sub, L"CLSID\\%s\\InprocServer32", clsid);
    rc = SetRegString(HKEY_CLASSES_ROOT, sub, nullptr, dllPath);
    if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);
    rc = SetRegString(HKEY_CLASSES_ROOT, sub, L"ThreadingModel", L"Both");
    if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);

    // Категория "Video Capture Sources": {860BB310-5D01-11d0-BD3B-00A0C911CE86}
    wsprintfW(key,
              L"CLSID\\{860BB310-5D01-11d0-BD3B-00A0C911CE86}\\Instance\\%s", clsid);
    rc = SetRegString(HKEY_CLASSES_ROOT, key, L"CLSID", clsid);
    if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);
    rc = SetRegString(HKEY_CLASSES_ROOT, key, L"FriendlyName", kFilterName);
    if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);
    // MERIT_DO_NOTUSE (0x00200000): не перебиваем камеру по умолчанию в чужих приложениях.
    rc = SetRegDword(HKEY_CLASSES_ROOT, key, L"Merit", 0x00200000);
    if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);

    return S_OK;
}

extern "C" HRESULT STDAPICALLTYPE DllUnregisterServer() {
    wchar_t clsid[64];
    if (!StringFromGUID2(CLSID_WiFiCamVCam, clsid, 64)) return E_FAIL;
    wchar_t key[256];
    wsprintfW(key, L"CLSID\\{860BB310-5D01-11d0-BD3B-00A0C911CE86}\\Instance\\%s", clsid);
    DeleteRegTree(HKEY_CLASSES_ROOT, key);
    wsprintfW(key, L"CLSID\\%s", clsid);
    DeleteRegTree(HKEY_CLASSES_ROOT, key);
    return S_OK;
}

extern "C" HRESULT STDAPICALLTYPE DllGetClassObject(REFCLSID rclsid, REFIID riid, void** ppv) {
    if (!ppv) return E_POINTER;
    if (rclsid != CLSID_WiFiCamVCam) return CLASS_E_CLASSNOTAVAILABLE;
    CVCFactory* factory = new CVCFactory();
    HRESULT hr = factory->QueryInterface(riid, ppv);
    factory->Release();
    return hr;
}

extern "C" HRESULT STDAPICALLTYPE DllCanUnloadNow() {
    return (g_cObj == 0 && g_cDllRef == 0) ? S_OK : S_FALSE;
}

BOOL APIENTRY DllMain(HMODULE hModule, DWORD reason, LPVOID) {
    if (reason == DLL_PROCESS_ATTACH) {
        g_hInst = hModule;
        DisableThreadLibraryCalls(hModule);
    }
    return TRUE;
}
