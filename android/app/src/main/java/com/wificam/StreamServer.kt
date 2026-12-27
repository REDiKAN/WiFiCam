package com.wificam

import android.content.Context
import android.os.Build
import android.os.Handler
import android.provider.Settings
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketException
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.concurrent.thread

data class UiState(
    val connected: Boolean = false,
    val pcName: String? = null,
    val camera: String = "front",
    val width: Int = 0,
    val height: Int = 0,
    val streaming: Boolean = false,
    val message: String? = null,
    val permissionDenied: Boolean = false
)

/**
 * Сетевая часть приложения:
 *  - UDP 45890: отвечает на запросы поиска (WIFICAM_DISCOVER_V1) оффером с именем и портом;
 *  - TCP 45891: принимает ПК, читает HELLO/команды, шлёт статусы, H.264-конфиг и видео.
 */
class StreamServer(
    private val context: Context,
    private val host: Handler,
    private val onState: (UiState) -> Unit,
    private val displayRotationDegrees: () -> Int
) {
    companion object {
        const val DISCOVERY_PORT = 45890
        const val VIDEO_PORT = 45891
        const val DISCOVER_REQUEST = "WIFICAM_DISCOVER_V1"

        private const val MSG_HELLO = 0x01
        private const val MSG_CONTROL = 0x02
        private const val MSG_STATUS = 0x03
        private const val MSG_VIDEO = 0x10
        private const val MSG_CONFIG = 0x11
    }

    private val running = AtomicBoolean(false)
    private val stateLock = Any()
    private var state = UiState()

    private var discoverySocket: DatagramSocket? = null
    private var serverSocket: ServerSocket? = null
    private var discoveryThread: Thread? = null
    private var serverThread: Thread? = null

    @Volatile
    private var activeConnection: Connection? = null

    private val deviceName: String = "${Build.MANUFACTURER} ${Build.MODEL}".trim().ifEmpty { "Android" }
    private val deviceId: String = run {
        val id = try {
            Settings.Secure.getString(context.contentResolver, Settings.Secure.ANDROID_ID)
        } catch (_: Exception) {
            null
        }
        if (id.isNullOrBlank()) "android-${Build.MODEL}" else id
    }

    fun start() {
        if (!running.compareAndSet(false, true)) return
        try {
            discoverySocket = DatagramSocket(null).apply {
                reuseAddress = true
                broadcast = true
                bind(InetSocketAddress(DISCOVERY_PORT))
            }
            serverSocket = ServerSocket().apply {
                reuseAddress = true
                bind(InetSocketAddress(VIDEO_PORT))
            }
        } catch (e: Exception) {
            running.set(false)
            updateState { it.copy(message = "Ошибка сети: ${e.message}") }
            return
        }

        updateState { UiState() }
        discoveryThread = thread(name = "WiFiCamDiscovery", isDaemon = true) { discoveryLoop() }
        serverThread = thread(name = "WiFiCamServer", isDaemon = true) { acceptLoop() }
    }

    fun stop() {
        if (!running.compareAndSet(true, false)) return
        try { discoverySocket?.close() } catch (_: Exception) {}
        try { serverSocket?.close() } catch (_: Exception) {}
        activeConnection?.shutdown()
    }

    private fun updateState(transform: (UiState) -> UiState) {
        val s = synchronized(stateLock) {
            state = transform(state)
            state
        }
        host.post { onState(s) }
    }

    private fun discoveryLoop() {
        val buf = ByteArray(1024)
        while (running.get()) {
            try {
                val sock = discoverySocket ?: break
                val pkt = DatagramPacket(buf, buf.size)
                sock.receive(pkt)
                val text = String(pkt.data, pkt.offset, pkt.length, Charsets.US_ASCII)
                if (text == DISCOVER_REQUEST) {
                    val json = JSONObject()
                        .put("proto", 1)
                        .put("type", "offer")
                        .put("id", deviceId)
                        .put("name", deviceName)
                        .put("port", VIDEO_PORT)
                        .toString()
                    val out = json.toByteArray(Charsets.UTF_8)
                    sock.send(DatagramPacket(out, out.size, pkt.address, pkt.port))
                }
            } catch (e: SocketException) {
                if (!running.get()) break
            } catch (_: Exception) {
                // игнорируем посторонние пакеты
            }
        }
    }

    private fun acceptLoop() {
        while (running.get()) {
            try {
                val ss = serverSocket ?: break
                val socket = ss.accept()
                if (activeConnection != null) {
                    try { socket.close() } catch (_: Exception) {}
                    continue
                }
                val conn = Connection(socket)
                activeConnection = conn
                try {
                    conn.run()
                } catch (_: Exception) {
                    // соединение оборвалось
                } finally {
                    activeConnection = null
                    conn.closeQuietly()
                    updateState { UiState() }
                }
            } catch (e: SocketException) {
                if (!running.get()) break
            } catch (_: Exception) {
                // продолжаем принимать
            }
        }
    }

    private inner class Connection(private val socket: Socket) {
        private val input = DataInputStream(BufferedInputStream(socket.getInputStream()))
        private val output = DataOutputStream(BufferedOutputStream(socket.getOutputStream()))
        private val writeLock = Any()

        @Volatile
        private var closed = false
        private var encoder: CameraEncoder? = null
        private var selectedCamera = "front"

        // Номер текущего пайплайна: callback'и от старого (остановленного) энкодера игнорируются
        @Volatile
        private var pipelineGeneration = 0

        // Текущее состояние трансляции для STATUS (обновляется из callback'ов CameraEncoder)
        @Volatile
        private var streamCamera = "front"

        @Volatile
        private var streamingNow = false

        @Volatile
        private var streamWidth = 0

        @Volatile
        private var streamHeight = 0

        @Volatile
        private var streamRotation = 0

        // Зум
        @Volatile
        private var zoom = 1.0

        @Volatile
        private var zoomMin = 1.0

        @Volatile
        private var zoomMax = 8.0

        // Фонарик
        @Volatile
        private var torchAvailable = false

        @Volatile
        private var torchOn = false

        // Фокус/экспозиция
        @Volatile
        private var controlsState = CameraControls()

        private var reqWidth = 1920
        private var reqHeight = 1080
        private var reqFps = 30
        private var reqBitrate = 6_000_000
        private var reqCodec = "h264"
        private val pcAddress: String = socket.inetAddress?.hostAddress ?: "ПК"

        fun run() {
            socket.tcpNoDelay = true
            socket.sendBufferSize = 1 shl 20

            val hello = readFrame() ?: return
            if (hello.first != MSG_HELLO) return
            val json = try {
                JSONObject(String(hello.second, Charsets.UTF_8))
            } catch (_: Exception) {
                return
            }

            selectedCamera = if (json.optString("camera") == "back") "back" else "front"
            reqWidth = if (json.optInt("width", 1920) == 1280) 1280 else 1920
            reqHeight = if (reqWidth == 1280) 720 else 1080
            reqFps = json.optInt("fps", 30).coerceIn(15, 60)
            reqBitrate = json.optInt("bitrate", 6_000_000).coerceIn(1_000_000, 20_000_000)
            reqCodec = if (json.optString("codec") == "hevc") "hevc" else "h264"

            updateState { UiState(connected = true, pcName = pcAddress, camera = selectedCamera, streaming = false) }
            startPipeline(resetZoom = true) // новое подключение — зум 1×

            while (!closed && running.get()) {
                val frame = readFrame() ?: break
                if (frame.first == MSG_CONTROL) {
                    try {
                        val cmd = JSONObject(String(frame.second, Charsets.UTF_8))
                        when (cmd.optString("cmd")) {
                            "set_camera" -> {
                                val cam = if (cmd.optString("camera") == "back") "back" else "front"
                                if (cam != selectedCamera) {
                                    selectedCamera = cam
                                    updateState { it.copy(camera = selectedCamera, streaming = false) }
                                    // смена стороны камеры — зум сбрасывается на 1×
                                    startPipeline(resetZoom = true)
                                }
                            }

                            "set_zoom" -> {
                                val z = cmd.optDouble("zoom", Double.NaN)
                                if (!z.isNaN() && z.isFinite()) {
                                    encoder?.setZoom(z)
                                }
                            }

                            "set_bitrate" -> {
                                val b = cmd.optInt("bitrate", 0)
                                if (b in 500_000..20_000_000) encoder?.setBitrate(b)
                            }

                            "set_torch" -> applyTorch(cmd.optBoolean("enabled", false))

                            "focus_at" -> {
                                val x = cmd.optDouble("x", Double.NaN)
                                val y = cmd.optDouble("y", Double.NaN)
                                if (x.isFinite() && y.isFinite()) encoder?.focusAt(x, y)
                            }

                            "reset_focus" -> encoder?.resetFocus()

                            "set_exposure" -> {
                                val ev = cmd.optDouble("ev", Double.NaN)
                                if (ev.isFinite()) encoder?.setExposure(ev)
                            }
                            // неизвестные команды игнорируем
                        }
                    } catch (_: Exception) {
                        // некорректная команда
                    }
                }
            }
        }

        fun shutdown() {
            closed = true
            try { socket.close() } catch (_: Exception) {}
        }

        fun closeQuietly() {
            closed = true
            stopPipeline()
            try { input.close() } catch (_: Exception) {}
            try { output.close() } catch (_: Exception) {}
            try { socket.close() } catch (_: Exception) {}
        }

        /** Отправляет STATUS streaming с текущим сохранённым состоянием (если трансляция идёт). */
        private fun sendStreamingStatus() {
            if (!streamingNow) return
            sendStatus("streaming", streamCamera, streamWidth, streamHeight, streamRotation, controls = controlsState)
        }

        private fun startPipeline(resetZoom: Boolean = false) {
            stopPipeline()
            if (closed) return

            // Новая сессия камеры всегда начинается с выключенным фонарём; фокус/экспозиция — нейтральные
            torchAvailable = false
            torchOn = false
            streamingNow = false
            streamCamera = selectedCamera
            streamWidth = 0
            streamHeight = 0
            streamRotation = 0
            controlsState = CameraControls()
            if (resetZoom) {
                zoom = 1.0
                zoomMin = 1.0
                zoomMax = 8.0
            }
            sendStatus("starting", selectedCamera, 0, 0, 0)

            val gen = ++pipelineGeneration
            val enc = CameraEncoder(context, object : CameraEncoder.Callbacks {
                override fun onConfig(data: ByteArray) {
                    if (!closed && gen == pipelineGeneration) send(MSG_CONFIG, data)
                }

                override fun onFrame(data: ByteArray, ptsUs: Long, keyframe: Boolean) {
                    if (closed || gen != pipelineGeneration) return
                    val payload = ByteArray(9 + data.size)
                    payload[0] = if (keyframe) 1 else 0
                    var v = ptsUs
                    for (i in 1..8) {
                        payload[i] = (v and 0xFF).toByte()
                        v = v ushr 8
                    }
                    System.arraycopy(data, 0, payload, 9, data.size)
                    send(MSG_VIDEO, payload)
                }

                override fun onStarted(
                    camera: String, width: Int, height: Int, rotation: Int, controls: CameraControls,
                    zoom: Double, zoomMin: Double, zoomMax: Double
                ) {
                    if (closed || gen != pipelineGeneration) return
                    streamCamera = camera
                    streamWidth = width
                    streamHeight = height
                    streamRotation = rotation
                    controlsState = controls
                    this@Connection.zoom = zoom
                    this@Connection.zoomMin = zoomMin
                    this@Connection.zoomMax = zoomMax
                    streamingNow = true
                    sendStatus("streaming", camera, width, height, rotation, controls = controls)
                    updateState {
                        it.copy(
                            camera = camera,
                            width = width,
                            height = height,
                            streaming = true,
                            message = null
                        )
                    }
                }

                override fun onControlsChanged(
                    camera: String, width: Int, height: Int, rotation: Int, controls: CameraControls
                ) {
                    if (closed || gen != pipelineGeneration) return
                    streamCamera = camera
                    streamWidth = width
                    streamHeight = height
                    streamRotation = rotation
                    controlsState = controls
                    sendStreamingStatus()
                }

                override fun onZoomChanged(zoom: Double, zoomMin: Double, zoomMax: Double) {
                    if (closed || gen != pipelineGeneration) return
                    this@Connection.zoom = zoom
                    this@Connection.zoomMin = zoomMin
                    this@Connection.zoomMax = zoomMax
                    // поток не прерывается — state остаётся streaming
                    sendStreamingStatus()
                }

                override fun onRestarting(zoom: Double, zoomMin: Double, zoomMax: Double) {
                    if (closed || gen != pipelineGeneration) return
                    this@Connection.zoom = zoom
                    this@Connection.zoomMin = zoomMin
                    this@Connection.zoomMax = zoomMax
                    // объектив меняется — старый пайплайн останавливается, фонарь гаснет
                    torchAvailable = false
                    torchOn = false
                    sendStatus("starting", selectedCamera, 0, 0, 0)
                }

                override fun onTorchState(available: Boolean, on: Boolean) {
                    if (closed || gen != pipelineGeneration) return
                    torchAvailable = available
                    torchOn = available && on
                    // Во время трансляции сразу сообщаем ПК актуальное состояние фонаря
                    sendStreamingStatus()
                }

                override fun onError(message: String) {
                    if (closed || gen != pipelineGeneration) return
                    streamingNow = false
                    torchAvailable = false
                    torchOn = false
                    controlsState = CameraControls()
                    sendStatus("error", selectedCamera, 0, 0, 0, message)
                    updateState { it.copy(streaming = false, message = message) }
                }
            })

            encoder = enc
            enc.start(selectedCamera, reqWidth, reqHeight, reqFps, reqBitrate, displayRotationDegrees(), zoom, reqCodec)
        }

        /** Обработка CONTROL set_torch: применяем только если пайплайн активен и вспышка есть. */
        private fun applyTorch(enabled: Boolean) {
            val enc = encoder
            if (enc == null || (enabled && !torchAvailable)) {
                // Фонаря нет или камера ещё не готова — он остаётся выключенным
                if (torchOn) {
                    torchOn = false
                    sendStreamingStatus()
                }
                return
            }
            enc.setTorch(enabled)
        }

        private fun stopPipeline() {
            pipelineGeneration++
            val enc = encoder
            encoder = null
            if (enc != null) {
                try { enc.stopAndWait() } catch (_: Exception) {}
                try { enc.release() } catch (_: Exception) {}
            }
        }

        private fun send(type: Int, payload: ByteArray) {
            if (closed) return
            synchronized(writeLock) {
                if (closed) return
                try {
                    output.write(type)
                    val n = payload.size
                    output.write(n and 0xFF)
                    output.write((n ushr 8) and 0xFF)
                    output.write((n ushr 16) and 0xFF)
                    output.write((n ushr 24) and 0xFF)
                    output.write(payload)
                    output.flush()
                } catch (_: Exception) {
                    closed = true
                    try { socket.close() } catch (_: Exception) {}
                }
            }
        }

        private fun sendStatus(
            state: String,
            camera: String,
            width: Int,
            height: Int,
            rotation: Int,
            error: String? = null,
            controls: CameraControls = CameraControls()
        ) {
            val json = JSONObject()
                .put("state", state)
                .put("camera", camera)
                .put("width", width)
                .put("height", height)
                .put("rotation", rotation)
                .put("zoom", round2(zoom))
                .put("zoomMin", round2(zoomMin))
                .put("zoomMax", round2(zoomMax))
                .put("torchAvailable", torchAvailable)
                .put("torch", torchOn)
                .put("focusSupported", controls.focusSupported)
                .put("exposure", controls.exposure)
                .put("exposureMin", controls.exposureMin)
                .put("exposureMax", controls.exposureMax)
                .put("exposureStep", controls.exposureStep)
            if (error != null) json.put("error", error)
            send(MSG_STATUS, json.toString().toByteArray(Charsets.UTF_8))
        }

        private fun round2(v: Double): Double = Math.round(v * 100.0) / 100.0

        private fun readFrame(): Pair<Int, ByteArray>? {
            val type = try { input.read() } catch (_: Exception) { -1 }
            if (type < 0) return null
            val b = ByteArray(4)
            try { input.readFully(b) } catch (_: Exception) { return null }
            val len = (b[0].toInt() and 0xFF) or
                ((b[1].toInt() and 0xFF) shl 8) or
                ((b[2].toInt() and 0xFF) shl 16) or
                ((b[3].toInt() and 0xFF) shl 24)
            if (len < 0 || len > 1_000_000) return null
            val payload = ByteArray(len)
            try { input.readFully(payload) } catch (_: Exception) { return null }
            return type to payload
        }
    }
}
