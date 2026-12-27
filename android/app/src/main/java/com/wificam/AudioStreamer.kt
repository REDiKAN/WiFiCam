package com.wificam

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.PixelFormat
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioPlaybackCaptureConfiguration
import android.media.AudioRecord
import android.media.ImageReader
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.MediaRecorder
import android.media.projection.MediaProjection
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import java.nio.ByteOrder
import java.util.concurrent.ArrayBlockingQueue
import kotlin.concurrent.thread

/**
 * Захват звука телефона и отправка AAC-LC (48 кГц, моно, 64 кбит/с):
 *  - "mic"        — только микрофон (AudioRecord);
 *  - "mic_system" — микрофон + системный звук телефона (AudioPlaybackCapture, Android 10+, нужно разрешение MediaProjection).
 * Кадры AAC отдаются в [Callbacks.onFrame] без ADTS; AudioSpecificConfig (0x11 0x88) — один раз в [Callbacks.onConfig].
 */
class AudioStreamer(
    private val context: Context,
    private val requestedSource: String,
    private val projection: MediaProjection?,
    private val callbacks: Callbacks
) {
    interface Callbacks {
        fun onConfig(extradata: ByteArray, sampleRate: Int, channels: Int)
        fun onFrame(data: ByteArray, ptsUs: Long)
        fun onState(active: Boolean, actualSource: String, note: String?)
    }

    companion object {
        private const val TAG = "WiFiCamAudio"
        const val SAMPLE_RATE = 48000
        const val CHANNELS = 1
        const val BITRATE = 64000
        private const val CHUNK_SAMPLES = 960 // 20 мс при 48 кГц
        private const val CHUNK_BYTES = CHUNK_SAMPLES * 2
        // AudioSpecificConfig для AAC-LC 48000 Гц, моно: objectType=2, freqIndex=3, channelConfig=1.
        private val DEFAULT_ASC = byteArrayOf(0x11, 0x88.toByte())
    }

    @Volatile
    private var running = false
    private var codec: MediaCodec? = null
    private var micRecord: AudioRecord? = null
    private var sysRecord: AudioRecord? = null
    private var virtualDisplay: VirtualDisplay? = null
    private var imageReader: ImageReader? = null
    private var projectionCallback: MediaProjection.Callback? = null
    private var micThread: Thread? = null
    private var sysThread: Thread? = null
    private var outThread: Thread? = null
    private val sysQueue = ArrayBlockingQueue<ShortArray>(4)
    private val feedLock = Any()
    private var ptsUs = 0L

    fun start() {
        if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            callbacks.onState(false, "mic", "нет разрешения на микрофон — перезапустите WiFiCam и разрешите доступ к микрофону")
            return
        }
        try {
            val format = MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_AAC, SAMPLE_RATE, CHANNELS).apply {
                setInteger(MediaFormat.KEY_AAC_PROFILE, MediaCodecInfo.CodecProfileLevel.AACObjectLC)
                setInteger(MediaFormat.KEY_BIT_RATE, BITRATE)
                setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 16384)
            }
            val enc = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_AUDIO_AAC)
            enc.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            enc.start()
            codec = enc
            ptsUs = 0

            var actualSource = "mic"
            var note: String? = null

            val minBuf = AudioRecord.getMinBufferSize(SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
            val mic = AudioRecord.Builder()
                .setAudioSource(MediaRecorder.AudioSource.MIC)
                .setAudioFormat(
                    AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(SAMPLE_RATE)
                        .setChannelMask(AudioFormat.CHANNEL_IN_MONO)
                        .build()
                )
                .setBufferSizeInBytes(maxOf(minBuf, CHUNK_BYTES * 4))
                .build()
            if (mic.state != AudioRecord.STATE_INITIALIZED) {
                try { mic.release() } catch (_: Exception) {}
                throw IllegalStateException("микрофон недоступен")
            }
            micRecord = mic

            if (requestedSource == "mic_system") {
                if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
                    note = "системный звук не поддерживается (Android < 10) — только микрофон"
                } else if (projection == null) {
                    note = "нет доступа к системному звуку — только микрофон"
                } else {
                    try {
                        val cfg = AudioPlaybackCaptureConfiguration.Builder(projection)
                            .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                            .addMatchingUsage(AudioAttributes.USAGE_GAME)
                            .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
                            .build()
                        val minSys = AudioRecord.getMinBufferSize(SAMPLE_RATE, AudioFormat.CHANNEL_IN_STEREO, AudioFormat.ENCODING_PCM_16BIT)
                        val sys = AudioRecord.Builder()
                            .setAudioPlaybackCaptureConfig(cfg)
                            .setAudioFormat(
                                AudioFormat.Builder()
                                    .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                                    .setSampleRate(SAMPLE_RATE)
                                    .setChannelMask(AudioFormat.CHANNEL_IN_STEREO)
                                    .build()
                            )
                            .setBufferSizeInBytes(maxOf(minSys, CHUNK_BYTES * 2 * 4))
                            .build()
                        if (sys.state != AudioRecord.STATE_INITIALIZED) {
                            try { sys.release() } catch (_: Exception) {}
                            note = "системный звук недоступен — только микрофон"
                        } else {
                            // Для активного MediaProjection создаём минимальный виртуальный дисплей 1×1.
                            try {
                                // Android 14+: перед createVirtualDisplay нужен зарегистрированный Callback.
                                val cb = object : MediaProjection.Callback() {
                                    override fun onStop() {
                                        Log.d(TAG, "MediaProjection stopped")
                                    }
                                }
                                projection.registerCallback(cb, Handler(Looper.getMainLooper()))
                                projectionCallback = cb
                                val ir = ImageReader.newInstance(1, 1, PixelFormat.RGBA_8888, 2)
                                imageReader = ir
                                virtualDisplay = projection.createVirtualDisplay(
                                    "WiFiCamAudio", 1, 1, 1,
                                    DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                                    ir.surface, null, Handler(Looper.getMainLooper())
                                )
                            } catch (e: Exception) {
                                Log.w(TAG, "virtual display: ${e.message}")
                            }
                            sysRecord = sys
                            actualSource = "mic_system"
                        }
                    } catch (e: Exception) {
                        note = "системный звук недоступен: ${e.message} — только микрофон"
                    }
                }
            }

            callbacks.onConfig(DEFAULT_ASC, SAMPLE_RATE, CHANNELS)

            running = true
            mic.startRecording()
            sysRecord?.startRecording()
            outThread = thread(name = "WiFiCamAudioOut", isDaemon = true) { outputLoop() }
            val mixer = actualSource == "mic_system"
            micThread = thread(name = "WiFiCamAudioMic", isDaemon = true) { micLoop(mixer) }
            if (mixer) sysThread = thread(name = "WiFiCamAudioSys", isDaemon = true) { sysLoop() }
            callbacks.onState(true, actualSource, note)
        } catch (e: Exception) {
            Log.w(TAG, "audio start failed: ${e.message}")
            stopInternal()
            callbacks.onState(false, "mic", "ошибка звука: ${e.message}")
        }
    }

    private fun micLoop(mixer: Boolean) {
        val buf = ShortArray(CHUNK_SAMPLES)
        val mix = if (mixer) ShortArray(CHUNK_SAMPLES) else buf
        while (running) {
            val n = try {
                micRecord?.read(buf, 0, CHUNK_SAMPLES) ?: -1
            } catch (_: Exception) {
                -1
            }
            if (n <= 0) {
                if (!running) break
                try { Thread.sleep(5) } catch (_: InterruptedException) { break }
                continue
            }
            if (mixer) {
                var sys: ShortArray? = null
                while (true) {
                    val x = sysQueue.poll() ?: break
                    sys = x
                }
                for (i in 0 until n) {
                    val v = buf[i].toInt() + (if (sys != null && i < sys.size) sys[i].toInt() else 0)
                    mix[i] = v.coerceIn(-32768, 32767).toShort()
                }
                feed(mix, n)
            } else {
                feed(buf, n)
            }
        }
    }

    private fun sysLoop() {
        val stereo = ShortArray(CHUNK_SAMPLES * 2)
        val mono = ShortArray(CHUNK_SAMPLES)
        while (running) {
            val n = try {
                sysRecord?.read(stereo, 0, stereo.size) ?: -1
            } catch (_: Exception) {
                -1
            }
            if (n <= 0) {
                if (!running) break
                try { Thread.sleep(5) } catch (_: InterruptedException) { break }
                continue
            }
            val frames = n / 2
            for (i in 0 until frames) {
                val l = stereo[i * 2].toInt()
                val r = stereo[i * 2 + 1].toInt()
                mono[i] = ((l + r) / 2).toShort()
            }
            val copy = ShortArray(CHUNK_SAMPLES)
            System.arraycopy(mono, 0, copy, 0, minOf(frames, CHUNK_SAMPLES))
            if (!sysQueue.offer(copy)) {
                sysQueue.poll()
                sysQueue.offer(copy)
            }
        }
    }

    private fun feed(samples: ShortArray, count: Int) {
        synchronized(feedLock) {
            if (!running) return
            val c = codec ?: return
            val idx = try {
                c.dequeueInputBuffer(15000)
            } catch (_: Exception) {
                -1
            }
            if (idx < 0) return
            try {
                val ib = c.getInputBuffer(idx) ?: return
                ib.clear()
                ib.order(ByteOrder.LITTLE_ENDIAN)
                val sb = ib.asShortBuffer()
                val n = minOf(count, sb.remaining())
                sb.put(samples, 0, n)
                c.queueInputBuffer(idx, 0, n * 2, ptsUs, 0)
                ptsUs += n * 1_000_000L / SAMPLE_RATE
            } catch (_: Exception) {
                // буфер недоступен — пропускаем чанк
            }
        }
    }

    private fun outputLoop() {
        val info = MediaCodec.BufferInfo()
        while (running) {
            val c = codec ?: break
            val idx = try {
                c.dequeueOutputBuffer(info, 10000)
            } catch (_: Exception) {
                break
            }
            if (idx >= 0) {
                try {
                    if (info.size > 0 && (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) == 0) {
                        val ob = c.getOutputBuffer(idx)
                        if (ob != null) {
                            ob.position(info.offset)
                            ob.limit(info.offset + info.size)
                            val data = ByteArray(info.size)
                            ob.get(data)
                            callbacks.onFrame(data, info.presentationTimeUs)
                        }
                    }
                } catch (_: Exception) {
                } finally {
                    try { c.releaseOutputBuffer(idx, false) } catch (_: Exception) {}
                }
            }
        }
    }

    private fun stopInternal() {
        val wasRunning = running
        running = false
        try { micRecord?.stop() } catch (_: Exception) {}
        try { sysRecord?.stop() } catch (_: Exception) {}
        val self = Thread.currentThread()
        val t1 = micThread
        if (t1 != null && t1 !== self) {
            try { t1.join(700) } catch (_: Exception) {}
        }
        micThread = null
        val t2 = sysThread
        if (t2 != null && t2 !== self) {
            try { t2.join(700) } catch (_: Exception) {}
        }
        sysThread = null
        try { codec?.stop() } catch (_: Exception) {}
        val t3 = outThread
        if (t3 != null && t3 !== self) {
            try { t3.join(700) } catch (_: Exception) {}
        }
        outThread = null
        try { micRecord?.release() } catch (_: Exception) {}
        micRecord = null
        try { sysRecord?.release() } catch (_: Exception) {}
        sysRecord = null
        try { codec?.release() } catch (_: Exception) {}
        codec = null
        try { virtualDisplay?.release() } catch (_: Exception) {}
        virtualDisplay = null
        try { imageReader?.close() } catch (_: Exception) {}
        imageReader = null
        val cb = projectionCallback
        projectionCallback = null
        if (cb != null && projection != null) {
            try { projection.unregisterCallback(cb) } catch (_: Exception) {}
        }
        sysQueue.clear()
        if (wasRunning) Log.d(TAG, "audio stopped")
    }

    /** Останавливает захват и освобождает ресурсы (AudioRecord, MediaCodec, VirtualDisplay). */
    fun stop() {
        stopInternal()
    }
}
