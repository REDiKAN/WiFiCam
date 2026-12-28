package com.wificam

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.BatteryManager
import android.os.Build
import android.os.Handler
import android.os.PowerManager
import android.provider.Settings
import android.util.Base64
import android.util.Log
import org.json.JSONObject
import java.security.MessageDigest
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
    val paused: Boolean = false,
    val message: String? = null,
    val permissionDenied: Boolean = false
)

private data class PowerSnapshot(
    val level: Int,
    val charging: Boolean,
    val tempC: Double?,
    val thermal: String
)

/**
 * Сетевая часть приложения:
 *  - UDP 45890: отвечает на запросы поиска (WIFICAM_DISCOVER_V1) оффером с именем и портом;
 *  - TCP 45891: принимает ПК, читает HELLO/команды, шлёт статусы, видео, звук.
 */
class StreamServer(
    private val context: Context,
    private val host: Handler,
    private val onState: (UiState) -> Unit,
    private val displayRotationDegrees: () -> Int,
    private val requestProjection: (() -> Unit)? = null,
    private val passwordProvider: () -> String = { "" }
) {
    companion object {
        const val DISCOVERY_PORT = 45890
        const val VIDEO_PORT = 45891
        const val DISCOVER_REQUEST = "WIFICAM_DISCOVER_V1"

        private const val MSG_HELLO = 0x01
        private const val MSG_CONTROL = 0x02
        private const val MSG_STATUS = 0x03
        private const val MSG_AUTH_INIT = 0x04
        private const val MSG_AUTH_CHALLENGE = 0x05
        private const val MSG_AUTH_FINISH = 0x06
        private const val MSG_VIDEO = 0x10
        private const val MSG_CONFIG = 0x11
        private const val MSG_AUDIO = 0x12
        private const val MSG_AUDIO_CONFIG = 0x13
        private const val MSG_ERROR = 0x7F
        private const val TAG = "WiFiCamServer"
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
        AudioProjectionService.stop(context)
    }

    /** Результат запроса разрешения MediaProjection (из MainActivity.onActivityResult). */
    fun onMediaProjectionResult(resultCode: Int, data: Intent?) {
        activeConnection?.onProjectionResult(resultCode, data)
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
        private val audioLock = Any()

        @Volatile
        private var closed = false
        private var encoder: CameraEncoder? = null
        private var selectedCamera = "front"

        // Шифрование потока (AES-256-GCM после парольного рукопожатия)
        @Volatile
        private var encrypted = false
        private var sendCipher: AesGcmDirection? = null
        private var recvCipher: AesGcmDirection? = null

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

        // Экономия батареи: пауза камеры по команде ПК
        @Volatile
        private var paused = false

        // Звук
        @Volatile
        private var audioRequestedEnabled = false

        @Volatile
        private var audioRequestedSource = "mic"

        @Volatile
        private var audioActive = false

        @Volatile
        private var audioActualSource = "mic"

        @Volatile
        private var audioNote: String? = null

        private var audioStreamer: AudioStreamer? = null
        private var audioGen = 0
        private var mediaProjection: MediaProjection? = null
        private var awaitingProjection = false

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
            try { socket.soTimeout = 15000 } catch (_: Exception) {}

            val password = passwordProvider().trim()
            var first = readFrame() ?: return
            if (first.first == MSG_AUTH_INIT) {
                first = handleAuthInit(first.second, password) ?: return
            } else if (first.first == MSG_HELLO) {
                if (password.isNotEmpty()) {
                    // Старый ПК без шифрования: при заданном пароле не пускаем.
                    sendError("Требуется пароль для подключения")
                    return
                }
            } else {
                return
            }
            try { socket.soTimeout = 0 } catch (_: Exception) {}

            val hello = first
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
            startPeriodicStatus()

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
                                    // смена стороны камеры — зум сбрасывается на 1×
                                    zoom = 1.0
                                    zoomMin = 1.0
                                    zoomMax = 8.0
                                    updateState { it.copy(camera = selectedCamera, streaming = false) }
                                    if (paused) {
                                        sendStatus("paused", selectedCamera, 0, 0, 0)
                                    } else {
                                        startPipeline(resetZoom = true)
                                    }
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

                            "set_paused" -> handlePause(cmd.optBoolean("paused", false))

                            "set_audio" -> handleSetAudio(
                                cmd.optBoolean("enabled", false),
                                cmd.optString("source", "mic")
                            )
                            // неизвестные команды игнорируем
                        }
                    } catch (_: Exception) {
                        // некорректная команда
                    }
                }
            }
        }

        /**
         * Парольное рукопожатие (PC→телефон AUTH_INIT 0x04, телефон→ПК AUTH_CHALLENGE 0x05, ПК→телефон AUTH_FINISH 0x06).
         * При успехе включает шифрование AES-256-GCM для всех последующих сообщений и возвращает расшифрованный HELLO.
         */
        private fun handleAuthInit(payload: ByteArray, password: String): Pair<Int, ByteArray>? {
            if (password.isEmpty()) {
                sendError("На телефоне не задан пароль доступа — задайте пароль в приложении WiFiCam")
                return null
            }
            try {
                val obj = JSONObject(String(payload, Charsets.UTF_8))
                val iter = obj.optInt("iter", 0)
                if (iter < 10000 || iter > 1_000_000) {
                    sendError("Некорректные параметры шифрования")
                    return null
                }
                val salt = Base64.decode(obj.optString("salt", ""), Base64.DEFAULT)
                val clientNonce = Base64.decode(obj.optString("nonce", ""), Base64.DEFAULT)
                if (salt.size < 8 || clientNonce.size < 8) {
                    sendError("Некорректные параметры шифрования")
                    return null
                }

                val master = StreamCrypto.pbkdf2(password, salt, iter, 256)
                val serverNonce = StreamCrypto.randomBytes(16)
                val serverProof = StreamCrypto.hmacSha256(
                    master, StreamCrypto.utf8("server"), salt, clientNonce, serverNonce
                )
                val challenge = JSONObject()
                    .put("nonce", Base64.encodeToString(serverNonce, Base64.NO_WRAP))
                    .put("proof", Base64.encodeToString(serverProof, Base64.NO_WRAP))
                    .toString()
                send(MSG_AUTH_CHALLENGE, challenge.toByteArray(Charsets.UTF_8))

                val fin = readFrame()
                if (fin == null || fin.first != MSG_AUTH_FINISH) {
                    sendError("Ожидался ответ аутентификации")
                    return null
                }
                val finObj = JSONObject(String(fin.second, Charsets.UTF_8))
                val clientProof = Base64.decode(finObj.optString("proof", ""), Base64.DEFAULT)
                val expected = StreamCrypto.hmacSha256(
                    master, StreamCrypto.utf8("client"), salt, clientNonce, serverNonce
                )
                if (!MessageDigest.isEqual(expected, clientProof)) {
                    Thread.sleep(300)
                    sendError("Неверный пароль для подключения")
                    return null
                }

                val kC2s = StreamCrypto.hmacSha256(master, StreamCrypto.utf8("client-to-server"))
                val kS2c = StreamCrypto.hmacSha256(master, StreamCrypto.utf8("server-to-client"))
                recvCipher = AesGcmDirection(kC2s)
                sendCipher = AesGcmDirection(kS2c)
                encrypted = true
                Log.d(TAG, "encrypted stream enabled")
                val hello = readFrame() ?: return null
                return hello
            } catch (_: Exception) {
                try { sendError("Ошибка установки шифрования") } catch (_: Exception) {}
                return null
            }
        }

        private fun sendError(message: String) {
            try {
                send(MSG_ERROR, JSONObject().put("error", message).toString().toByteArray(Charsets.UTF_8))
            } catch (_: Exception) {}
        }

        fun shutdown() {
            closed = true
            try { socket.close() } catch (_: Exception) {}
        }

        fun closeQuietly() {
            closed = true
            stopAllAudio()
            stopPipeline()
            try { input.close() } catch (_: Exception) {}
            try { output.close() } catch (_: Exception) {}
            try { socket.close() } catch (_: Exception) {}
        }

        // ------------------------------------------------------------ статус и питание

        private fun startPeriodicStatus() {
            thread(name = "WiFiCamStatus", isDaemon = true) {
                while (!closed && running.get()) {
                    try { Thread.sleep(2000) } catch (_: InterruptedException) { break }
                    if (closed || !running.get()) break
                    try {
                        if (paused) {
                            sendStatus("paused", selectedCamera, 0, 0, 0)
                        } else if (streamingNow) {
                            sendStreamingStatus()
                        }
                    } catch (_: Exception) {
                        // соединение закрывается
                    }
                }
            }
        }

        /** Отправляет STATUS streaming с текущим сохранённым состоянием (если трансляция идёт). */
        private fun sendStreamingStatus() {
            if (!streamingNow) return
            sendStatus("streaming", streamCamera, streamWidth, streamHeight, streamRotation, controls = controlsState)
        }

        private fun sendCurrentStatus() {
            if (closed) return
            try {
                if (paused) {
                    sendStatus("paused", selectedCamera, 0, 0, 0)
                } else if (streamingNow) {
                    sendStreamingStatus()
                }
            } catch (_: Exception) {
            }
        }

        private fun readPowerSnapshot(): PowerSnapshot {
            var level = -1
            var charging = false
            try {
                val bm = context.getSystemService(Context.BATTERY_SERVICE) as? BatteryManager
                if (bm != null) {
                    level = bm.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY)
                    charging = bm.isCharging
                }
            } catch (_: Exception) {
            }
            var temp: Double? = null
            try {
                val battery = context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
                val t = battery?.getIntExtra(BatteryManager.EXTRA_TEMPERATURE, Int.MIN_VALUE) ?: Int.MIN_VALUE
                if (t != Int.MIN_VALUE) temp = t / 10.0
            } catch (_: Exception) {
            }
            val thermal = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                try {
                    val pm = context.getSystemService(Context.POWER_SERVICE) as PowerManager
                    when (pm.currentThermalStatus) {
                        PowerManager.THERMAL_STATUS_LIGHT -> "light"
                        PowerManager.THERMAL_STATUS_MODERATE -> "moderate"
                        PowerManager.THERMAL_STATUS_SEVERE -> "severe"
                        PowerManager.THERMAL_STATUS_CRITICAL -> "critical"
                        PowerManager.THERMAL_STATUS_EMERGENCY -> "emergency"
                        PowerManager.THERMAL_STATUS_SHUTDOWN -> "shutdown"
                        else -> "none"
                    }
                } catch (_: Exception) {
                    "none"
                }
            } else {
                "none"
            }
            return PowerSnapshot(level, charging, temp, thermal)
        }

        // ------------------------------------------------------------ пауза (экономия батареи)

        private fun handlePause(pausedNew: Boolean) {
            if (closed) return
            if (pausedNew == paused) {
                sendCurrentStatus()
                return
            }
            paused = pausedNew
            if (paused) {
                stopPipeline()
                streamingNow = false
                startDesiredAudio() // при paused=true звук выключается
                updateState {
                    it.copy(
                        camera = selectedCamera,
                        streaming = false,
                        paused = true,
                        message = "Пауза (экономия батареи)"
                    )
                }
                sendStatus("paused", selectedCamera, 0, 0, 0)
            } else {
                updateState { it.copy(paused = false, streaming = false, message = null) }
                startPipeline(resetZoom = false)
                startDesiredAudio()
            }
        }

        // ------------------------------------------------------------ звук

        private fun handleSetAudio(enabled: Boolean, sourceRaw: String) {
            val src = if (sourceRaw == "mic_system") "mic_system" else "mic"
            synchronized(audioLock) {
                audioRequestedEnabled = enabled
                audioRequestedSource = src
            }
            Log.d(TAG, "set_audio enabled=$enabled source=$src paused=$paused")
            startDesiredAudio()
            sendCurrentStatus()
        }

        private fun audioSupportedNow(): Boolean = try {
            context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        } catch (_: Exception) {
            false
        }

        private fun startDesiredAudio() {
            var needRequest = false
            synchronized(audioLock) {
                val gen = ++audioGen
                stopAudioStreamerLocked()
                audioNote = null
                awaitingProjection = false
                if (!audioRequestedEnabled || paused) {
                    stopProjectionLocked()
                    audioActive = false
                    audioActualSource = "mic"
                } else if (audioRequestedSource != "mic_system") {
                    stopProjectionLocked()
                    startAudioStreamerLocked("mic", null, gen)
                } else if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
                    stopProjectionLocked()
                    audioNote = "системный звук не поддерживается (Android < 10) — только микрофон"
                    startAudioStreamerLocked("mic", null, gen)
                } else if (mediaProjection == null) {
                    // пока ждём разрешение на системный звук — шлём микрофон
                    startAudioStreamerLocked("mic", null, gen)
                    audioNote = "запрос доступа к системному звуку на телефоне…"
                    awaitingProjection = true
                    needRequest = true
                } else {
                    startAudioStreamerLocked("mic_system", mediaProjection, gen)
                }
            }
            if (needRequest) {
                val cb = requestProjection
                if (cb == null) {
                    synchronized(audioLock) {
                        awaitingProjection = false
                        audioNote = "нет доступа к запросу системного звука — только микрофон"
                    }
                } else {
                    cb()
                }
                updateAudioUiState()
                sendCurrentStatus()
            }
        }

        private fun startAudioStreamerLocked(src: String, projection: MediaProjection?, gen: Int) {
            val callbacks = object : AudioStreamer.Callbacks {
                override fun onConfig(extradata: ByteArray, sampleRate: Int, channels: Int) {
                    if (closed || gen != audioGen) return
                    val payload = ByteArray(8 + extradata.size)
                    payload[0] = 1 // AAC-LC
                    payload[1] = channels.coerceIn(1, 2).toByte()
                    payload[2] = (sampleRate and 0xFF).toByte()
                    payload[3] = ((sampleRate ushr 8) and 0xFF).toByte()
                    payload[4] = ((sampleRate ushr 16) and 0xFF).toByte()
                    payload[5] = ((sampleRate ushr 24) and 0xFF).toByte()
                    payload[6] = (extradata.size and 0xFF).toByte()
                    payload[7] = ((extradata.size ushr 8) and 0xFF).toByte()
                    System.arraycopy(extradata, 0, payload, 8, extradata.size)
                    send(MSG_AUDIO_CONFIG, payload)
                }

                override fun onFrame(data: ByteArray, ptsUs: Long) {
                    if (closed || gen != audioGen) return
                    val payload = ByteArray(9 + data.size)
                    payload[0] = 0
                    var v = ptsUs
                    for (i in 1..8) {
                        payload[i] = (v and 0xFF).toByte()
                        v = v ushr 8
                    }
                    System.arraycopy(data, 0, payload, 9, data.size)
                    send(MSG_AUDIO, payload)
                }

                override fun onState(active: Boolean, actualSource: String, note: String?) {
                    if (closed || gen != audioGen) return
                    audioActive = active
                    audioActualSource = actualSource
                    audioNote = when {
                        note != null -> note
                        active -> null
                        else -> "звук недоступен"
                    }
                    updateAudioUiState()
                    sendCurrentStatus()
                }
            }
            val s = AudioStreamer(context, src, projection, callbacks)
            audioStreamer = s
            audioActive = false
            audioActualSource = if (src == "mic_system") "mic_system" else "mic"
            s.start()
        }

        private fun stopAudioStreamerLocked() {
            val s = audioStreamer
            audioStreamer = null
            audioActive = false
            if (s != null) {
                try { s.stop() } catch (_: Exception) {}
            }
        }

        private fun stopProjectionLocked() {
            val mp = mediaProjection
            mediaProjection = null
            awaitingProjection = false
            if (mp != null) {
                try { mp.stop() } catch (_: Exception) {}
            }
            AudioProjectionService.stop(context)
        }

        private fun stopAllAudio() {
            synchronized(audioLock) {
                audioGen++
                audioRequestedEnabled = false
                stopAudioStreamerLocked()
                stopProjectionLocked()
                audioNote = null
            }
        }

        private fun updateAudioUiState() {
            // В UI телефона звук не отображается статусом; при необходимости сюда можно добавить индикацию.
        }

        fun onProjectionResult(resultCode: Int, data: Intent?) {
            if (closed) return
            synchronized(audioLock) {
                awaitingProjection = false
                if (paused || !audioRequestedEnabled || audioRequestedSource != "mic_system") {
                    // разрешение больше не нужно
                    stopProjectionLocked()
                    return
                }
                if (resultCode != Activity.RESULT_OK || data == null) {
                    stopProjectionLocked()
                    audioNote = "нет разрешения на системный звук — только микрофон"
                    return
                }
                try {
                    AudioProjectionService.start(context)
                    val mpm = context.getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
                    val mp = mpm.getMediaProjection(resultCode, data)
                    if (mp == null) throw IllegalStateException("MediaProjection не создан")
                    stopAudioStreamerLocked()
                    mediaProjection = mp
                    audioNote = null
                    val gen = ++audioGen
                    startAudioStreamerLocked("mic_system", mp, gen)
                    if (!audioActive) {
                        // не удалось запустить захват с системным звуком — откатываемся на микрофон
                        stopAudioStreamerLocked()
                        stopProjectionLocked()
                        audioNote = "не удалось включить системный звук — только микрофон"
                        val gen2 = ++audioGen
                        startAudioStreamerLocked("mic", null, gen2)
                    }
                } catch (e: Exception) {
                    stopAudioStreamerLocked()
                    stopProjectionLocked()
                    audioNote = "не удалось включить системный звук: ${e.message} — только микрофон"
                    val gen = ++audioGen
                    startAudioStreamerLocked("mic", null, gen)
                }
            }
            sendCurrentStatus()
        }

        // ------------------------------------------------------------ камера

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
                            paused = false,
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
                    val data = if (encrypted) {
                        val c = sendCipher
                        if (c != null) c.encrypt(type, payload) else payload
                    } else {
                        payload
                    }
                    output.write(type)
                    val n = data.size
                    output.write(n and 0xFF)
                    output.write((n ushr 8) and 0xFF)
                    output.write((n ushr 16) and 0xFF)
                    output.write((n ushr 24) and 0xFF)
                    output.write(data)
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
            val power = readPowerSnapshot()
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
                .put("paused", paused)
                .put("audioActive", audioActive && !paused)
                .put("audioSource", audioActualSource)
                .put("audioSupported", audioSupportedNow())
            if (power.level in 0..100) json.put("battery", power.level)
            json.put("charging", power.charging)
            power.tempC?.let { if (it.isFinite()) json.put("batteryTemp", round2(it)) }
            json.put("thermal", power.thermal)
            audioNote?.let { json.put("audioNote", it) }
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
            if (len < 0 || len > 2_000_000) return null
            val payload = ByteArray(len)
            try { input.readFully(payload) } catch (_: Exception) { return null }
            if (encrypted) {
                val c = recvCipher ?: return null
                val plain = try { c.decrypt(type, payload) } catch (_: Exception) { return null }
                return type to plain
            }
            return type to payload
        }
    }
}
