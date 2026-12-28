using System.Runtime.InteropServices;

namespace WiFiCam.Services;

/// <summary>
/// Захват звука с микрофона ПК (WinMM waveIn, 16 кГц / 16 бит / моно, буферы по 20 мс) и подготовка данных
/// для сигналограммы: 20 частотных полос (Goertzel, лог-шкала 80 Гц – 6 кГц), 96 последних отсчётов волны
/// и общий уровень. Без внешних зависимостей; захват идёт только пока включена сигналограмма.
/// </summary>
public sealed class MicrophoneMeter : IDisposable
{
    public const int BandCount = 20;
    public const int WaveCount = 96;

    private const int SampleRate = 16000;
    private const int FftSize = 512;
    private const int NumBuffers = 4;
    private const int BufferBytes = 640; // 20 мс: 16000 Гц × 2 байта
    private const uint CallbackFunction = 0x00030000;
    private const uint WimData = 0x3C0;
    private const uint WaverrStillPlaying = 33;

    public sealed class MicDevice
    {
        public int Index { get; }
        public string Name { get; }
        public MicDevice(int index, string name) { Index = index; Name = name; }
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct WAVEINCAPSW
    {
        public ushort wMid;
        public ushort wPid;
        public uint vDriverVersion;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)]
        public string szPname;
        public uint dwFormats;
        public ushort wChannels;
        public ushort wReserved1;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct WAVEFORMATEX
    {
        public ushort wFormatTag;
        public ushort nChannels;
        public uint nSamplesPerSec;
        public uint nAvgBytesPerSec;
        public ushort nBlockAlign;
        public ushort wBitsPerSample;
        public ushort cbSize;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct WAVEHDR
    {
        public IntPtr lpData;
        public uint dwBufferLength;
        public uint dwBytesRecorded;
        public IntPtr dwUser;
        public uint dwFlags;
        public uint dwLoops;
        public IntPtr lpNext;
        public IntPtr reserved;
    }

    private delegate void WaveInProc(IntPtr hwi, uint uMsg, IntPtr dwInstance, IntPtr dwParam1, IntPtr dwParam2);

    [DllImport("winmm.dll")] private static extern uint waveInGetNumDevs();
    [DllImport("winmm.dll", CharSet = CharSet.Unicode)] private static extern uint waveInGetDevCapsW(UIntPtr uDeviceID, out WAVEINCAPSW lpCaps, uint cbCaps);
    [DllImport("winmm.dll")] private static extern uint waveInOpen(out IntPtr hwi, uint uDeviceID, ref WAVEFORMATEX wfx, WaveInProc callback, IntPtr dwInstance, uint fdwOpen);
    [DllImport("winmm.dll")] private static extern uint waveInPrepareHeader(IntPtr hwi, IntPtr pwh, uint cbwh);
    [DllImport("winmm.dll")] private static extern uint waveInUnprepareHeader(IntPtr hwi, IntPtr pwh, uint cbwh);
    [DllImport("winmm.dll")] private static extern uint waveInAddBuffer(IntPtr hwi, IntPtr pwh, uint cbwh);
    [DllImport("winmm.dll")] private static extern uint waveInStart(IntPtr hwi);
    [DllImport("winmm.dll")] private static extern uint waveInStop(IntPtr hwi);
    [DllImport("winmm.dll")] private static extern uint waveInReset(IntPtr hwi);
    [DllImport("winmm.dll")] private static extern uint waveInClose(IntPtr hwi);

    private static readonly double[] BandFreqs = BuildBandFreqs();
    private static readonly float[] Hann = BuildHann();

    private readonly object _lock = new();
    private readonly object _cbLock = new();
    private readonly object _visLock = new();

    private IntPtr _hwi;
    private IntPtr[] _hdrPtrs = Array.Empty<IntPtr>();
    private IntPtr[] _dataPtrs = Array.Empty<IntPtr>();
    private WaveInProc? _callback;
    private volatile bool _stopping = true;
    private bool _disposed;

    // Данные только для колбэка waveIn (один поток)
    private readonly float[] _roll = new float[1024];
    private int _rollCount;
    private readonly float[] _bandsWork = new float[BandCount];
    private readonly short[] _samples = new short[1024];
    private float _levelWork;

    // Снимки для отрисовки (под _visLock)
    private readonly float[] _bands = new float[BandCount];
    private readonly float[] _wave = new float[WaveCount];
    private float _level;

    /// <summary>Имя, которое просили открыть (может отличаться от фактического, если устройство не найдено).</summary>
    public string RequestedDeviceName { get; private set; } = "";

    /// <summary>Фактически открытый микрофон (пусто, если захват не идёт).</summary>
    public string ActiveDeviceName { get; private set; } = "";

    public bool IsRunning { get; private set; }

    // ------------------------------------------------------------ список устройств

    public static List<MicDevice> GetDevices()
    {
        var list = new List<MicDevice>();
        try
        {
            uint n = waveInGetNumDevs();
            uint size = (uint)Marshal.SizeOf<WAVEINCAPSW>();
            for (uint i = 0; i < n && i < 64; i++)
            {
                if (waveInGetDevCapsW((UIntPtr)i, out var caps, size) != 0) continue;
                string name = (caps.szPname ?? "").Trim();
                if (name.Length == 0) name = "Microphone " + (i + 1);
                list.Add(new MicDevice((int)i, name));
            }
        }
        catch { }
        return list;
    }

    // ------------------------------------------------------------ запуск / остановка

    /// <summary>Запускает захват выбранного микрофона (по имени; пусто или не найдено — первый доступный).</summary>
    public void Start(string? deviceName)
    {
        lock (_lock)
        {
            if (_disposed) return;
            string want = (deviceName ?? "").Trim();
            if (IsRunning && string.Equals(want, RequestedDeviceName, StringComparison.OrdinalIgnoreCase)) return;
            StopCore();
            RequestedDeviceName = want;
            var devices = GetDevices();
            if (devices.Count == 0) return;

            MicDevice? dev = null;
            if (want.Length > 0)
                dev = devices.FirstOrDefault(d => string.Equals(d.Name, want, StringComparison.OrdinalIgnoreCase));
            dev ??= devices[0];
            ActiveDeviceName = dev.Name;
            try
            {
                if (!TryOpen(dev.Index))
                {
                    ActiveDeviceName = "";
                }
            }
            catch
            {
                CloseNative();
                IsRunning = false;
                ActiveDeviceName = "";
            }
        }
    }

    public void Stop()
    {
        lock (_lock)
        {
            if (_disposed) return;
            StopCore();
        }
    }

    private void StopCore()
    {
        _stopping = true;
        IsRunning = false;
        CloseNative();
        ActiveDeviceName = "";
        _rollCount = 0;
        _levelWork = 0;
        Array.Clear(_bandsWork, 0, _bandsWork.Length);
        lock (_visLock)
        {
            Array.Clear(_bands, 0, _bands.Length);
            Array.Clear(_wave, 0, _wave.Length);
            _level = 0;
        }
    }

    private bool TryOpen(int index)
    {
        var fmt = new WAVEFORMATEX
        {
            wFormatTag = 1, // WAVE_FORMAT_PCM
            nChannels = 1,
            nSamplesPerSec = SampleRate,
            nAvgBytesPerSec = SampleRate * 2,
            nBlockAlign = 2,
            wBitsPerSample = 16,
            cbSize = 0
        };
        _callback = OnWaveIn;
        _stopping = false;
        uint rc = waveInOpen(out IntPtr hwi, (uint)index, ref fmt, _callback, IntPtr.Zero, CallbackFunction);
        if (rc != 0)
        {
            _callback = null;
            _stopping = true;
            return false;
        }
        _hwi = hwi;

        int hdrSize = Marshal.SizeOf<WAVEHDR>();
        _hdrPtrs = new IntPtr[NumBuffers];
        _dataPtrs = new IntPtr[NumBuffers];
        bool ok = true;
        for (int i = 0; i < NumBuffers && ok; i++)
        {
            IntPtr data = Marshal.AllocHGlobal(BufferBytes);
            IntPtr hdr = Marshal.AllocHGlobal(hdrSize);
            var wh = new WAVEHDR { lpData = data, dwBufferLength = BufferBytes };
            Marshal.StructureToPtr(wh, hdr, false);
            _dataPtrs[i] = data;
            _hdrPtrs[i] = hdr;
            uint r = waveInPrepareHeader(hwi, hdr, (uint)hdrSize);
            if (r == 0) r = waveInAddBuffer(hwi, hdr, (uint)hdrSize);
            if (r != 0) ok = false;
        }
        if (ok && waveInStart(hwi) != 0) ok = false;
        if (!ok)
        {
            CloseNative();
            return false;
        }
        IsRunning = true;
        return true;
    }

    private void CloseNative()
    {
        _stopping = true;
        IntPtr hwi = _hwi;
        _hwi = IntPtr.Zero;
        int hdrSize = Marshal.SizeOf<WAVEHDR>();
        if (hwi != IntPtr.Zero)
        {
            try { waveInStop(hwi); } catch { }
            try { waveInReset(hwi); } catch { }
            foreach (var hdr in _hdrPtrs)
            {
                if (hdr == IntPtr.Zero) continue;
                for (int attempt = 0; attempt < 100; attempt++)
                {
                    uint rc = waveInUnprepareHeader(hwi, hdr, (uint)hdrSize);
                    if (rc != WaverrStillPlaying) break;
                    Thread.Sleep(5);
                }
            }
            try { waveInClose(hwi); } catch { }
        }

        // Дожидаемся завершения возможного колбэка и только потом освобождаем буферы.
        lock (_cbLock)
        {
            foreach (var hdr in _hdrPtrs)
                if (hdr != IntPtr.Zero) Marshal.FreeHGlobal(hdr);
            foreach (var data in _dataPtrs)
                if (data != IntPtr.Zero) Marshal.FreeHGlobal(data);
            _hdrPtrs = Array.Empty<IntPtr>();
            _dataPtrs = Array.Empty<IntPtr>();
        }
        _callback = null;
    }

    // ------------------------------------------------------------ колбэк waveIn

    private void OnWaveIn(IntPtr hwi, uint uMsg, IntPtr dwInstance, IntPtr dwParam1, IntPtr dwParam2)
    {
        if (uMsg != WimData || dwParam1 == IntPtr.Zero) return;
        lock (_cbLock)
        {
            if (_stopping) return;
            try
            {
                var wh = Marshal.PtrToStructure<WAVEHDR>(dwParam1);
                int bytes = (int)Math.Min(wh.dwBytesRecorded, wh.dwBufferLength);
                int count = bytes / 2;
                if (wh.lpData != IntPtr.Zero && count > 0)
                {
                    if (count > _samples.Length) count = _samples.Length;
                    Marshal.Copy(wh.lpData, _samples, 0, count);
                    ProcessSamples(_samples, count);
                }
                if (!_stopping && _hwi != IntPtr.Zero)
                    waveInAddBuffer(_hwi, dwParam1, (uint)Marshal.SizeOf<WAVEHDR>());
            }
            catch { }
        }
    }

    private void ProcessSamples(short[] samples, int count)
    {
        // 1. Общий уровень (RMS) с быстрой атакой и плавным спадом.
        double sumSq = 0;
        for (int i = 0; i < count; i++)
        {
            double v = samples[i] / 32768.0;
            sumSq += v * v;
        }
        float rms = (float)Math.Sqrt(sumSq / count);
        float levelNow = Math.Clamp(rms * 3.5f, 0f, 1f);
        _levelWork = levelNow > _levelWork
            ? _levelWork + (levelNow - _levelWork) * 0.65f
            : _levelWork + (levelNow - _levelWork) * 0.12f;

        // 2. Скользящий хвост последних отсчётов (волна + спектр).
        int keep = Math.Min(_rollCount, FftSize);
        if (_rollCount > keep)
            Array.Copy(_roll, _rollCount - keep, _roll, 0, keep);
        _rollCount = keep;
        for (int i = 0; i < count && _rollCount < _roll.Length; i++)
            _roll[_rollCount++] = samples[i] / 32768f;

        // 3. Частотные полосы (Goertzel по 512 отсчётам с окном Ханна), только когда накопилось 512 отсчётов.
        if (_rollCount >= FftSize)
        {
            int offset = _rollCount - FftSize;
            for (int b = 0; b < BandCount; b++)
            {
                double w = 2.0 * Math.PI * BandFreqs[b] / SampleRate;
                double coeff = 2.0 * Math.Cos(w);
                double s1 = 0, s2 = 0;
                for (int i = 0; i < FftSize; i++)
                {
                    double x = _roll[offset + i] * Hann[i];
                    double s0 = x + coeff * s1 - s2;
                    s2 = s1;
                    s1 = s0;
                }
                double power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
                double amp = 4.0 * Math.Sqrt(Math.Max(0.0, power)) / FftSize;
                double db = 20.0 * Math.Log10(amp + 1e-9);
                float v = (float)Math.Clamp((db + 62.0) / 52.0, 0.0, 1.0); // −62…−10 дБ → 0…1
                float prev = _bandsWork[b];
                _bandsWork[b] = v > prev ? prev + (v - prev) * 0.65f : prev + (v - prev) * 0.16f;
            }
        }

        // 4. Публикуем снимок для отрисовки.
        lock (_visLock)
        {
            Array.Copy(_bandsWork, _bands, BandCount);
            _level = _levelWork;
            int start = _rollCount - WaveCount;
            if (start >= 0)
                for (int i = 0; i < WaveCount; i++)
                    _wave[i] = _roll[start + i];
        }
    }

    // ------------------------------------------------------------ снимки для отрисовки

    public void CopyBands(float[] dest)
    {
        lock (_visLock) Array.Copy(_bands, dest, Math.Min(dest.Length, BandCount));
    }

    public void CopyWave(float[] dest)
    {
        lock (_visLock) Array.Copy(_wave, dest, Math.Min(dest.Length, WaveCount));
    }

    public float Level
    {
        get { lock (_visLock) return _level; }
    }

    // ------------------------------------------------------------ построение констант

    private static double[] BuildBandFreqs()
    {
        var a = new double[BandCount];
        const double lo = 80.0, hi = 6000.0;
        for (int i = 0; i < BandCount; i++)
            a[i] = lo * Math.Pow(hi / lo, i / (double)(BandCount - 1));
        return a;
    }

    private static float[] BuildHann()
    {
        var w = new float[FftSize];
        for (int i = 0; i < FftSize; i++)
            w[i] = (float)(0.5 - 0.5 * Math.Cos(2.0 * Math.PI * i / (FftSize - 1)));
        return w;
    }

    public void Dispose()
    {
        lock (_lock)
        {
            if (_disposed) return;
            _disposed = true;
            StopCore();
        }
    }
}
