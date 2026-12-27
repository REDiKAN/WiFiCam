package com.wificam

import android.content.Context
import android.graphics.Rect
import android.graphics.SurfaceTexture
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CameraMetadata
import android.hardware.camera2.CaptureFailure
import android.hardware.camera2.CaptureRequest
import android.hardware.camera2.TotalCaptureResult
import android.hardware.camera2.params.MeteringRectangle
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.Bundle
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
import kotlin.math.roundToLong

/** Возможности и текущее состояние фокуса/экспозиции камеры (передаётся в STATUS). */
data class CameraControls(
    val focusSupported: Boolean = false,
    val exposure: Double = 0.0,
    val exposureMin: Double = 0.0,
    val exposureMax: Double = 0.0,
    val exposureStep: Double = 0.0
)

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
            camera: String, width: Int, height: Int, rotation: Int, controls: CameraControls,
            zoom: Double, zoomMin: Double, zoomMax: Double
        )

        /** Фокус/экспозиция изменены без перезапуска камеры. */
        fun onControlsChanged(camera: String, width: Int, height: Int, rotation: Int, controls: CameraControls)

        /** Зум изменён без перезапуска камеры (цифровой кроп на том же объективе). */
        fun onZoomChanged(zoom: Double, zoomMin: Double, zoomMax: Double)

        /** Начинается перезапуск пайплайна на другом объективе (смена камеры для ПК). */
        fun onRestarting(zoom: Double, zoomMin: Double, zoomMax: Double)

        fun onError(message: String)

        /** Фактическое состояние фонаря: доступен ли он текущей камере и горит ли сейчас. */
        fun onTorchState(available: Boolean, on: Boolean)
    }

    private companion object {
        const val TAG = "WiFiCamCamera"
        const val MAX_ZOOM = 8.0 // разумный потолок итогового зума
        const val ULTRA_WIDE_FACTOR = 0.7 // объектив с фактором ≤ 0.7 считается ультрашириком (0.5×)
        const val ULTRA_WIDE_ZOOM = 0.5
        const val TELE_SELECT_MARGIN = 1.05 // запас при выборе объектива под зум
        const val FOCUS_TRIGGER_TIMEOUT_MS = 1500L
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

    // Все поля ниже используются только на handler-потоке (кроме outputRunning).
    private var generation = 0
    private var cameraDevice: CameraDevice? = null
    private var session: CameraCaptureSession? = null
    private var codec: MediaCodec? = null
    private var surface: Surface? = null
    private var outputThread: Thread? = null

    // Builder повторяющегося запроса: общий для зума (SCALER_CROP_REGION), фонаря (FLASH_MODE)
    // и фокуса/экспозиции (AF/AE regions, AF mode/trigger, AE compensation).
    private var requestBuilder: CaptureRequest.Builder? = null

    // --- Зум и объективы ---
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
    private var reqCodec = "h264" // "h264" | "hevc" (при отсутствии HEVC-кодировщика — откат на H.264)

    // --- Фокус/экспозиция ---
    private var activeArray: Rect? = null
    private var currentCamera = ""
    private var currentWidth = 0
    private var currentHeight = 0
    private var currentRotation = 0
    private var focusSupported = false
    private var repeatAfMode: Int? = null
    private var triggerAfMode: Int? = null
    private var exposureSupported = false
    private var exposureStepEv = 0.0
    private var exposureMinSteps = 0
    private var exposureMaxSteps = 0
    private var focusTriggerToken = 0
    private var controls = CameraControls()

    // --- Фонарик ---
    private var torchCameraId: String? = null
    private var torchAvailable = false
    private var torchOn = false
    private var torchRequested = false

    @Volatile
    private var outputRunning = false

    fun start(
        camera: String, reqWidth: Int, reqHeight: Int, fps: Int, bitrate: Int, displayRotationDegrees: Int,
        zoom: Double = 1.0, codec: String = "h264"
    ) {
        handler.post { startInternal(camera, reqWidth, reqHeight, fps, bitrate, displayRotationDegrees, zoom, null, codec) }
    }

    /** Меняет целевой битрейт кодировщика на лету (адаптивный битрейт). */
    fun setBitrate(bitrate: Int) {
        if (bitrate <= 0) return
        handler.post {
            try {
                val c = codec ?: return@post
                val params = Bundle()
                params.putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, bitrate)
                params.putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
                c.setParameters(params)
            } catch (_: Exception) {
                // некоторые кодировщики не поддерживают смену битрейта на лету — игнорируем
            }
        }
    }

    /**
     * Устанавливает итоговый зум относительно основного объектива (0.5 — ультраширик,
     * 2/3 — телевик или цифровой кроп). Если нужен другой объектив — перезапускает пайплайн.
     */
    fun setZoom(zoom: Double) {
        if (zoom.isNaN() || zoom.isInfinite()) return
        handler.post { setZoomInternal(zoom) }
    }

    /** Тап-фокус/замер экспозиции: x,y — нормированные (0..1) координаты сырого кадра. */
    fun focusAt(x: Double, y: Double) {
        handler.post {
            try {
                focusAtInternal(x, y)
            } catch (_: Exception) {
                // не роняем поток камеры из-за ошибок фокуса
            }
        }
    }

    /** Сброс области фокуса/замера на весь кадр (авто-режим). */
    fun resetFocus() {
        handler.post {
            try {
                resetFocusInternal()
            } catch (_: Exception) {}
        }
    }

    /** Компенсация экспозиции в EV. */
    fun setExposure(ev: Double) {
        handler.post {
            try {
                setExposureInternal(ev)
            } catch (_: Exception) {}
        }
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
        focusTriggerToken++
        outputRunning = false

        // Фонарь гасим при остановке/переключении камеры
        val torchId = if (torchOn) torchCameraId else null
        resetTorch()

        // Сбрасываем фокус/экспозицию и зум к значениям по умолчанию (смена камеры/перезапуск пайплайна).
        requestBuilder = null
        activeArray = null
        currentCamera = ""
        currentWidth = 0
        currentHeight = 0
        currentRotation = 0
        focusSupported = false
        repeatAfMode = null
        triggerAfMode = null
        exposureSupported = false
        exposureStepEv = 0.0
        exposureMinSteps = 0
        exposureMaxSteps = 0
        controls = CameraControls()
        activeLens = null
        activeDigitalZoom = 1.0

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
        startInternal(reqCamera, reqWidth, reqHeight, reqFps, reqBitrate, reqDegrees, zoomValue, lens.id, reqCodec)
    }

    /** Объектив не открылся: запоминаем его и пробуем другой (обычно основной) с тем же зумом. */
    private fun handleLensOpenFailure(gen: Int, lens: Lens, reason: String?) {
        if (gen != generation) return
        Log.w(TAG, "Не удалось открыть объектив ${lens.id}: $reason")
        failedLenses.add(lens.id)
        if (lens.isPrimary) {
            failStart("Ошибка запуска камеры: ${reason ?: "неизвестная ошибка"}")
            return
        }
        val fallback = lensForZoom(zoomValue)
        if (fallback == null || fallback.id == lens.id) {
            failStart("Ошибка запуска камеры: ${reason ?: "неизвестная ошибка"}")
            return
        }
        startInternal(reqCamera, reqWidth, reqHeight, reqFps, reqBitrate, reqDegrees, zoomValue, fallback.id, reqCodec)
    }

    // ------------------------------------------------------------------ запуск камеры

    private fun startInternal(
        camera: String, reqWidth: Int, reqHeight: Int, fps: Int, bitrate: Int, displayDegrees: Int,
        zoom: Double, forcedLensId: String?, codecName: String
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
            this.reqCodec = codecName

            val wantFront = camera != "back"

            val list = resolveLenses(camera)
            if (list.isEmpty()) {
                failStart("Камера не найдена")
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
                failStart("Камера не найдена")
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

            // Фонарь: только основная камера с вспышкой (характеристика может быть null).
            torchAvailable = !isFront && ch.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) == true
            torchCameraId = id
            torchRequested = false
            torchOn = false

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

            // Кодек: HEVC (H.265), если запрошен и есть 8-битный Main-кодировщик; иначе откат на H.264.
            var codecUsed = if (codecName == "hevc" && hevcEncoderAvailable()) "hevc" else "h264"
            val encoded = try {
                createEncoder(w, h, fps, bitrate, codecUsed)
            } catch (e: Exception) {
                if (codecUsed == "hevc") {
                    codecUsed = "h264"
                    createEncoder(w, h, fps, bitrate, codecUsed)
                } else {
                    throw e
                }
            }
            val (c, s) = encoded
            if (codecUsed != codecName) Log.w(TAG, "Кодек $codecName недоступен — используется $codecUsed")
            codec = c
            surface = s

            val fpsRange = chooseFpsRange(ch, fps)
            val hasOis = ch.get(CameraCharacteristics.LENS_INFO_AVAILABLE_OPTICAL_STABILIZATION)
                ?.contains(CameraMetadata.LENS_OPTICAL_STABILIZATION_MODE_ON) == true

            // --- Возможности фокуса и экспозиции ---
            activeArray = ch.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)
            val afList = try {
                ch.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES)?.toList() ?: emptyList()
            } catch (_: Exception) {
                emptyList()
            }
            // AF поддерживается, если доступен хоть какой-то режим кроме OFF.
            focusSupported = afList.any { it != CameraMetadata.CONTROL_AF_MODE_OFF }
            // Основной режим repeating-запроса — CONTINUOUS_VIDEO (с запасными вариантами).
            repeatAfMode = when {
                afList.contains(CameraMetadata.CONTROL_AF_MODE_CONTINUOUS_VIDEO) ->
                    CameraMetadata.CONTROL_AF_MODE_CONTINUOUS_VIDEO
                afList.contains(CameraMetadata.CONTROL_AF_MODE_CONTINUOUS_PICTURE) ->
                    CameraMetadata.CONTROL_AF_MODE_CONTINUOUS_PICTURE
                afList.contains(CameraMetadata.CONTROL_AF_MODE_AUTO) ->
                    CameraMetadata.CONTROL_AF_MODE_AUTO
                afList.contains(CameraMetadata.CONTROL_AF_MODE_MACRO) ->
                    CameraMetadata.CONTROL_AF_MODE_MACRO
                afList.contains(CameraMetadata.CONTROL_AF_MODE_EDOF) ->
                    CameraMetadata.CONTROL_AF_MODE_EDOF
                else -> null
            }
            // Режим для одноразового триггера фокуса — AUTO, если поддерживается.
            triggerAfMode = when {
                afList.contains(CameraMetadata.CONTROL_AF_MODE_AUTO) -> CameraMetadata.CONTROL_AF_MODE_AUTO
                afList.contains(CameraMetadata.CONTROL_AF_MODE_MACRO) -> CameraMetadata.CONTROL_AF_MODE_MACRO
                else -> null
            }

            val aeRange = ch.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE)
            val aeStep = try {
                ch.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)?.toDouble()
            } catch (_: Exception) {
                null
            }
            if (aeRange != null && aeStep != null && aeStep > 0.0 &&
                (aeRange.lower != 0 || aeRange.upper != 0)
            ) {
                exposureSupported = true
                exposureMinSteps = aeRange.lower
                exposureMaxSteps = aeRange.upper
                exposureStepEv = aeStep
            } else {
                exposureSupported = false
                exposureMinSteps = 0
                exposureMaxSteps = 0
                exposureStepEv = 0.0
            }

            currentCamera = actualCamera
            currentWidth = w
            currentHeight = h
            currentRotation = rotation
            controls = CameraControls(
                focusSupported = focusSupported,
                exposure = 0.0,
                exposureMin = if (exposureSupported) roundEv(exposureMinSteps * exposureStepEv) else 0.0,
                exposureMax = if (exposureSupported) roundEv(exposureMaxSteps * exposureStepEv) else 0.0,
                exposureStep = if (exposureSupported) roundEv(exposureStepEv) else 0.0
            )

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
                            repeatAfMode?.let { req.set(CaptureRequest.CONTROL_AF_MODE, it) }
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
                            // сохраняем builder, чтобы менять зум/фонарь/фокус/экспозицию
                            requestBuilder = req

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
                        if (gen != generation) return
                        resetTorch()
                        callbacks.onTorchState(false, false)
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
            if (gen == generation) failStart("Ошибка запуска камеры: ${e.message}")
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
            // Если фонарь попросили до готовности сессии — сразу включаем его в запросе
            if (torchAvailable) {
                b.set(
                    CaptureRequest.FLASH_MODE,
                    if (torchRequested) CameraMetadata.FLASH_MODE_TORCH else CameraMetadata.FLASH_MODE_OFF
                )
            }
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
            torchOn = torchAvailable && torchRequested
            callbacks.onTorchState(torchAvailable, torchOn)
            callbacks.onStarted(actualCamera, w, h, rotation, controls, zoomValue, zoomMinValue, zoomMaxValue)
        } catch (e: Exception) {
            if (gen == generation) failStart("Не удалось запустить кодировщик: ${e.message}")
        }
    }

    // ------------------------------------------------------------- фонарик

    /** Ошибка запуска: фонарь считаем недоступным и выключенным, затем сообщаем об ошибке. */
    private fun failStart(message: String) {
        resetTorch()
        callbacks.onTorchState(false, false)
        callbacks.onError(message)
    }

    /** Сбрасывает состояние фонаря (выключен, недоступен) без обращения к камере. */
    private fun resetTorch() {
        torchOn = false
        torchRequested = false
        torchAvailable = false
        torchCameraId = null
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

    // ------------------------------------------------------- фокус и экспозиция

    private fun roundEv(v: Double): Double = Math.round(v * 1000.0) / 1000.0

    private fun notifyControlsChanged() {
        try {
            callbacks.onControlsChanged(currentCamera, currentWidth, currentHeight, currentRotation, controls)
        } catch (_: Exception) {}
    }

    /** Видимая область кадра в координатах активного массива сенсора. */
    private fun visibleCropRect(active: Rect): Rect {
        val crop = try {
            requestBuilder?.get(CaptureRequest.SCALER_CROP_REGION)
        } catch (_: Exception) {
            null
        }
        if (crop != null && crop.width() > 0 && crop.height() > 0) return crop

        // SCALER_CROP_REGION не задан — считаем, что кадр 16:9 получен центральным кропом активного массива.
        val aw = active.width()
        val ah = active.height()
        if (aw <= 0 || ah <= 0) return active
        val targetRatio = 16.0 / 9.0
        return if (aw.toDouble() / ah.toDouble() > targetRatio) {
            val cw = (ah * targetRatio).roundToInt().coerceIn(1, aw)
            val left = active.left + (aw - cw) / 2
            Rect(left, active.top, left + cw, active.bottom)
        } else {
            val ch = (aw / targetRatio).roundToInt().coerceIn(1, ah)
            val top = active.top + (ah - ch) / 2
            Rect(active.left, top, active.right, top + ch)
        }
    }

    /** Тап-фокус и замер экспозиции в нормированной точке сырого кадра (0..1). */
    private fun focusAtInternal(x: Double, y: Double) {
        if (!x.isFinite() || !y.isFinite()) return
        val builder = requestBuilder ?: return
        val sess = session ?: return
        val active = activeArray ?: return
        if (active.width() <= 0 || active.height() <= 0) return

        val crop = visibleCropRect(active)
        val nx = x.coerceIn(0.0, 1.0)
        val ny = y.coerceIn(0.0, 1.0)
        val px = crop.left + nx * crop.width()
        val py = crop.top + ny * crop.height()

        // Область замера — 10% видимой области, не выходя за пределы активного массива.
        val mw = (crop.width() * 0.10).roundToInt().coerceIn(1, active.width())
        val mh = (crop.height() * 0.10).roundToInt().coerceIn(1, active.height())
        val left = (px - mw / 2.0).roundToInt().coerceIn(active.left, active.right - mw)
        val top = (py - mh / 2.0).roundToInt().coerceIn(active.top, active.bottom - mh)
        val rect = MeteringRectangle(Rect(left, top, left + mw, top + mh), 1000)

        builder.set(CaptureRequest.CONTROL_AE_REGIONS, arrayOf(rect))
        val repeatMode = repeatAfMode
        if (!focusSupported || repeatMode == null) {
            // AF не поддерживается — обновляем только зону замера экспозиции.
            builder.set(CaptureRequest.CONTROL_AF_REGIONS, emptyArray<MeteringRectangle>())
            sess.setRepeatingRequest(builder.build(), null, handler)
            notifyControlsChanged()
            return
        }

        builder.set(CaptureRequest.CONTROL_AF_REGIONS, arrayOf(rect))
        builder.set(CaptureRequest.CONTROL_AF_MODE, repeatMode)
        builder.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_IDLE)
        // Сначала обновляем repeating-запрос (CONTINUOUS_VIDEO + новые регионы).
        sess.setRepeatingRequest(builder.build(), null, handler)

        val triggerMode = triggerAfMode
        if (triggerMode != null) {
            // Одноразовый триггер автофокуса с AF_MODE_AUTO (если поддерживается).
            builder.set(CaptureRequest.CONTROL_AF_MODE, triggerMode)
            builder.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_START)
            val triggerRequest = builder.build()
            // Возвращаем builder в состояние repeating-запроса.
            builder.set(CaptureRequest.CONTROL_AF_MODE, repeatMode)
            builder.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_IDLE)

            val gen = generation
            val token = ++focusTriggerToken
            sess.capture(triggerRequest, object : CameraCaptureSession.CaptureCallback() {
                override fun onCaptureCompleted(
                    s: CameraCaptureSession, request: CaptureRequest, result: TotalCaptureResult
                ) {
                    finishFocusTrigger(gen, token)
                }

                override fun onCaptureFailed(
                    s: CameraCaptureSession, request: CaptureRequest, failure: CaptureFailure
                ) {
                    finishFocusTrigger(gen, token)
                }
            }, handler)
            // Страховка: если колбэк не придёт, через 1,5 с вернём continuous-режим.
            handler.postDelayed({ finishFocusTrigger(gen, token) }, FOCUS_TRIGGER_TIMEOUT_MS)
        }

        notifyControlsChanged()
    }

    /** Завершение одноразового триггера AF: отмена и возврат repeating в CONTINUOUS_VIDEO. */
    private fun finishFocusTrigger(gen: Int, token: Int) {
        if (gen != generation || token != focusTriggerToken) return
        focusTriggerToken = token + 1 // выполняем ровно один раз (колбэк или таймаут)
        try {
            val builder = requestBuilder ?: return
            val sess = session ?: return
            val repeatMode = repeatAfMode ?: return
            builder.set(CaptureRequest.CONTROL_AF_MODE, repeatMode)
            builder.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_CANCEL)
            sess.capture(builder.build(), null, handler)
            builder.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_IDLE)
            sess.setRepeatingRequest(builder.build(), null, handler)
        } catch (_: Exception) {}
    }

    /** Сброс области фокуса/замера на весь активный массив (авто-режим). */
    private fun resetFocusInternal() {
        val builder = requestBuilder ?: return
        val sess = session ?: return
        val active = activeArray ?: return
        if (active.width() <= 0 || active.height() <= 0) return

        focusTriggerToken++
        val full = arrayOf(MeteringRectangle(Rect(active), 1000))
        builder.set(CaptureRequest.CONTROL_AE_REGIONS, full)
        val repeatMode = repeatAfMode
        if (focusSupported && repeatMode != null) {
            builder.set(CaptureRequest.CONTROL_AF_REGIONS, full)
            builder.set(CaptureRequest.CONTROL_AF_MODE, repeatMode)
            // Отменяем возможный незавершённый тап-фокус.
            builder.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_CANCEL)
            sess.capture(builder.build(), null, handler)
            builder.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_IDLE)
        }
        sess.setRepeatingRequest(builder.build(), null, handler)
        notifyControlsChanged()
    }

    /** Компенсация экспозиции: перевод EV в шаги, clamp и запись в repeating-запрос. */
    private fun setExposureInternal(ev: Double) {
        if (!ev.isFinite()) return
        if (!exposureSupported || exposureStepEv <= 0.0) return
        val builder = requestBuilder ?: return
        val sess = session ?: return

        val steps = (ev / exposureStepEv).roundToLong()
            .coerceIn(exposureMinSteps.toLong(), exposureMaxSteps.toLong())
            .toInt()
        builder.set(CaptureRequest.CONTROL_AE_EXPOSURE_COMPENSATION, steps)
        sess.setRepeatingRequest(builder.build(), null, handler)

        controls = controls.copy(exposure = roundEv(steps * exposureStepEv))
        notifyControlsChanged()
    }

    // ------------------------------------------------------- кодировщик и вывод

    /** Есть ли аппаратный 8-битный HEVC (Main) кодировщик. Main10 на ПК не декодируется — не используем. */
    private fun hevcEncoderAvailable(): Boolean {
        return try {
            val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
            for (info in list.codecInfos) {
                if (!info.isEncoder) continue
                if (!info.supportedTypes.any { it.equals(MediaFormat.MIMETYPE_VIDEO_HEVC, ignoreCase = true) }) continue
                val caps = try {
                    info.getCapabilitiesForType(MediaFormat.MIMETYPE_VIDEO_HEVC)
                } catch (_: Exception) {
                    continue
                }
                if (caps.profileLevels.any { it.profile == MediaCodecInfo.CodecProfileLevel.HEVCProfileMain }) return true
            }
            false
        } catch (_: Exception) {
            false
        }
    }

    /** Создаёт H.264/HEVC-кодировщик с входным Surface; при отказе из-за KEY_LOW_LATENCY пробует без него. */
    private fun createEncoder(
        width: Int, height: Int, fps: Int, bitrate: Int, codecKind: String
    ): Pair<MediaCodec, Surface> {
        val mime = if (codecKind == "hevc") MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        var lowLatency = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
        var lastError: Exception? = null
        for (attempt in 0..1) {
            val format = MediaFormat.createVideoFormat(mime, width, height).apply {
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
            val c = MediaCodec.createEncoderByType(mime)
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
        throw IllegalStateException(lastError?.message ?: "кодировщик $codecKind недоступен")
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
        val target = fps.coerceIn(15, 60)
        ranges.firstOrNull { it.lower == target && it.upper == target }?.let { return it }
        ranges.filter { it.upper == target }.maxByOrNull { it.lower }?.let { return it }
        // Если ровно 60 к/с нет — берём ближайший диапазон с верхней границей не выше целевой (обычно 30).
        ranges.filter { it.upper <= target }.maxByOrNull { it.upper }?.let { return it }
        return ranges.minByOrNull { abs(it.upper - target) }
    }
}
