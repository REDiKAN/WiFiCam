using System.Runtime.InteropServices;
using FFmpeg.AutoGen;

namespace WiFiCam.Services;

/// <summary>
/// AAC-LC декодер на FFmpeg (libavcodec). На выходе — моно s16le; многоканальный звук микшируется в моно.
/// Extradata (AudioSpecificConfig) приходит с телефона в сообщении AUDIO_CONFIG.
/// </summary>
public sealed unsafe class AacDecoder : IDisposable
{
    public delegate void PcmHandler(short[] samples, int count);

    private readonly object _sync = new();
    private readonly byte[] _extradata;
    private readonly int _channels;
    private readonly int _sampleRate;
    private AVCodecContext* _ctx;
    private AVPacket* _pkt;
    private AVFrame* _frame;
    private byte* _extraPtr;
    private short[] _mono = new short[2048];
    private bool _disposed;

    public AacDecoder(byte[] extradata, int sampleRate, int channels)
    {
        ffmpeg.RootPath = AppContext.BaseDirectory;
        ffmpeg.av_log_set_level(ffmpeg.AV_LOG_ERROR);

        _extradata = extradata;
        _sampleRate = sampleRate > 0 ? sampleRate : SharedAudioWriter.SampleRate;
        _channels = channels > 0 ? channels : 1;

        var codec = ffmpeg.avcodec_find_decoder(AVCodecID.AV_CODEC_ID_AAC);
        if (codec == null)
            throw new InvalidOperationException("FFmpeg: AAC-декодер не найден");

        _ctx = ffmpeg.avcodec_alloc_context3(codec);
        if (_ctx == null)
            throw new InvalidOperationException("FFmpeg: не удалось создать контекст AAC-декодера");

        _ctx->thread_count = 1;
        _ctx->sample_rate = _sampleRate;

        if (_extradata.Length > 0)
        {
            const int pad = 64; // AV_INPUT_BUFFER_PADDING_SIZE
            _extraPtr = (byte*)ffmpeg.av_mallocz((ulong)(_extradata.Length + pad));
            if (_extraPtr == null)
                throw new InvalidOperationException("FFmpeg: не удалось выделить extradata");
            Marshal.Copy(_extradata, 0, (IntPtr)_extraPtr, _extradata.Length);
            _ctx->extradata = _extraPtr;
            _ctx->extradata_size = _extradata.Length;
        }

        int rc = ffmpeg.avcodec_open2(_ctx, codec, null);
        if (rc < 0)
            throw new InvalidOperationException($"FFmpeg: avcodec_open2 (AAC) завершился с ошибкой {rc}");

        _pkt = ffmpeg.av_packet_alloc();
        _frame = ffmpeg.av_frame_alloc();
        if (_pkt == null || _frame == null)
            throw new InvalidOperationException("FFmpeg: не удалось выделить пакет/кадр AAC");
    }

    public void Reset()
    {
        lock (_sync)
        {
            if (!_disposed && _ctx != null) ffmpeg.avcodec_flush_buffers(_ctx);
        }
    }

    /// <summary>Декодирует один AAC-пакет; для каждого кадра вызывает onPcm (моно s16le).</summary>
    public int Decode(byte[] data, int offset, int count, PcmHandler onPcm)
    {
        if (count <= 0) return 0;
        lock (_sync)
        {
            if (_disposed || _ctx == null || _pkt == null || _frame == null) return 0;

            if (ffmpeg.av_new_packet(_pkt, count) < 0) return 0;
            Marshal.Copy(data, offset, (IntPtr)_pkt->data, count);

            int rc = ffmpeg.avcodec_send_packet(_ctx, _pkt);
            ffmpeg.av_packet_unref(_pkt);
            if (rc < 0 && rc != -11 /* EAGAIN */) return 0;

            int frames = 0;
            while (true)
            {
                rc = ffmpeg.avcodec_receive_frame(_ctx, _frame);
                if (rc < 0) break;
                frames++;
                try
                {
                    ConvertAndEmit(onPcm);
                }
                finally
                {
                    ffmpeg.av_frame_unref(_frame);
                }
            }
            return frames;
        }
    }

    private void ConvertAndEmit(PcmHandler onPcm)
    {
        int n = _frame->nb_samples;
        if (n <= 0) return;
        int ch = _frame->ch_layout.nb_channels;
        if (ch < 1) ch = 1;
        if (ch > 8) ch = 8;

        // Микшируем в моно (усреднение каналов): на телефоне AAC-LC моно 48 кГц, но на всякий случай.
        if (_mono.Length < n) _mono = new short[n];

        int fmt = _frame->format;
        var dst = _mono;
        if (fmt == 8 /* AV_SAMPLE_FMT_FLTP */)
        {
            for (int i = 0; i < n; i++)
            {
                float sum = 0;
                for (int c = 0; c < ch; c++)
                    sum += ((float*)_frame->data[(uint)c])[i];
                dst[i] = FloatToS16(sum / ch);
            }
        }
        else if (fmt == 3 /* AV_SAMPLE_FMT_FLT */)
        {
            var p = (float*)_frame->data[0];
            for (int i = 0; i < n; i++)
            {
                float sum = 0;
                for (int c = 0; c < ch; c++) sum += p[i * ch + c];
                dst[i] = FloatToS16(sum / ch);
            }
        }
        else if (fmt == 6 /* AV_SAMPLE_FMT_S16P */)
        {
            for (int i = 0; i < n; i++)
            {
                int sum = 0;
                for (int c = 0; c < ch; c++)
                    sum += ((short*)_frame->data[(uint)c])[i];
                dst[i] = (short)(sum / ch);
            }
        }
        else if (fmt == 1 /* AV_SAMPLE_FMT_S16 */)
        {
            var p = (short*)_frame->data[0];
            for (int i = 0; i < n; i++)
            {
                if (ch == 1)
                {
                    dst[i] = p[i];
                }
                else
                {
                    int sum = 0;
                    for (int c = 0; c < ch; c++) sum += p[i * ch + c];
                    dst[i] = (short)(sum / ch);
                }
            }
        }
        else
        {
            // Неизвестный/неподдерживаемый формат (например, double) — пропускаем кадр.
            return;
        }

        onPcm(dst, n);
    }

    private static short FloatToS16(float v)
    {
        float s = v * 32767f;
        if (float.IsNaN(s)) return 0;
        if (s > 32767f) return 32767;
        if (s < -32768f) return -32768;
        return (short)MathF.Round(s);
    }

    public void Dispose()
    {
        lock (_sync)
        {
            if (_disposed) return;
            _disposed = true;
            if (_frame != null)
            {
                var f = _frame;
                ffmpeg.av_frame_free(&f);
                _frame = null;
            }
            if (_pkt != null)
            {
                var p = _pkt;
                ffmpeg.av_packet_free(&p);
                _pkt = null;
            }
            if (_ctx != null)
            {
                // avcodec_free_context сам освобождает ctx->extradata (наш _extraPtr) — повторно его не освобождаем.
                var c = _ctx;
                ffmpeg.avcodec_free_context(&c);
                _ctx = null;
                _extraPtr = null;
            }
        }
    }
}
