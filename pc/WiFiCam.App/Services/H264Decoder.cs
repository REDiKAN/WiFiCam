using System.Runtime.InteropServices;
using FFmpeg.AutoGen;

namespace WiFiCam.Services;

/// <summary>H.264-декодер на FFmpeg (libavcodec), низкая задержка, один поток.</summary>
public sealed unsafe class H264Decoder : IDisposable
{
    /// <summary>format: 0 = YUV420P (y, u, v раздельно), 1 = NV12 (y, uv).</summary>
    public delegate void DecodedFrameHandler(byte* y, byte* u, byte* v, int ys, int us, int vs,
        int width, int height, int format);

    private readonly object _sync = new();
    private AVCodecContext* _ctx;
    private AVPacket* _pkt;
    private AVFrame* _frame;
    private bool _disposed;

    /// <param name="codecName">"h264" или "hevc" (H.265).</param>
    public H264Decoder(string codecName = "h264")
    {
        ffmpeg.RootPath = AppContext.BaseDirectory;
        ffmpeg.av_log_set_level(ffmpeg.AV_LOG_ERROR);

        var codecId = codecName == "hevc" ? AVCodecID.AV_CODEC_ID_HEVC : AVCodecID.AV_CODEC_ID_H264;
        var codec = ffmpeg.avcodec_find_decoder(codecId);
        if (codec == null)
            throw new InvalidOperationException($"FFmpeg: декодер {codecName} не найден");

        _ctx = ffmpeg.avcodec_alloc_context3(codec);
        if (_ctx == null)
            throw new InvalidOperationException("FFmpeg: не удалось создать контекст декодера");

        _ctx->flags |= 0x2; // AV_CODEC_FLAG_LOW_DELAY
        _ctx->thread_count = 1;

        var rc = ffmpeg.avcodec_open2(_ctx, codec, null);
        if (rc < 0)
            throw new InvalidOperationException($"FFmpeg: avcodec_open2 завершился с ошибкой {rc}");

        _pkt = ffmpeg.av_packet_alloc();
        _frame = ffmpeg.av_frame_alloc();
        if (_pkt == null || _frame == null)
            throw new InvalidOperationException("FFmpeg: не удалось выделить пакет/кадр");
    }

    /// <summary>Сброс состояния декодера (после смены камеры или параметров кодирования).</summary>
    public void Reset()
    {
        lock (_sync)
        {
            if (_disposed || _ctx == null) return;
            ffmpeg.avcodec_flush_buffers(_ctx);
        }
    }

    /// <summary>
    /// Отправляет пакет Annex-B в декодер и синхронно вызывает onFrame для всех полученных кадров.
    /// Возвращает число декодированных кадров.
    /// </summary>
    public int Decode(byte[] data, int offset, int count, bool keyframe, DecodedFrameHandler onFrame)
    {
        if (count <= 0) return 0;
        lock (_sync)
        {
            if (_disposed || _ctx == null || _pkt == null || _frame == null) return 0;

            if (ffmpeg.av_new_packet(_pkt, count) < 0) return 0;
            Marshal.Copy(data, offset, (IntPtr)_pkt->data, count);
            _pkt->flags = keyframe ? 1 : 0; // AV_PKT_FLAG_KEY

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
                    Emit(onFrame);
                }
                finally
                {
                    ffmpeg.av_frame_unref(_frame);
                }
            }
            return frames;
        }
    }

    private void Emit(DecodedFrameHandler onFrame)
    {
        int w = _frame->width;
        int h = _frame->height;
        int fmt = _frame->format;

        // AV_PIX_FMT_YUV420P = 0, AV_PIX_FMT_YUVJ420P = 12, AV_PIX_FMT_NV12 = 23
        if (fmt == 0 || fmt == 12)
        {
            onFrame(_frame->data[0], _frame->data[1], _frame->data[2],
                _frame->linesize[0], _frame->linesize[1], _frame->linesize[2], w, h, 0);
        }
        else if (fmt == 23)
        {
            onFrame(_frame->data[0], _frame->data[1], null,
                _frame->linesize[0], _frame->linesize[1], 0, w, h, 1);
        }
        // прочие форматы (маловероятны для программного H.264) пропускаем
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
                var c = _ctx;
                ffmpeg.avcodec_free_context(&c);
                _ctx = null;
            }
        }
    }
}
