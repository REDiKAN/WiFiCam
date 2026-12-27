package com.wificam;

import android.app.ActivityManager;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;
import android.util.Log;

/**
 * Держит приложение живым с погашенным экраном и закрытым окном: без службы с уведомлением Android
 * отключает камеру и сеть. Создать службу можно только из класса Java, вся работа — в Rust (service.rs).
 */
public final class CameraService extends Service {
    private static final String CHANNEL = "camera";
    private static final String STOP = "com.wificam.STOP";
    private static final String DISCONNECT = "com.wificam.DISCONNECT";
    private static final int ID = 1;

    static {
        System.loadLibrary("wificam");
    }

    private String stopLabel = "";
    private String disconnectLabel = "";
    private PowerManager.WakeLock cpu;
    private WifiManager.WifiLock wifi;
    private WifiManager.MulticastLock discovery;

    /** «Выключить \n Отключить \n название канала \n подключён ли ПК \n состояние»; null — работать нечему. */
    private native String created();

    private native void destroyed();

    private native void disconnect();

    @Override
    public void onCreate() {
        String texts = created();
        if (texts == null) {
            stopSelf();
            return;
        }
        String[] t = texts.split("\n", 5);
        stopLabel = t[0];
        disconnectLabel = t[1];
        Notification first = notification(t[4], Boolean.parseBoolean(t[3]));
        NotificationChannel channel =
                new NotificationChannel(CHANNEL, t[2], NotificationManager.IMPORTANCE_LOW);
        channel.setShowBadge(false);
        getSystemService(NotificationManager.class).createNotificationChannel(channel);
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                startForeground(ID, first, ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA);
            } else {
                startForeground(ID, first);
            }
        } catch (RuntimeException e) {
            // окно успели закрыть раньше, чем служба запустилась
            Log.w("WiFiCam", "startForeground", e);
            stopSelf();
            return;
        }
        cpu = getSystemService(PowerManager.class)
                .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "WiFiCam:camera");
        cpu.acquire();
        WifiManager manager = (WifiManager) getApplicationContext().getSystemService(Context.WIFI_SERVICE);
        wifi = manager.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "WiFiCam");
        wifi.acquire();
        // без неё телефон с погашенным экраном не слышит поиск с компьютера
        discovery = manager.createMulticastLock("WiFiCam");
        discovery.acquire();
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent != null && STOP.equals(intent.getAction())) {
            // окно закрывается тоже, иначе оно сразу включит службу снова
            for (ActivityManager.AppTask task : getSystemService(ActivityManager.class).getAppTasks()) {
                task.finishAndRemoveTask();
            }
            stopSelf();
        } else if (intent != null && DISCONNECT.equals(intent.getAction())) {
            disconnect();
        }
        // из фона Android не даёт заново включить камеру, перезапускать службу бесполезно
        return START_NOT_STICKY;
    }

    @Override
    public void onDestroy() {
        destroyed();
        if (discovery != null) {
            discovery.release();
            wifi.release();
            cpu.release();
        }
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    /** Вызывается из Rust, из любого потока. */
    void status(String text, boolean connected) {
        getSystemService(NotificationManager.class).notify(ID, notification(text, connected));
    }

    private Notification.Action action(String label, String name) {
        Intent intent = new Intent(this, CameraService.class).setAction(name);
        PendingIntent pending = PendingIntent.getService(this, 0, intent, PendingIntent.FLAG_IMMUTABLE);
        return new Notification.Action.Builder(null, label, pending).build();
    }

    private Notification notification(String text, boolean connected) {
        Intent open = getPackageManager().getLaunchIntentForPackage(getPackageName());
        Notification.Builder b = new Notification.Builder(this, CHANNEL)
                .setSmallIcon(android.R.drawable.ic_menu_camera)
                .setContentTitle("WiFiCam")
                .setContentText(text)
                .setOngoing(true)
                .setShowWhen(false)
                .setContentIntent(PendingIntent.getActivity(this, 0, open, PendingIntent.FLAG_IMMUTABLE));
        if (connected) {
            b.addAction(action(disconnectLabel, DISCONNECT));
        }
        b.addAction(action(stopLabel, STOP));
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            b.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE);
        }
        return b.build();
    }
}
