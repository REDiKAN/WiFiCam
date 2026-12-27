package com.wificam

import android.content.Context
import android.graphics.Rect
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
import android.util.Log
import android.util.Range
import android.util.Size
import android.view.Surface
import java.io.ByteArrayOutputStream
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.math.abs
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * Захват камеры (Camera2) → Surface кодека → MediaCodec H.264 (Annex-B).
 * Все операции с камерой/кодеком выполняются на отдельном HandlerThread.
 *
 * Зум задаётся относительно основного объектива 1×: телефон сам выбирает объектив
 * (ультраширик / основной / телевик) и при необходимости добавляет цифровой кроп.
 */
class CameraEncoder(private val context: Context, private val callbacks: Callbacks) {

    interface Callbacks {
        fun onConfig(data: ByteArray) // SPS+PPS, Annex-B
        fun onFrame(data: ByteArray, ptsUs: Long, keyframe: Boolean)

        /** Пайплайн запущен; zoom — текущий итоговый зум, zoomMin/zoomMax — доступный диапазон. */
        fun onStarted(
            camera: String, width: Int, height: Int, rotation: Int,
            zoom: Double, zoomMin: Double, zoomMax: Double
        )

        /** Зум изменён без перезапуска камеры (цифровой кроп на том же объективе). */
        fun onZoomChanged(zoom: Double, zoomMin: Double, zoomMax: Double)

        /** Начинается перезапуск пайплайна на другом объективе (смена камеры для ПК). */
        fun onRestarting(zoom: Double, zoomMin: Double, zoomMax: Double)

        fun onError(message: String)
    }

    private companion object {
        const val TAG = "WiFiCamCamera"
        const val MAX_ZOOM = 8.0 // разумный потолок итогового зума
        const val ULTRA_WIDE_FACTOR = 0.7 // объектив с фактором ≤ 0.7 считается ультрашириком (0.5×)
        const val ULTRA_WIDE_ZOOM = 0.5
        const val TELE_SELECT_MARGIN = 1.05 // запас при выборе объектива под зум
    }

    /** Объектив (физическая камера) текущей стороны. factor = focalLength / focalLength основного. */
    private data class Lens(
        val id: String,
        val factor: Double,
        val maxDigital: Double,
        val activeArray: Rect?,
        val isPrimary: Boolean,
        val physicalOnly: Boolean
    )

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

    // Зум и объективы (тоже только handler-поток).
    private var requestBuilder: CaptureRequest.Builder? = null
    private var lenses: List<Lens> = emptyList()
    private val failedLenses = HashSet<String>() // объективы, которые не удалось открыть
    private var activeLens: Lens? = null
    private var activeDigitalZoom = 1.0
    private var zoomValue = 1.0
    private var zoomMinValue = 1.0
    private var zoomMaxValue = MAX_ZOOM

    // Параметры текущего запуска — нужны для перезапуска на другом объективе.
    private var reqCamera = "front"
    private var reqWidth = 1920
    private var reqHeight = 1080
    private var reqFps = 30
    private var reqBitrate = 6_000_000
    private var reqDegrees = 0

    @Volatile
    private var outputRunning = false

    fun start(
        camera: String, reqWidth: Int, reqHeight: Int, fps: Int, bitrate: Int, displayRotationDegrees: Int,
        zoom: Double = 1.0
    ) {
        handler.post { startInternal(camera, reqWidth, reqHeight, fps, bitrate, displayRotationDegrees, zoom, null) }
    }

    /**
     * Устанавливает итоговый зум относительно основного объектива (0.5 — ультраширик,
     * 2/3 — телевик или цифровой кроп). Если нужен другой объектив — перезапускает пайплайн.
     */
    fun setZoom(zoom: Double) {
        if (zoom.isNaN() || zoom.isInfinite()) return
        handler.post { setZoomInternal(zoom) }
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

        try { session?.close() } catch (_: Exception) {}
        session = null
        requestBuilder = null
        activeLens = null
        activeDigitalZoom = 1.0
        try { cameraDevice?.close() } catch (_: Exception) {}
        cameraDevice = null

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

    // ------------------------------------------------------------------ объективы

    private fun focalOf(ch: CameraCharacteristics): Float? {
        val list = try {
            ch.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)
        } catch (_: Exception) {
            null
        }
        return list?.firstOrNull()?.takeIf { it.isFinite() && it > 0f }
    }

    /**
     * Объективы для стороны камеры (front/back): сначала id из cameraIdList, затем (API 28+)
     * физические камеры логической камеры из getPhysicalCameraIds(). Если физический id
     * открыть не удастся, handleLensOpenFailure() вернётся к основному объективу.
     */
    private fun resolveLenses(camera: String): List<Lens> {
        val wantFront = camera != "back"
        val wantFacing =
            if (wantFront) CameraCharacteristics.LENS_FACING_FRONT else CameraCharacteristics.LENS_FACING_BACK
        val ids = try { manager.cameraIdList.toList() } catch (_: Exception) { emptyList() }
        if (ids.isEmpty()) return emptyList()

        val charCache = HashMap<String, CameraCharacteristics>()
        fun chars(id: String): CameraCharacteristics? {
            charCache[id]?.let { return it }
            return try {
                manager.getCameraCharacteristics(id).also { charCache[id] = it }
            } catch (_: Exception) {
                null
            }
        }

        // Основной — первый id для этой стороны в cameraIdList.
        var primaryId: String? = null
        for (id in ids) {
            if (chars(id)?.get(CameraCharacteristics.LENS_FACING) == wantFacing) {
                primaryId = id
                break
            }
        }
        if (primaryId == null) {
            // запасной вариант — любая камера
            for (id in ids) {
                val f = chars(id)?.get(CameraCharacteristics.LENS_FACING)
                if (f == CameraCharacteristics.LENS_FACING_FRONT ||
                    f == CameraCharacteristics.LENS_FACING_BACK
                ) {
                    primaryId = id
                    break
                }
            }
        }
        val pid = primaryId ?: return emptyList()
        val primaryChars = chars(pid) ?: return emptyList()
        val primaryFacing = primaryChars.get(CameraCharacteristics.LENS_FACING)
        val baseFocal = focalOf(primaryChars) ?: return emptyList()

        val out = ArrayList<Lens>()
        val seen = HashSet<String>()
        fun add(id: String, physicalOnly: Boolean) {
            if (id in failedLenses || !seen.add(id)) return
            val ch = chars(id) ?: return
            val facing = ch.get(CameraCharacteristics.LENS_FACING)
            if (facing != null && facing != primaryFacing) return
            val focal = focalOf(ch) ?: return
            val factor = focal.toDouble() / baseFocal.toDouble()
            if (!factor.isFinite() || factor <= 0.0) return
            val arr = try { ch.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE) } catch (_: Exception) { null }
            val rawMax = try {
                ch.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM)?.toDouble() ?: 1.0
            } catch (_: Exception) {
                1.0
            }
            // без активного массива цифровой кроп не применить
            val maxDigital =
                if (arr != null && arr.width() >= 2 && arr.height() >= 2) rawMax.coerceAtLeast(1.0) else 1.0
            out.add(
                Lens(
                    id = id,
                    factor = factor,
                    maxDigital = maxDigital,
                    activeArray = arr,
                    isPrimary = id == pid,
                    physicalOnly = physicalOnly
                )
            )
        }

        for (id in ids) {
            val ch = chars(id) ?: continue
            if (ch.get(CameraCharacteristics.LENS_FACING) != wantFacing) continue
            add(id, false)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                val physical = try {
                    ch.physicalCameraIds
                } catch (_: Exception) {
                    emptySet()
                }
                for (p in physical) {
                    if (!ids.contains(p)) add(p, true)
                }
            }
        }
        if (out.none { it.id == pid }) add(pid, false) // страховка: основной объектив всегда в списке
        // по возрастанию фактора; при равном факторе основной — первым
        return out.sortedWith(compareBy<Lens> { it.factor }.thenBy { if (it.isPrimary) 0 else 1 })
    }

    /** Номинальный зум объектива для нижней границы: ультраширик — 0.5×, остальные — свой фактор. */
    private fun nominalZoom(factor: Double): Double =
        if (factor <= ULTRA_WIDE_FACTOR) ULTRA_WIDE_ZOOM else factor

    /**
     * Выбирает объектив под итоговый зум z: среди объективов с factor ≤ z·1.05 берём
     * объектив с наибольшим factor (по возможности тот, которому хватает цифрового диапазона);
     * если таких нет — самый широкий.
     */
    private fun lensForZoom(z: Double): Lens? {
        val list = lenses.filter { it.id !in failedLenses }
        if (list.isEmpty()) return null
        val eligible = list.filter { it.factor <= z * TELE_SELECT_MARGIN }
        if (eligible.isEmpty()) return list.minByOrNull { it.factor }
        val fits = eligible.filter {
            (it.factor <= ULTRA_WIDE_FACTOR && z <= ULTRA_WIDE_ZOOM + 1e-6) || z / it.factor <= it.maxDigital + 1e-6
        }
        return (if (fits.isNotEmpty()) fits else eligible).maxByOrNull { it.factor }
    }

    /**
     * Цифровой зум для объектива под итоговый зум z: clamp(z / factor, 1.0, maxDigital).
     * Ультраширик на пресете 0.5× показываем целиком (без лишнего кропа).
     */
    private fun digitalFor(lens: Lens, z: Double): Double {
        if (lens.factor <= ULTRA_WIDE_FACTOR && z <= ULTRA_WIDE_ZOOM + 1e-6) return 1.0
        return (z / lens.factor).coerceIn(1.0, lens.maxDigital)
    }

    /** Центральный кроп активного массива: размер = activeArray / digital (стороны чётные). */
    private fun buildCropRegion(lens: Lens, digital: Double): Rect? {
        val arr = lens.activeArray ?: return null
        if (arr.width() < 2 || arr.height() < 2) return null
        val d = digital.coerceAtLeast(1.0)
        if (d <= 1.0001) return Rect(arr)
        var cw = (arr.width() / d).roundToInt().coerceIn(2, arr.width())
        var ch = (arr.height() / d).roundToInt().coerceIn(2, arr.height())
        cw -= cw and 1
        ch -= ch and 1
        if (cw < 2) cw = 2
        if (ch < 2) ch = 2
        val left = arr.left + (arr.width() - cw) / 2
        val top = arr.top + (arr.height() - ch) / 2
        return Rect(left, top, left + cw, top + ch)
    }

    private fun setZoomInternal(z: Double) {
        if (z.isNaN() || z.isInfinite() || lenses.isEmpty()) return
        val clamped = z.coerceIn(zoomMinValue, zoomMaxValue)
        val target = lensForZoom(clamped) ?: return
        val current = activeLens
        val sess = session
        val b = requestBuilder
        if (current == null || sess == null || b == null) {
            // пайплайн ещё запускается — зум применится в onSessionConfigured/onStarted
            zoomValue = clamped
            return
        }
        if (target.id != current.id) {
            // нужен другой объектив — перезапускаем пайплайн, сохранив выбранный зум
            zoomValue = clamped
            restartOnLens(target)
            return
        }
        // тот же объектив — обновляем цифровой кроп
        val digital = digitalFor(current, clamped)
        if (abs(digital - activeDigitalZoom) < 1e-4) {
            zoomValue = clamped
            callbacks.onZoomChanged(zoomValue, zoomMinValue, zoomMaxValue)
            return
        }
        try {
            val crop = buildCropRegion(current, digital) ?: return
            b.set(CaptureRequest.SCALER_CROP_REGION, crop)
            sess.setRepeatingRequest(b.build(), null, handler)
            activeDigitalZoom = digital
            zoomValue = clamped
            callbacks.onZoomChanged(zoomValue, zoomMinValue, zoomMaxValue)
        } catch (e: Exception) {
            // не роняем поток: оставляем прежний зум
            Log.w(TAG, "set_zoom: не удалось применить кроп: ${e.message}")
        }
    }

    /** Перезапуск пайплайна на указанном объективе (STATUS starting → новый CONFIG → streaming). */
    private fun restartOnLens(lens: Lens) {
        callbacks.onRestarting(zoomValue, zoomMinValue, zoomMaxValue)
        startInternal(reqCamera, reqWidth, reqHeight, reqFps, reqBitrate, reqDegrees, zoomValue, lens.id)
    }

    /** Объектив не открылся: запоминаем его и пробуем другой (обычно основной) с тем же зумом. */
    private fun handleLensOpenFailure(gen: Int, lens: Lens, reason: String?) {
        if (gen != generation) return
        Log.w(TAG, "Не удалось открыть объектив ${lens.id}: $reason")
        failedLenses.add(lens.id)
        if (lens.isPrimary) {
            callbacks.onError("Ошибка запуска камеры: ${reason ?: "неизвестная ошибка"}")
            return
        }
        val fallback = lensForZoom(zoomValue)
        if (fallback == null || fallback.id == lens.id) {
            callbacks.onError("Ошибка запуска камеры: ${reason ?: "неизвестная ошибка"}")
            return
        }
        startInternal(reqCamera, reqWidth, reqHeight, reqFps, reqBitrate, reqDegrees, zoomValue, fallback.id)
    }

    // ------------------------------------------------------------------ запуск камеры

    private fun startInternal(
        camera: String, reqWidth: Int, reqHeight: Int, fps: Int, bitrate: Int, displayDegrees: Int,
        zoom: Double, forcedLensId: String?
    ) {
        stopInternal()
        val gen = ++generation
        try {
            this.reqCamera = camera
            this.reqWidth = reqWidth
            this.reqHeight = reqHeight
            this.reqFps = fps
            this.reqBitrate = bitrate
            this.reqDegrees = displayDegrees

            val wantFront = camera != "back"

            val list = resolveLenses(camera)
            if (list.isEmpty()) {
                callbacks.onError("Камера не найдена")
                return
            }
            lenses = list
            zoomMinValue = list.minOf { nominalZoom(it.factor) }
            zoomMaxValue = maxOf(
                zoomMinValue,
                min(MAX_ZOOM, list.maxOf { it.factor * min(it.maxDigital, MAX_ZOOM) })
            )
            zoomValue = zoom.coerceIn(zoomMinValue, zoomMaxValue)

            val lens = (if (forcedLensId != null) list.firstOrNull { it.id == forcedLensId } else null)
                ?: lensForZoom(zoomValue)
            if (lens == null) {
                callbacks.onError("Камера не найдена")
                return
            }
            val id = lens.id

            val ch = try { manager.getCameraCharacteristics(id) } catch (_: Exception) { null }
            if (ch == null) {
                handleLensOpenFailure(gen, lens, "нет доступа к параметрам камеры")
                return
            }
            val sensorOrientation = ch.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 0
            val facing = ch.get(CameraCharacteristics.LENS_FACING)
            val isFront = if (facing == null) wantFront else facing == CameraCharacteristics.LENS_FACING_FRONT
            val actualCamera = if (isFront) "front" else "back"
            val raw = if (isFront) sensorOrientation + displayDegrees else sensorOrientation - displayDegrees
            val rotation = if (((raw % 360) + 360) % 360 == 180) 180 else 0

            val map = ch.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            if (map == null) {
                callbacks.onError("Камера не поддерживается")
                return
            }
            val sizes = try {
                map.getOutputSizes(SurfaceTexture::class.java)?.toList().orEmpty()
            } catch (_: Exception) {
                emptyList()
            }
            val chosen = chooseSize(sizes, reqWidth, reqHeight)
            if (chosen == null) {
                callbacks.onError("Не найден подходящий размер кадра")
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

            try {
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
                            requestBuilder = req // сохраняем, чтобы менять SCALER_CROP_REGION при зуме

                            @Suppress("DEPRECATION")
                            cam.createCaptureSession(listOf(s), object : CameraCaptureSession.StateCallback() {
                                override fun onConfigured(sess: CameraCaptureSession) {
                                    if (gen != generation) {
                                        sess.close()
                                        return
                                    }
                                    onSessionConfigured(gen, sess, lens, c, w, h, actualCamera, rotation)
                                }

                                override fun onConfigureFailed(sess: CameraCaptureSession) {
                                    if (gen == generation) callbacks.onError("Не удалось настроить сессию камеры")
                                }
                            }, handler)
                        } catch (e: Exception) {
                            if (gen == generation) callbacks.onError("Ошибка камеры: ${e.message}")
                        }
                    }

                    override fun onDisconnected(cam: CameraDevice) {
                        cam.close()
                        if (gen == generation) callbacks.onError("Камера отключена")
                    }

                    override fun onError(cam: CameraDevice, error: Int) {
                        cam.close()
                        if (gen != generation) return
                        if (cameraDevice == null && !lens.isPrimary) {
                            // объектив не открылся — пробуем основной
                            handleLensOpenFailure(gen, lens, "ошибка камеры ($error)")
                        } else {
                            callbacks.onError("Ошибка камеры ($error)")
                        }
                    }
                }, handler)
            } catch (e: Exception) {
                if (gen == generation) handleLensOpenFailure(gen, lens, e.message)
            }
        } catch (e: Exception) {
            if (gen == generation) callbacks.onError("Ошибка запуска камеры: ${e.message}")
        }
    }

    private fun onSessionConfigured(
        gen: Int, sess: CameraCaptureSession, lens: Lens, c: MediaCodec, w: Int, h: Int,
        actualCamera: String, rotation: Int
    ) {
        // пока камера запускалась, зум мог измениться и потребовать другой объектив
        val best = lensForZoom(zoomValue)
        if (best != null && best.id != lens.id) {
            try { sess.close() } catch (_: Exception) {}
            restartOnLens(best)
            return
        }
        val b = requestBuilder
        if (b == null) {
            try { sess.close() } catch (_: Exception) {}
            return
        }
        val digital = digitalFor(lens, zoomValue)
        try {
            val crop = buildCropRegion(lens, digital)
            if (crop != null) b.set(CaptureRequest.SCALER_CROP_REGION, crop)
            c.start()
            outputRunning = true
            val t = Thread({ outputLoop(gen, c) }, "WiFiCamEncoderOut").apply {
                isDaemon = true
                start()
            }
            outputThread = t
            sess.setRepeatingRequest(b.build(), null, handler)
            session = sess
            activeLens = lens
            activeDigitalZoom = digital
            callbacks.onStarted(actualCamera, w, h, rotation, zoomValue, zoomMinValue, zoomMaxValue)
        } catch (e: Exception) {
            if (gen == generation) callbacks.onError("Не удалось запустить кодировщик: ${e.message}")
        }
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
        val targetArea = reqW.toLong() * reqH.toLong()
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
