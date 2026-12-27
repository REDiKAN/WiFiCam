using System.Buffers.Binary;

namespace WiFiCam.Services;

/// <summary>
/// Аудиотракт ПК: AUDIO_CONFIG/AUDIO от телефона → AAC-декодер (FFmpeg) → PCM s16le mono 48 кГц →
/// разделяемая память для C++ фильтра «WiFiCam Virtual Microphone». Считает уровень сигнала (RMS, дБ).
/// </summary>
public sealed class AudioPipeline : IDisposable
{
    private readonly SharedAudioWriter _writer = new();
    private readonly object _sync = new(); // защищает _decoder
    private AacDecoder? _decoder;
    private long _levelBits; // double (сглаженное RMS в отсчётах s16) в битах, для Interlocked
    private long _lastAudioTick;
    private long _audioPackets;
    private long _audioBytes;
    private volatile bool _muted;
    private bool _disposed;

    public bool Muted => _muted;
    public bool HasDecoder { get { lock (_sync) return _decoder != null; } }
    public long AudioPackets => Interlocked.Read(ref _audioPackets);
    public long AudioBytes => Interlocked.Read(ref _audioBytes);
    public long DroppedBytes => _writer.DroppedBytes;
    public long BufferedBytes => _writer.BufferedBytes;

    public void SetMuted(bool muted)
    {
        _muted = muted;
        _writer.SetMuted(muted);
        if (muted)
        {
            Interlocked.Exchange(ref _levelBits, 0);
            Interlocked.Exchange(ref _lastAudioTick, 0);
        }
    }

    /// <summary>Сброс декодера при обрыве/остановке потока. Разделяемая память и настройка mute сохраняются.</summary>
    public void OnStreamStopped()
    {
        lock (_sync)
        {
            try { _decoder?.Dispose(); } catch { }
            _decoder = null;
        }
        Interlocked.Exchange(ref _levelBits, 0);
        Interlocked.Exchange(ref _lastAudioTick, 0);
    }

    /// <summary>
    /// AUDIO_CONFIG (0x13): [u8 codec=1 (AAC-LC)][u8 channels][u32 sampleRate LE][u16 extradataLen LE][extradata].
    /// </summary>
    public void OnAudioConfig(byte[] payload, int len)
    {
        if (len < 8) return;
        int codec = payload[0];
        int channels = payload[1];
        int sampleRate = (int)BinaryPrimitives.ReadUInt32LittleEndian(payload.AsSpan(2, 4));
        int extraLen = BinaryPrimitives.ReadUInt16LittleEndian(payload.AsSpan(6, 2));
        if (codec != 1 || extraLen < 0 || 8 + extraLen > len)
        {
            Log.Write($"Audio config ignored: codec={codec} channels={channels} rate={sampleRate} extra={extraLen} len={len}");
            return;
        }
        if (channels < 1 || channels > 2 || sampleRate < 8000 || sampleRate > 96000) return;

        var extra = new byte[extraLen];
        Buffer.BlockCopy(payload, 8, extra, 0, extraLen);
        lock (_sync)
        {
            try { _decoder?.Dispose(); } catch { }
            _decoder = null;
            try
            {
                _decoder = new AacDecoder(extra, sampleRate, channels);
                Log.Write($"Audio config: codec=AAC-LC channels={channels} rate={sampleRate} extradata={extraLen}B");
            }
            catch (Exception ex)
            {
                Log.Write("Audio decoder init failed: " + ex.Message);
            }
        }
        Interlocked.Exchange(ref _levelBits, 0);
    }

    /// <summary>AUDIO (0x12): [u8 flags][i64 ptsUs LE][AAC raw frame].</summary>
    public void OnAudioPacket(byte[] payload, int len)
    {
        if (len <= 9) return;
        AacDecoder? dec;
        lock (_sync) dec = _decoder;
        if (dec == null) return;
        try
        {
            dec.Decode(payload, 9, len - 9, OnPcm);
            Interlocked.Add(ref _audioBytes, len);
            Interlocked.Increment(ref _audioPackets);
        }
        catch (Exception ex)
        {
            Log.Write("Audio decode error: " + ex.Message);
        }
    }

    private void OnPcm(short[] samples, int count)
    {
        if (count <= 0) return;
        double sumSq = 0;
        for (int i = 0; i < count; i++)
        {
            double s = samples[i];
            sumSq += s * s;
        }
        double rms = Math.Sqrt(sumSq / count);
        // Сглаживание: быстрая атака (0.55) и плавное затухание (0.2).
        long oldBits = Interlocked.Read(ref _levelBits);
        double old = BitConverter.Int64BitsToDouble(oldBits);
        double next = rms > old ? old * 0.45 + rms * 0.55 : old * 0.80 + rms * 0.20;
        Interlocked.Exchange(ref _levelBits, BitConverter.DoubleToInt64Bits(next));
        Interlocked.Exchange(ref _lastAudioTick, Environment.TickCount64);
        _writer.WritePcm(samples, count);
    }

    /// <summary>Уровень сигнала в дБFS (−60..0). При mute или отсутствии звука >1.2 с — −60.</summary>
    public double LevelDb
    {
        get
        {
            if (_muted) return -60;
            long last = Interlocked.Read(ref _lastAudioTick);
            if (last == 0 || Environment.TickCount64 - last > 1200) return -60;
            double rms = Math.Max(0, BitConverter.Int64BitsToDouble(Interlocked.Read(ref _levelBits)));
            if (rms < 1) return -60;
            double db = 20.0 * Math.Log10(rms / 32768.0);
            return Math.Clamp(db, -60.0, 0.0);
        }
    }

    /// <summary>Уровень для индикатора: 0..100 % (шкала −60..0 дБ).</summary>
    public double LevelPercent => Math.Clamp((LevelDb + 60.0) / 60.0 * 100.0, 0.0, 100.0);

    public bool IsSignalActive
    {
        get
        {
            if (_muted) return false;
            long last = Interlocked.Read(ref _lastAudioTick);
            return last != 0 && Environment.TickCount64 - last <= 1200;
        }
    }

    public void Dispose()
    {
        if (_disposed) return;
        _disposed = true;
        OnStreamStopped();
        _writer.Dispose();
    }
}
