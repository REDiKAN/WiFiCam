// WiFiCamVirtualMic.cpp
//
// DirectShow audio capture filter "WiFiCam Virtual Microphone" (x64, in-proc COM server).
// Читает PCM s16le mono 48 кГц из разделяемой памяти Local\WiFiCamAudio_v1 (кольцевой буфер,
// который заполняет WiFiCam.App декодированным AAC с телефона) и отдаёт его как микрофон.
//
// Регистрация: regsvr32 /s WiFiCamVirtualMic.dll (нужны права администратора).
// Сборка: см. build.ps1 рядом.

#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>
#include <dshow.h>
#include <mmsystem.h>
#include <algorithm>
#include <cstring>

#pragma comment(lib, "strmiids.lib")
#pragma comment(lib, "ole32.lib")
#pragma comment(lib, "oleaut32.lib")
#pragma comment(lib, "advapi32.lib")
#pragma comment(lib, "user32.lib")
#pragma comment(lib, "winmm.lib")

// {C7A1E5B2-3F4D-4B8E-9A6C-2D5E8F1B7C4A}
static const GUID CLSID_WiFiCamVMic =
    {0xc7a1e5b2, 0x3f4d, 0x4b8e, {0x9a, 0x6c, 0x2d, 0x5e, 0x8f, 0x1b, 0x7c, 0x4a}};

// CLSID_AudioInputDeviceCategory = {33D9A762-90C8-11d0-BD43-00A0C911CE86}
static const wchar_t* kAudioInputCategory = L"{33D9A762-90C8-11d0-BD43-00A0C911CE86}";

static const wchar_t* kFilterName = L"WiFiCam Virtual Microphone";
static const wchar_t* kShmName = L"Local\\WiFiCamAudio_v1";

static const int kHeaderSize = 64;
static const int kRingCapacity = 1 << 18; // 262144 байта
static const int kSampleRate = 48000;
static const int kChannels = 1;
static const int kBits = 16;
static const int kBlockAlign = 2; // 16 бит моно
static const LONG kMagic = 0x31414357; // 'WCA1'

static const int kChunkMs = 20;
static const int kChunkBytes = kSampleRate / 1000 * kChunkMs * kBlockAlign; // 1920 байт (20 мс)
static const REFERENCE_TIME kChunkDuration = (REFERENCE_TIME)kChunkMs * 10000; // 200000 (100 нс)
static const LONG64 kTargetLagBytes = (LONG64)kSampleRate * kBlockAlign / 1000 * 60; // 60 мс
static const LONG64 kMaxLagBytes = (LONG64)kSampleRate * kBlockAlign / 1000 * 200; // 200 мс

static HINSTANCE g_hInst = nullptr;
static volatile LONG g_cDllRef = 0;
static volatile LONG g_cObj = 0;

// ---------------------------------------------------------------------------
// AM_MEDIA_TYPE для PCM 48000 Гц, 16 бит, моно
// ---------------------------------------------------------------------------

static AM_MEDIA_TYPE* AllocAudioType() {
    AM_MEDIA_TYPE* pmt = (AM_MEDIA_TYPE*)CoTaskMemAlloc(sizeof(AM_MEDIA_TYPE));
    if (!pmt) return nullptr;
    ZeroMemory(pmt, sizeof(*pmt));
    WAVEFORMATEX* wfx = (WAVEFORMATEX*)CoTaskMemAlloc(sizeof(WAVEFORMATEX));
    if (!wfx) {
        CoTaskMemFree(pmt);
        return nullptr;
    }
    ZeroMemory(wfx, sizeof(*wfx));
    wfx->wFormatTag = WAVE_FORMAT_PCM;
    wfx->nChannels = (WORD)kChannels;
    wfx->nSamplesPerSec = (DWORD)kSampleRate;
    wfx->nAvgBytesPerSec = (DWORD)(kSampleRate * kChannels * kBits / 8);
    wfx->nBlockAlign = (WORD)kBlockAlign;
    wfx->wBitsPerSample = (WORD)kBits;
    wfx->cbSize = 0;

    pmt->majortype = MEDIATYPE_Audio;
    pmt->subtype = MEDIASUBTYPE_PCM;
    pmt->bFixedSizeSamples = TRUE;
    pmt->bTemporalCompression = FALSE;
    pmt->lSampleSize = kBlockAlign;
    pmt->formattype = FORMAT_WaveFormatEx;
    pmt->pUnk = nullptr;
    pmt->cbFormat = sizeof(WAVEFORMATEX);
    pmt->pbFormat = (BYTE*)wfx;
    return pmt;
}

static void FreeMediaType(AM_MEDIA_TYPE* pmt) {
    if (!pmt) return;
    if (pmt->pbFormat) CoTaskMemFree(pmt->pbFormat);
    CoTaskMemFree(pmt);
}

static bool MatchAudioFormat(const AM_MEDIA_TYPE* pmt) {
    if (!pmt) return false;
    if (pmt->majortype != MEDIATYPE_Audio) return false;
    if (pmt->formattype != FORMAT_WaveFormatEx || !pmt->pbFormat ||
        pmt->cbFormat < sizeof(WAVEFORMATEX))
        return false;
    if (pmt->subtype != MEDIASUBTYPE_PCM && pmt->subtype != GUID_NULL) return false;
    const WAVEFORMATEX* wfx = (const WAVEFORMATEX*)pmt->pbFormat;
    return wfx->wFormatTag == WAVE_FORMAT_PCM &&
           wfx->nChannels == kChannels &&
           wfx->nSamplesPerSec == (DWORD)kSampleRate &&
           wfx->wBitsPerSample == kBits;
}

// ---------------------------------------------------------------------------
// Чтение кольцевого PCM-буфера из разделяемой памяти
// ---------------------------------------------------------------------------

struct AudioHeader {
    LONG magic;               // 0
    LONG sampleRate;          // 4
    LONG channels;            // 8
    LONG bits;                // 12
    volatile LONG muted;      // 16
    LONG reserved0;           // 20
    volatile LONG64 writePos; // 24
    volatile LONG64 readPos;  // 32
    LONG64 reserved1[3];      // 40..63
};
static_assert(sizeof(AudioHeader) == kHeaderSize, "AudioHeader must be 64 bytes");

class SharedAudioReader {
public:
    ~SharedAudioReader() { Close(); }

    // Заполняет dst (bytes байт) PCM-данными; при отсутствии данных/тишине — нули.
    void Read(BYTE* dst, int bytes) {
        if (!EnsureOpen()) {
            ZeroMemory(dst, (size_t)bytes);
            return;
        }
        AudioHeader* hdr = (AudioHeader*)m_view;
        if (hdr->magic != kMagic || hdr->sampleRate != kSampleRate ||
            hdr->channels != kChannels || hdr->bits != kBits) {
            ZeroMemory(dst, (size_t)bytes);
            return;
        }
        LONG64 w = *(volatile LONG64*)&hdr->writePos;
        LONG64 r = *(volatile LONG64*)&hdr->readPos;
        MemoryBarrier();

        if (hdr->muted) {
            if (w != r) InterlockedExchange64((volatile LONG64*)&hdr->readPos, w);
            ZeroMemory(dst, (size_t)bytes);
            return;
        }
        if (w - r < 0) {
            r = w;
            InterlockedExchange64((volatile LONG64*)&hdr->readPos, w);
        } else if (w - r > kMaxLagBytes) {
            // Отстали (фильтр открыли позже или приложение писали быстрее) — подтягиваемся к «живому» краю.
            r = w - kTargetLagBytes;
            InterlockedExchange64((volatile LONG64*)&hdr->readPos, r);
        }

        LONG64 avail = w - r;
        if (avail <= 0) {
            ZeroMemory(dst, (size_t)bytes);
            return;
        }
        int want = bytes;
        if (avail < want) want = (int)(avail & ~1LL);
        const BYTE* ring = m_view + kHeaderSize;
        int pos = (int)(r % kRingCapacity);
        int first = std::min(want, kRingCapacity - pos);
        memcpy(dst, ring + pos, (size_t)first);
        if (want > first) memcpy(dst + first, ring, (size_t)(want - first));
        if (want < bytes) ZeroMemory(dst + want, (size_t)(bytes - want));
        InterlockedExchange64((volatile LONG64*)&hdr->readPos, r + want);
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
        if (m_view) return true;
        m_hMap = OpenFileMappingW(FILE_MAP_READ | FILE_MAP_WRITE, FALSE, kShmName);
        if (!m_hMap) return false;
        m_view = (BYTE*)MapViewOfFile(m_hMap, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, kHeaderSize + kRingCapacity);
        if (!m_view) {
            Close();
            return false;
        }
        return true;
    }

    HANDLE m_hMap = nullptr;
    BYTE* m_view = nullptr;
};

// ---------------------------------------------------------------------------
// IMediaSample / IMemAllocator (как в фильтре виртуальной камеры)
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
        if (a.cbBuffer < kChunkBytes) a.cbBuffer = kChunkBytes;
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
    ALLOCATOR_PROPERTIES m_props = {4, kChunkBytes * 2, 1, 0};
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

class CVMFilter;
class CVMPin;

class CEnumPins : public IEnumPins {
public:
    explicit CEnumPins(CVMFilter* filter);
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
    CVMFilter* m_filter;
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
        if (cMediaTypes > 0 && m_pos == 0) {
            ppMediaTypes[0] = AllocAudioType();
            if (ppMediaTypes[0]) {
                fetched = 1;
                ++m_pos;
            }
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
// CVMPin — выходной аудио-пин (PCM 48000/16/1)
// ---------------------------------------------------------------------------

class CVMPin : public IPin, public IAMStreamConfig, public IKsPropertySet {
public:
    explicit CVMPin(CVMFilter* filter);
    ~CVMPin();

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
        return MatchAudioFormat(pmt) ? S_OK : S_FALSE;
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

    // IKsPropertySet
    STDMETHODIMP Set(REFGUID, DWORD, LPVOID, DWORD, LPVOID, DWORD) override { return E_NOTIMPL; }
    STDMETHODIMP Get(REFGUID guidPropSet, DWORD dwPropID, LPVOID, DWORD, LPVOID pPropData,
                     DWORD cbPropData, DWORD* pcbReturned) override;
    STDMETHODIMP QuerySupported(REFGUID guidPropSet, DWORD dwPropID, DWORD* pTypeSupport) override;

    void StartStreaming();
    void StopStreaming();

private:
    static DWORD WINAPI ThreadProc(LPVOID param) { return ((CVMPin*)param)->DeliverLoop(); }
    DWORD DeliverLoop();

    LONG m_ref = 1;
    CRITICAL_SECTION m_cs;
    CVMFilter* m_filter;

    IPin* m_receivePin = nullptr;
    IMemInputPin* m_memInput = nullptr;
    IMemAllocator* m_alloc = nullptr;

    bool m_connected = false;
    HANDLE m_thread = nullptr;
    HANDLE m_stopEvent = nullptr;
    SharedAudioReader m_reader;
};

// ---------------------------------------------------------------------------
// CVMFilter
// ---------------------------------------------------------------------------

class CVMFilter : public IBaseFilter {
public:
    CVMFilter();
    ~CVMFilter();

    STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override;
    STDMETHODIMP_(ULONG) AddRef() override { return InterlockedIncrement(&m_ref); }
    STDMETHODIMP_(ULONG) Release() override;

    // IPersist
    STDMETHODIMP GetClassID(CLSID* pClsID) override {
        if (!pClsID) return E_POINTER;
        *pClsID = CLSID_WiFiCamVMic;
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
    STDMETHODIMP QueryVendorInfo(LPWSTR* pVendorInfo) override {
        if (pVendorInfo) *pVendorInfo = nullptr;
        return E_NOTIMPL;
    }

private:
    LONG m_ref = 1;
    CRITICAL_SECTION m_cs;
    CVMPin* m_pin = nullptr;
    FILTER_STATE m_state = State_Stopped;
    IFilterGraph* m_graph = nullptr;
    IReferenceClock* m_clock = nullptr;
};

// ---- CVMPin implementation ----

CVMPin::CVMPin(CVMFilter* filter) : m_filter(filter) {
    InitializeCriticalSection(&m_cs);
}

CVMPin::~CVMPin() {
    StopStreaming();
    if (m_alloc) m_alloc->Release();
    if (m_receivePin) {
        m_receivePin->Disconnect();
        m_receivePin->Release();
    }
    if (m_memInput) m_memInput->Release();
    DeleteCriticalSection(&m_cs);
}

STDMETHODIMP CVMPin::QueryInterface(REFIID riid, void** ppv) {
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

STDMETHODIMP CVMPin::Get(REFGUID guidPropSet, DWORD dwPropID, LPVOID, DWORD, LPVOID pPropData,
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

STDMETHODIMP CVMPin::QuerySupported(REFGUID guidPropSet, DWORD dwPropID, DWORD* pTypeSupport) {
    if (guidPropSet != AMPROPSETID_Pin) return E_PROP_SET_UNSUPPORTED;
    if (dwPropID == AMPROPERTY_PIN_CATEGORY) {
        if (pTypeSupport) *pTypeSupport = KSPROPERTY_SUPPORT_GET;
        return S_OK;
    }
    return E_PROP_ID_UNSUPPORTED;
}

STDMETHODIMP_(ULONG) CVMPin::Release() {
    LONG r = InterlockedDecrement(&m_ref);
    if (r == 0) delete this;
    return r;
}

STDMETHODIMP CVMPin::Connect(IPin* pReceivePin, const AM_MEDIA_TYPE* pmt) {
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
    if (pmt && !MatchAudioFormat(pmt)) {
        LeaveCriticalSection(&m_cs);
        return VFW_E_TYPE_NOT_ACCEPTED;
    }

    AM_MEDIA_TYPE* mt = AllocAudioType();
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

    ALLOCATOR_PROPERTIES req, actual;
    ZeroMemory(&req, sizeof(req));
    ZeroMemory(&actual, sizeof(actual));
    alloc->GetProperties(&actual);
    req = actual;
    req.cbBuffer = kChunkBytes * 2;
    if (req.cBuffers < 4) req.cBuffers = 8;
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
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVMPin::ReceiveConnection(IPin*, const AM_MEDIA_TYPE*) {
    return VFW_E_INVALID_DIRECTION;
}

STDMETHODIMP CVMPin::Disconnect() {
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

STDMETHODIMP CVMPin::ConnectedTo(IPin** ppPin) {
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

STDMETHODIMP CVMPin::ConnectionMediaType(AM_MEDIA_TYPE* pmt) {
    if (!pmt) return E_POINTER;
    EnterCriticalSection(&m_cs);
    if (!m_connected) {
        ZeroMemory(pmt, sizeof(*pmt));
        LeaveCriticalSection(&m_cs);
        return VFW_E_NOT_CONNECTED;
    }
    AM_MEDIA_TYPE* src = AllocAudioType();
    if (!src) {
        LeaveCriticalSection(&m_cs);
        return E_OUTOFMEMORY;
    }
    *pmt = *src;
    CoTaskMemFree(src);
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVMPin::QueryPinInfo(PIN_INFO* pInfo) {
    if (!pInfo) return E_POINTER;
    pInfo->pFilter = (IBaseFilter*)m_filter;
    if (pInfo->pFilter) pInfo->pFilter->AddRef();
    pInfo->dir = PINDIR_OUTPUT;
    lstrcpynW(pInfo->achName, L"Output", 128);
    return S_OK;
}

STDMETHODIMP CVMPin::QueryId(LPWSTR* Id) {
    if (!Id) return E_POINTER;
    const wchar_t* name = L"Output";
    size_t len = (wcslen(name) + 1) * sizeof(wchar_t);
    *Id = (LPWSTR)CoTaskMemAlloc(len);
    if (!*Id) return E_OUTOFMEMORY;
    memcpy(*Id, name, len);
    return S_OK;
}

STDMETHODIMP CVMPin::EnumMediaTypes(IEnumMediaTypes** ppEnum) {
    if (!ppEnum) return E_POINTER;
    *ppEnum = new CEnumMediaTypes();
    return S_OK;
}

STDMETHODIMP CVMPin::SetFormat(AM_MEDIA_TYPE* pmt) {
    if (!MatchAudioFormat(pmt)) return VFW_E_TYPE_NOT_ACCEPTED;
    return S_OK;
}

STDMETHODIMP CVMPin::GetFormat(AM_MEDIA_TYPE** ppmt) {
    if (!ppmt) return E_POINTER;
    *ppmt = AllocAudioType();
    return *ppmt ? S_OK : E_OUTOFMEMORY;
}

STDMETHODIMP CVMPin::GetNumberOfCapabilities(int* piCount, int* piSize) {
    if (!piCount || !piSize) return E_POINTER;
    *piCount = 1;
    *piSize = (int)sizeof(AUDIO_STREAM_CONFIG_CAPS);
    return S_OK;
}

STDMETHODIMP CVMPin::GetStreamCaps(int iIndex, AM_MEDIA_TYPE** ppmt, BYTE* pSCC) {
    if (!ppmt || !pSCC) return E_POINTER;
    if (iIndex != 0) return S_FALSE;
    *ppmt = AllocAudioType();
    if (!*ppmt) return E_OUTOFMEMORY;
    AUDIO_STREAM_CONFIG_CAPS* caps = (AUDIO_STREAM_CONFIG_CAPS*)pSCC;
    ZeroMemory(caps, sizeof(*caps));
    caps->guid = FORMAT_WaveFormatEx;
    caps->MinimumChannels = kChannels;
    caps->MaximumChannels = kChannels;
    caps->ChannelsGranularity = kChannels;
    caps->MinimumBitsPerSample = kBits;
    caps->MaximumBitsPerSample = kBits;
    caps->BitsPerSampleGranularity = kBits;
    caps->MinimumSampleFrequency = kSampleRate;
    caps->MaximumSampleFrequency = kSampleRate;
    caps->SampleFrequencyGranularity = kSampleRate;
    return S_OK;
}

void CVMPin::StartStreaming() {
    EnterCriticalSection(&m_cs);
    if (m_receivePin && m_alloc && !m_thread) {
        m_stopEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        m_thread = CreateThread(nullptr, 0, ThreadProc, this, 0, nullptr);
        timeBeginPeriod(1);
    }
    LeaveCriticalSection(&m_cs);
}

void CVMPin::StopStreaming() {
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
        timeEndPeriod(1);
    }
    if (ev) CloseHandle(ev);
}

DWORD CVMPin::DeliverLoop() {
    REFERENCE_TIME mediaTime = 0;
    DWORD nextTick = GetTickCount();
    while (true) {
        if (WaitForSingleObject(m_stopEvent, 0) == WAIT_OBJECT_0) break;

        IMemAllocator* alloc = m_alloc;
        IMemInputPin* memInput = m_memInput;
        if (alloc && memInput) {
            IMediaSample* sample = nullptr;
            HRESULT hr = alloc->GetBuffer(&sample, nullptr, nullptr, 0);
            if (SUCCEEDED(hr) && sample) {
                BYTE* ptr = nullptr;
                sample->GetPointer(&ptr);
                LONG size = sample->GetSize();
                if (ptr && size >= kChunkBytes) {
                    m_reader.Read(ptr, kChunkBytes);
                    sample->SetActualDataLength(kChunkBytes);
                    REFERENCE_TIME t0 = mediaTime;
                    REFERENCE_TIME t1 = mediaTime + kChunkDuration;
                    sample->SetTime(&t0, &t1);
                    sample->SetSyncPoint(TRUE);
                    sample->SetDiscontinuity(FALSE);
                    sample->SetPreroll(FALSE);
                    hr = memInput->Receive(sample);
                }
                sample->Release();
            }
        }
        mediaTime += kChunkDuration;

        nextTick += kChunkMs;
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

// ---- CVMFilter implementation ----

CVMFilter::CVMFilter() {
    InitializeCriticalSection(&m_cs);
    m_pin = new CVMPin(this);
    InterlockedIncrement(&g_cObj);
}

CVMFilter::~CVMFilter() {
    if (m_clock) m_clock->Release();
    if (m_pin) {
        m_pin->StopStreaming();
        while (m_pin->Release() > 0) {
        }
    }
    DeleteCriticalSection(&m_cs);
    InterlockedDecrement(&g_cObj);
}

STDMETHODIMP CVMFilter::QueryInterface(REFIID riid, void** ppv) {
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

STDMETHODIMP_(ULONG) CVMFilter::Release() {
    LONG r = InterlockedDecrement(&m_ref);
    if (r == 0) delete this;
    return r;
}

STDMETHODIMP CVMFilter::Stop() {
    if (m_pin) m_pin->StopStreaming();
    EnterCriticalSection(&m_cs);
    m_state = State_Stopped;
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVMFilter::Pause() {
    if (m_pin) m_pin->StopStreaming();
    EnterCriticalSection(&m_cs);
    m_state = State_Paused;
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVMFilter::Run(REFERENCE_TIME) {
    if (m_pin) m_pin->StartStreaming();
    EnterCriticalSection(&m_cs);
    m_state = State_Running;
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVMFilter::GetState(DWORD, FILTER_STATE* State) {
    if (!State) return E_POINTER;
    EnterCriticalSection(&m_cs);
    *State = m_state;
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVMFilter::SetSyncSource(IReferenceClock* pClock) {
    EnterCriticalSection(&m_cs);
    if (m_clock) m_clock->Release();
    m_clock = pClock;
    if (m_clock) m_clock->AddRef();
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVMFilter::GetSyncSource(IReferenceClock** ppClock) {
    if (!ppClock) return E_POINTER;
    EnterCriticalSection(&m_cs);
    *ppClock = m_clock;
    if (m_clock) m_clock->AddRef();
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

STDMETHODIMP CVMFilter::EnumPins(IEnumPins** ppEnum) {
    if (!ppEnum) return E_POINTER;
    *ppEnum = new CEnumPins(this);
    return S_OK;
}

STDMETHODIMP CVMFilter::FindPin(LPCWSTR Id, IPin** ppPin) {
    if (!ppPin) return E_POINTER;
    *ppPin = nullptr;
    if (Id && lstrcmpW(Id, L"Output") == 0) {
        *ppPin = m_pin;
        m_pin->AddRef();
        return S_OK;
    }
    return VFW_E_NOT_FOUND;
}

STDMETHODIMP CVMFilter::QueryFilterInfo(FILTER_INFO* pInfo) {
    if (!pInfo) return E_POINTER;
    lstrcpynW(pInfo->achName, kFilterName, 128);
    pInfo->pGraph = m_graph;
    if (pInfo->pGraph) pInfo->pGraph->AddRef();
    return S_OK;
}

STDMETHODIMP CVMFilter::JoinFilterGraph(IFilterGraph* pGraph, LPCWSTR) {
    EnterCriticalSection(&m_cs);
    m_graph = pGraph;
    LeaveCriticalSection(&m_cs);
    return S_OK;
}

CEnumPins::CEnumPins(CVMFilter* filter) : m_filter(filter) {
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
// Фабрика классов и регистрация
// ---------------------------------------------------------------------------

class CVMCamFactory : public IClassFactory {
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
        CVMFilter* f = new CVMFilter();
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
    if (!StringFromGUID2(CLSID_WiFiCamVMic, clsid, 64)) return E_FAIL;

    wchar_t key[256];
    LONG rc;

    wsprintfW(key, L"CLSID\\%s", clsid);
    rc = SetRegString(HKEY_CLASSES_ROOT, key, nullptr, kFilterName);
    if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);

    wchar_t sub[256];
    wsprintfW(sub, L"CLSID\\%s\\InprocServer32", clsid);
    rc = SetRegString(HKEY_CLASSES_ROOT, sub, nullptr, dllPath);
    if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);
    rc = SetRegString(HKEY_CLASSES_ROOT, sub, L"ThreadingModel", L"Both");
    if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);

    // Категория «Audio Capture Sources» (CLSID_AudioInputDeviceCategory).
    wsprintfW(key, L"CLSID\\%s\\Instance\\%s", kAudioInputCategory, clsid);
    rc = SetRegString(HKEY_CLASSES_ROOT, key, L"CLSID", clsid);
    if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);
    rc = SetRegString(HKEY_CLASSES_ROOT, key, L"FriendlyName", kFilterName);
    if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);
    // MERIT_DO_NOTUSE — не перехватывать устройство по умолчанию у приложений.
    rc = SetRegDword(HKEY_CLASSES_ROOT, key, L"Merit", 0x00200000);
    if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);

    return S_OK;
}

extern "C" HRESULT STDAPICALLTYPE DllUnregisterServer() {
    wchar_t clsid[64];
    if (!StringFromGUID2(CLSID_WiFiCamVMic, clsid, 64)) return E_FAIL;
    wchar_t key[256];
    wsprintfW(key, L"CLSID\\%s\\Instance\\%s", kAudioInputCategory, clsid);
    DeleteRegTree(HKEY_CLASSES_ROOT, key);
    wsprintfW(key, L"CLSID\\%s", clsid);
    DeleteRegTree(HKEY_CLASSES_ROOT, key);
    return S_OK;
}

extern "C" HRESULT STDAPICALLTYPE DllGetClassObject(REFCLSID rclsid, REFIID riid, void** ppv) {
    if (!ppv) return E_POINTER;
    if (rclsid != CLSID_WiFiCamVMic) return CLASS_E_CLASSNOTAVAILABLE;
    CVMCamFactory* factory = new CVMCamFactory();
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
