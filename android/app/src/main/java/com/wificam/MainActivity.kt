package com.wificam

import android.Manifest
import android.app.Activity
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.Surface
import android.view.WindowManager
import android.widget.TextView

class MainActivity : Activity() {

    private lateinit var tvStatus: TextView
    private lateinit var tvDetails: TextView

    private val mainHandler = Handler(Looper.getMainLooper())
    private var server: StreamServer? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        setContentView(R.layout.activity_main)

        tvStatus = findViewById(R.id.tvStatus)
        tvDetails = findViewById(R.id.tvDetails)

        if (checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) {
            startServer()
        } else {
            requestPermissions(arrayOf(Manifest.permission.CAMERA), REQUEST_CAMERA)
        }
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode != REQUEST_CAMERA) return
        if (grantResults.isNotEmpty() && grantResults[0] == PackageManager.PERMISSION_GRANTED) {
            startServer()
        } else {
            renderState(UiState(permissionDenied = true))
        }
    }

    private fun startServer() {
        if (server != null) return
        val s = StreamServer(applicationContext, mainHandler, ::renderState, ::displayRotationDegrees)
        server = s
        s.start()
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
                tvDetails.text = "Камера: $camRu · ${s.width}×${s.height} · 30 к/с\nПК: ${s.pcName ?: "—"}"
            }

            s.connected -> {
                tvStatus.text = "Подключено к ПК"
                tvStatus.setTextColor(0xFFF0B43C.toInt())
                val extra = s.message?.let { "\n$it" } ?: ""
                tvDetails.text = "Камера: $camRu · запуск…\nПК: ${s.pcName ?: "—"}$extra"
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
        super.onDestroy()
    }

    companion object {
        private const val REQUEST_CAMERA = 100
    }
}
