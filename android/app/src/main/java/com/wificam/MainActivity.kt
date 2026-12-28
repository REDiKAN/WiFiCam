package com.wificam

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.Surface
import android.view.WindowManager
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.EditText
import android.widget.TextView

class MainActivity : Activity() {

    private lateinit var tvStatus: TextView
    private lateinit var tvDetails: TextView
    private lateinit var etPassword: EditText
    private lateinit var tvPasswordState: TextView

    private val mainHandler = Handler(Looper.getMainLooper())
    private var server: StreamServer? = null
    private val prefs by lazy { getSharedPreferences("wificam_prefs", MODE_PRIVATE) }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        setContentView(R.layout.activity_main)

        tvStatus = findViewById(R.id.tvStatus)
        tvDetails = findViewById(R.id.tvDetails)
        etPassword = findViewById(R.id.etPassword)
        tvPasswordState = findViewById(R.id.tvPasswordState)
        etPassword.setText(prefs.getString(KEY_PASSWORD, "") ?: "")
        findViewById<Button>(R.id.btnSavePassword).setOnClickListener { savePassword() }
        updatePasswordState()

        val needCamera = checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED
        val needAudio = checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED
        if (needCamera || needAudio) {
            requestPermissions(
                arrayOf(Manifest.permission.CAMERA, Manifest.permission.RECORD_AUDIO),
                REQUEST_CAMERA
            )
        } else {
            startServer()
        }
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode != REQUEST_CAMERA) return
        val cameraGranted = grantResults.isNotEmpty() && permissions[0] == Manifest.permission.CAMERA &&
            grantResults[0] == PackageManager.PERMISSION_GRANTED
        if (cameraGranted) {
            startServer()
        } else {
            renderState(UiState(permissionDenied = true))
        }
    }

    private fun startServer() {
        if (server != null) return
        val s = StreamServer(
            applicationContext, mainHandler, ::renderState, ::displayRotationDegrees,
            ::requestProjection, ::currentAccessPassword
        )
        server = s
        s.start()
    }

    /** Пароль доступа, заданный на телефоне (пусто — подключение без шифрования). */
    private fun currentAccessPassword(): String = prefs.getString(KEY_PASSWORD, "")?.trim() ?: ""

    private fun savePassword() {
        val pwd = etPassword.text?.toString()?.trim() ?: ""
        etPassword.setText(pwd)
        etPassword.setSelection(pwd.length)
        prefs.edit().putString(KEY_PASSWORD, pwd).apply()
        updatePasswordState()
        try {
            val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
            imm.hideSoftInputFromWindow(etPassword.windowToken, 0)
        } catch (_: Exception) {
        }
    }

    private fun updatePasswordState() {
        val pwd = currentAccessPassword()
        if (pwd.isEmpty()) {
            tvPasswordState.text = "Пароль не задан — подключение без шифрования"
            tvPasswordState.setTextColor(0xFF8B95A7.toInt())
        } else {
            tvPasswordState.text = "Пароль задан — поток шифруется (AES-256-GCM). Введите тот же пароль в WiFiCam на ПК."
            tvPasswordState.setTextColor(0xFF3FD18A.toInt())
        }
    }

    /** Запрос разрешения Android на захват системного звука (источник «микрофон + системный звук»). */
    private fun requestProjection() {
        try {
            // На Android 14+ перед getMediaProjection уже должен работать foreground-service типа mediaProjection.
            AudioProjectionService.start(applicationContext)
            val mpm = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
            @Suppress("DEPRECATION")
            startActivityForResult(mpm.createScreenCaptureIntent(), REQUEST_PROJECTION)
        } catch (_: Exception) {
            server?.onMediaProjectionResult(RESULT_CANCELED, null)
        }
    }

    @Deprecated("Deprecated in Java")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == REQUEST_PROJECTION) {
            server?.onMediaProjectionResult(resultCode, data)
        }
    }

    private fun displayRotationDegrees(): Int {
        val rot = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            display?.rotation ?: Surface.ROTATION_0
        } else {
            @Suppress("DEPRECATION")
            windowManager.defaultDisplay.rotation
        }
        return when (rot) {
            Surface.ROTATION_90 -> 90
            Surface.ROTATION_180 -> 180
            Surface.ROTATION_270 -> 270
            else -> 0
        }
    }

    private fun renderState(s: UiState) {
        if (s.permissionDenied) {
            tvStatus.text = "Нет доступа к камере"
            tvStatus.setTextColor(0xFFFF6B6B.toInt())
            tvDetails.text = "Разрешите использование камеры в настройках приложения и перезапустите WiFiCam."
            return
        }

        val camRu = if (s.camera == "back") "основная" else "фронтальная"
        when {
            s.streaming -> {
                tvStatus.text = "Трансляция"
                tvStatus.setTextColor(0xFF3FD18A.toInt())
                tvDetails.text = "Камера: $camRu · ${s.width}×${s.height}\nПК: ${s.pcName ?: "—"}"
            }

            s.connected -> {
                tvStatus.text = if (s.paused) "Пауза (экономия батареи)" else "Подключено к ПК"
                tvStatus.setTextColor(0xFFF0B43C.toInt())
                val extra = s.message?.let { "\n$it" } ?: ""
                tvDetails.text = if (s.paused) {
                    "ПК: ${s.pcName ?: "—"}$extra"
                } else {
                    "Камера: $camRu · запуск…\nПК: ${s.pcName ?: "—"}$extra"
                }
            }

            else -> {
                tvStatus.text = "Ожидание подключения ПК…"
                tvStatus.setTextColor(0xFFF0B43C.toInt())
                tvDetails.text = s.message
                    ?: "Запустите WiFiCam на компьютере в этой же Wi-Fi сети\nи выберите телефон в списке."
            }
        }
    }

    override fun onDestroy() {
        server?.stop()
        server = null
        AudioProjectionService.stop(applicationContext)
        super.onDestroy()
    }

    companion object {
        private const val REQUEST_CAMERA = 100
        private const val REQUEST_PROJECTION = 101
        private const val KEY_PASSWORD = "access_password"
    }
}
