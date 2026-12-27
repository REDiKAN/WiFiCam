package com.wificam

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder

/**
 * Минимальный foreground-service с типом mediaProjection: требуется на Android 14+ перед
 * MediaProjectionManager.getMediaProjection() для захвата системного звука (источник «микрофон + системный звук»).
 */
class AudioProjectionService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        try {
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            val channelId = "wificam_audio_capture"
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                val ch = NotificationChannel(channelId, "Захват системного звука", NotificationManager.IMPORTANCE_LOW)
                ch.description = "WiFiCam передаёт системный звук телефона на ПК"
                nm.createNotificationChannel(ch)
            }
            val notif: Notification = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                Notification.Builder(this, channelId)
                    .setContentTitle("WiFiCam")
                    .setContentText("Захват системного звука телефона для ПК")
                    .setSmallIcon(android.R.drawable.ic_menu_camera)
                    .setOngoing(true)
                    .build()
            } else {
                @Suppress("DEPRECATION")
                Notification.Builder(this)
                    .setContentTitle("WiFiCam")
                    .setContentText("Захват системного звука телефона для ПК")
                    .setSmallIcon(android.R.drawable.ic_menu_camera)
                    .setOngoing(true)
                    .build()
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(NOTIF_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)
            } else {
                startForeground(NOTIF_ID, notif)
            }
        } catch (_: Exception) {
            // без foreground-сервиса системный звук может быть недоступен — приложение продолжит с микрофоном
        }
        return START_NOT_STICKY
    }

    companion object {
        private const val NOTIF_ID = 1001

        fun start(context: Context) {
            try {
                val i = Intent(context, AudioProjectionService::class.java)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) context.startForegroundService(i)
                else context.startService(i)
            } catch (_: Exception) {
            }
        }

        fun stop(context: Context) {
            try {
                context.stopService(Intent(context, AudioProjectionService::class.java))
            } catch (_: Exception) {
            }
        }
    }
}
