package com.wificam

import android.content.Context
import android.graphics.SurfaceTexture
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CameraMetadata
import android.hardware.camera2.CaptureRequest
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.util.Range
import android.util.Size
import android.view.Surface
import java.io.ByteArrayOutputStream
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.math.abs

/**
 * Захват камеры (Camera2) → Surface кодека → MediaCodec H.264 (Annex-B).
 * Все операции с камерой/кодеком выполняются на отдельном HandlerThread.
 */
class CameraEncoder(private val context: Context, private val callbacks: Callbacks) {

    interface Callbacks {
        fun onConfig(data: ByteArray) // SPS+PPS, Annex-B
        fun onFrame(data: ByteArray, ptsUs: Long, keyframe: Boolean)
        fun onStarted(camera: String, width: Int, height: Int, rotation: Int)
        fun onError(message: String)
        /** Фактическое состояние фонаря: доступен ли он текущей камере и горит ли сейчас. */
        fun onTorchState(available: Boolean, on: Boolean)
    }

    private val manager = context.getSystemService(Context.CAMERA_SERVICE) as CameraManager
    private val thread = HandlerThread("WiFiCamCamera").apply { start() }
    private val handler = Handler(thread.looper)

    // Эти поля используются только на handler-потоке (кроме outputRunning).
    private var generation = 0
    private var cameraDevice: CameraDevice? = null
    private var session: CameraCaptureSession? = null
    private var codec: MediaCodec? = null
    private var surface: Surface? = null
    private var outputThread: Thread? = null

    // Фонарик (только handler-поток)
    private var torchCameraId: String? = null
    private var torchAvailable = false
    private var torchOn = false
    private var torchRequested = false
    private var requestBuilder: CaptureRequest.Builder? = null

    @Volatile
    private var outputRunning = false

    fun start(
        camera: String, reqWidth: Int, reqHeight: Int, fps: Int, bitrate: Int, displayRotationDegrees: Int
    ) {
        handler.post { startInternal(camera, reqWidth, reqHeight, fps, bitrate, displayRotationDegrees) }
    }

    /** Включает/выключает фонарик; результат придёт через [Callbacks.onTorchState]. */
    fun setTorch(enabled: Boolean) {
        handler.post { setTorchInternal(enabled) }
    }

    /** Останавливает камеру и кодировщик и ждёт завершения (до 2,5 с). */
    fun stopAndWait() {
        val latch = CountDownLatch(1)
        val posted = handler.post {
            try {
                stopInternal()
            } finally {
                latch.countDown()
            }
        }
        if (posted) {
            try { latch.await(2500, TimeUnit.MILLISECONDS) } catch (_: InterruptedException) {}
        }
    }

    /** Освобождает поток камеры. Вызывать после stopAndWait(). */
    fun release() {
        try { thread.quitSafely() } catch (_: Exception) {}
    }

    private fun stopInternal() {
        generation++
        outputRunning = false

        // Фонарь гасим при остановке/переключении камеры
        val torchId = if (torchOn) torchCameraId else null
        resetTorch()

        try { session?.close() } catch (_: Exception) {}
        session = null
        try { cameraDevice?.close() } catch (_: Exception) {}
        cameraDevice = null
        if (torchId != null) {
            // Страховка: если фонарь включался через setTorchMode, закрытие камеры его не погасит
            try { manager.setTorchMode(torchId, false) } catch (_: Exception) {}
        }

        val t = outputThread
        outputThread = null
        if (t != null && t !== Thread.currentThread()) {
            try { t.join(700) } catch (_: InterruptedException) {}
        }

        val c = codec
        codec = null
        if (c != null) {
            try { c.stop() } catch (_: Exception) {}
            try { c.release() } catch (_: Exception) {}
        }
        try { surface?.release() } catch (_: Exception) {}
        surface = null
    }

    private fun startInternal(
        camera: String, reqWidth: Int, reqHeight: Int, fps: Int, bitrate: Int, displayDegrees: Int
    ) {
        stopInternal()
        val gen = ++generation
        try {
            val wantFront = camera != "back"
            val wantFacing =
                if (wantFront) CameraCharacteristics.LENS_FACING_FRONT else CameraCharacteristics.LENS_FACING_BACK

            var cameraId: String? = null
            var chosenFront: Boolean? = null
            for (id in manager.cameraIdList) {
                val ch = manager.getCameraCharacteristics(id)
                if (ch.get(CameraCharacteristics.LENS_FACING) == wantFacing) {
                    cameraId = id
                    chosenFront = wantFront
                    break
                }
            }
            if (cameraId == null) {
                // запасной вариант — любая камера
                for (id in manager.cameraIdList) {
                    val ch = manager.getCameraCharacteristics(id)
                    val f = ch.get(CameraCharacteristics.LENS_FACING)
                    if (f == CameraCharacteristics.LENS_FACING_FRONT ||
                        f == CameraCharacteristics.LENS_FACING_BACK
                    ) {
                        cameraId = id
                        chosenFront = f == CameraCharacteristics.LENS_FACING_FRONT
                        break
                    }
                }
            }
            if (cameraId == null) {
                failStart("Камера не найдена")
                return
            }
            val id = cameraId
            val isFront = chosenFront == true
            val actualCamera = if (isFront) "front" else "back"

            val ch = manager.getCameraCharacteristics(id)
            // Характеристика может отсутствовать (null) — считаем, что вспышки нет.
            // На фронтальной камере фонарь всегда недоступен.
            torchAvailable = !isFront && ch.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) == true
            torchCameraId = id
            val sensorOrientation = ch.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 0
            val raw = if (isFront) sensorOrientation + displayDegrees else sensorOrientation - displayDegrees
            val rotation = if (((raw % 360) + 360) % 360 == 180) 180 else 0

            val map = ch.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            if (map == null) {
                failStart("Камера не поддерживается")
                return
            }
            val sizes = try {
                map.getOutputSizes(SurfaceTexture::class.java)?.toList().orEmpty()
            } catch (_: Exception) {
                emptyList()
            }
            val chosen = chooseSize(sizes, reqWidth, reqHeight)
            if (chosen == null) {
                failStart("Не найден подходящий размер кадра")
                return
            }
            val w = chosen.first
            val h = chosen.second

            val (c, s) = createEncoder(w, h, fps, bitrate)
            codec = c
            surface = s

            val afModes = ch.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES)
            val fpsRange = chooseFpsRange(ch, fps)
            val hasOis = ch.get(CameraCharacteristics.LENS_INFO_AVAILABLE_OPTICAL_STABILIZATION)
                ?.contains(CameraMetadata.LENS_OPTICAL_STABILIZATION_MODE_ON) == true

            manager.openCamera(id, object : CameraDevice.StateCallback() {
                override fun onOpened(cam: CameraDevice) {
                    if (gen != generation) {
                        cam.close()
                        return
                    }
                    cameraDevice = cam
                    try {
                        val req = cam.createCaptureRequest(CameraDevice.TEMPLATE_RECORD)
                        req.addTarget(s)
                        req.set(CaptureRequest.CONTROL_MODE, CameraMetadata.CONTROL_MODE_AUTO)
                        req.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_ON)
                        req.set(CaptureRequest.CONTROL_AWB_MODE, CameraMetadata.CONTROL_AWB_MODE_AUTO)
                        if (afModes != null && afModes.contains(CameraMetadata.CONTROL_AF_MODE_CONTINUOUS_VIDEO)) {
                            req.set(CaptureRequest.CONTROL_AF_MODE, CameraMetadata.CONTROL_AF_MODE_CONTINUOUS_VIDEO)
                        }
                        req.set(
                            CaptureRequest.CONTROL_VIDEO_STABILIZATION_MODE,
                            CameraMetadata.CONTROL_VIDEO_STABILIZATION_MODE_OFF
                        )
                        if (hasOis) {
                            req.set(
                                CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE,
                                CameraMetadata.LENS_OPTICAL_STABILIZATION_MODE_OFF
                            )
                        }
                        if (fpsRange != null) req.set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, fpsRange)
                        if (torchAvailable) req.set(CaptureRequest.FLASH_MODE, CameraMetadata.FLASH_MODE_OFF)

                        @Suppress("DEPRECATION")
                        cam.createCaptureSession(listOf(s), object : CameraCaptureSession.StateCallback() {
                            override fun onConfigured(sess: CameraCaptureSession) {
                                if (gen != generation) {
                                    sess.close()
                                    return
                                }
                                session = sess
                                try {
                                    c.start()
                                    outputRunning = true
                                    val t = Thread({ outputLoop(gen, c) }, "WiFiCamEncoderOut").apply {
                                        isDaemon = true
                                        start()
                                    }
                                    outputThread = t
                                    // Если фонарь попросили до готовности сессии — сразу включаем его в запросе
                                    if (torchAvailable) {
                                        req.set(
                                            CaptureRequest.FLASH_MODE,
                                            if (torchRequested) CameraMetadata.FLASH_MODE_TORCH
                                            else CameraMetadata.FLASH_MODE_OFF
                                        )
                                    }
                                    sess.setRepeatingRequest(req.build(), null, handler)
                                    requestBuilder = req
                                    torchOn = torchAvailable && torchRequested
                                    callbacks.onTorchState(torchAvailable, torchOn)
                                    callbacks.onStarted(actualCamera, w, h, rotation)
                                } catch (e: Exception) {
                                    failStart("Не удалось запустить кодировщик: ${e.message}")
                                }
                            }

                            override fun onConfigureFailed(sess: CameraCaptureSession) {
                                if (gen == generation) failStart("Не удалось настроить сессию камеры")
                            }
                        }, handler)
                    } catch (e: Exception) {
                        if (gen == generation) failStart("Ошибка камеры: ${e.message}")
                    }
                }

                override fun onDisconnected(cam: CameraDevice) {
                    cam.close()
                    if (gen == generation) {
                        resetTorch()
                        callbacks.onTorchState(false, false)
                        callbacks.onError("Камера отключена")
                    }
                }

                override fun onError(cam: CameraDevice, error: Int) {
                    cam.close()
                    if (gen == generation) {
                        resetTorch()
                        callbacks.onTorchState(false, false)
                        callbacks.onError("Ошибка камеры ($error)")
                    }
                }
            }, handler)
        } catch (e: Exception) {
            failStart("Ошибка запуска камеры: ${e.message}")
        }
    }

    /** Ошибка запуска: фонарь считаем недоступным и выключенным, затем сообщаем об ошибке. */
    private fun failStart(message: String) {
        resetTorch()
        callbacks.onTorchState(false, false)
        callbacks.onError(message)
    }

    /** Сбрасывает состояние фонаря (выключен, недоступен) и при необходимости гасит его через CameraManager. */
    private fun resetTorch() {
        val wasOn = torchOn
        val id = torchCameraId
        requestBuilder = null
        torchOn = false
        torchRequested = false
        torchAvailable = false
        torchCameraId = null
        if (wasOn && id != null) {
            try { manager.setTorchMode(id, false) } catch (_: Exception) {}
        }
    }

    /** Применяет режим фонаря на handler-потоке и сообщает фактическое состояние. */
    private fun setTorchInternal(enabled: Boolean) {
        if (!torchAvailable || torchCameraId == null) {
            // Вспышки нет или камера уже недоступна — фонарь всегда выключен
            torchRequested = false
            torchOn = false
            callbacks.onTorchState(torchAvailable, false)
            return
        }

        // Основной путь — FLASH_MODE в repeating request
        val sess = session
        val req = requestBuilder
        if (sess != null && req != null) {
            try {
                req.set(
                    CaptureRequest.FLASH_MODE,
                    if (enabled) CameraMetadata.FLASH_MODE_TORCH else CameraMetadata.FLASH_MODE_OFF
                )
                sess.setRepeatingRequest(req.build(), null, handler)
                torchRequested = enabled
                torchOn = enabled
                callbacks.onTorchState(torchAvailable, torchOn)
                return
            } catch (_: Exception) {
                // не получилось — пробуем запасной вариант ниже
            }
        }

        // Запасной путь — CameraManager.setTorchMode (например, до готовности сессии)
        val id = torchCameraId
        try {
            if (id == null) throw IllegalStateException("нет камеры")
            manager.setTorchMode(id, enabled)
        } catch (_: Exception) {
            torchRequested = false
            torchOn = false
            callbacks.onTorchState(torchAvailable, false)
            return
        }
        torchRequested = enabled
        torchOn = enabled
        callbacks.onTorchState(torchAvailable, torchOn)
    }

    /** Создаёт H.264-кодировщик с входным Surface; при отказе из-за KEY_LOW_LATENCY пробует без него. */
    private fun createEncoder(width: Int, height: Int, fps: Int, bitrate: Int): Pair<MediaCodec, Surface> {
        var lowLatency = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
        var lastError: Exception? = null
        for (attempt in 0..1) {
            val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height).apply {
                setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
                setInteger(MediaFormat.KEY_BIT_RATE, bitrate)
                setInteger(MediaFormat.KEY_FRAME_RATE, fps)
                setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 1)
                setInteger(MediaFormat.KEY_BITRATE_MODE, MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_VBR)
                setInteger(MediaFormat.KEY_PRIORITY, 0)
            }
            if (lowLatency) {
                try {
                    format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                } catch (_: Exception) {
                    lowLatency = false
                }
            }
            val c = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
            try {
                c.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                return c to c.createInputSurface()
            } catch (e: Exception) {
                lastError = e
                try { c.release() } catch (_: Exception) {}
                if (!lowLatency) break
                lowLatency = false // повтор без KEY_LOW_LATENCY
            }
        }
        throw IllegalStateException(lastError?.message ?: "кодировщик H.264 недоступен")
    }

    private fun outputLoop(gen: Int, c: MediaCodec) {
        val info = MediaCodec.BufferInfo()
        var configSent = false
        try {
            while (outputRunning && gen == generation) {
                val idx = try {
                    c.dequeueOutputBuffer(info, 10_000)
                } catch (_: Exception) {
                    break
                }

                if (idx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    if (!configSent) {
                        val cfg = buildConfig(c.outputFormat)
                        if (cfg != null) {
                            configSent = true
                            callbacks.onConfig(cfg)
                        }
                    }
                } else if (idx >= 0) {
                    val buf = c.getOutputBuffer(idx)
                    if (buf != null && info.size > 0) {
                        val data = ByteArray(info.size)
                        buf.position(info.offset)
                        buf.get(data, 0, info.size)
                        val flags = info.flags
                        if (flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0) {
                            if (!configSent) {
                                configSent = true
                                callbacks.onConfig(data)
                            }
                        } else {
                            callbacks.onFrame(
                                data,
                                info.presentationTimeUs,
                                (flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0
                            )
                        }
                    }
                    c.releaseOutputBuffer(idx, false)
                    if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) break
                }
            }
        } catch (_: Exception) {
            // кодировщик остановлен
        }
    }

    private fun buildConfig(format: MediaFormat): ByteArray? {
        val out = ByteArrayOutputStream()
        for (key in arrayOf("csd-0", "csd-1")) {
            val bb = try { format.getByteBuffer(key) } catch (_: Exception) { null } ?: continue
            val arr = ByteArray(bb.remaining())
            bb.get(arr)
            out.write(arr)
        }
        return if (out.size() > 0) out.toByteArray() else null
    }

    private fun chooseSize(sizes: List<Size>, reqW: Int, reqH: Int): Pair<Int, Int>? {
        if (sizes.isEmpty()) return null
        sizes.firstOrNull { it.width == reqW && it.height == reqH }?.let { return it.width to it.height }
        val altW = if (reqW == 1920) 1280 else 1920
        val altH = if (altW == 1280) 720 else 1080
        sizes.firstOrNull { it.width == altW && it.height == altH }?.let { return it.width to it.height }

        val targetRatio = reqW.toDouble() / reqH.toDouble()
        val wide = sizes.filter { abs(it.width.toDouble() / it.height.toDouble() - targetRatio) < 0.02 }
        val pool = if (wide.isNotEmpty()) wide else sizes
        val targetArea = reqW.toLong() * reqH
        val best = pool.minByOrNull { abs(it.width.toLong() * it.height - targetArea) } ?: return null
        return best.width to best.height
    }

    private fun chooseFpsRange(ch: CameraCharacteristics, fps: Int): Range<Int>? {
        val ranges = try {
            ch.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)?.toList()
        } catch (_: Exception) {
            null
        } ?: return null
        val target = fps.coerceIn(15, 30)
        ranges.firstOrNull { it.lower == target && it.upper == target }?.let { return it }
        ranges.filter { it.upper == target }.maxByOrNull { it.lower }?.let { return it }
        return ranges.minByOrNull { abs(it.upper - target) }
    }
}
