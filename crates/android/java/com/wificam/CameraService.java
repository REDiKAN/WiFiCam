package com.wificam;

import android.Manifest;
import android.app.Activity;
import android.app.ActivityManager;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.content.pm.ServiceInfo;
import android.graphics.PixelFormat;
import android.hardware.display.DisplayManager;
import android.hardware.display.VirtualDisplay;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioPlaybackCaptureConfiguration;
import android.media.AudioRecord;
import android.media.ImageReader;
import android.media.MediaRecorder;
import android.media.projection.MediaProjection;
import android.media.projection.MediaProjectionManager;
import android.net.wifi.WifiManager;
import android.os.BatteryManager;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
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
    private static final int RATE = 48000;
    /** 20 мс звука, один канал. */
    private static final int CHUNK_BYTES = RATE / 50 * 2;

    /** Работающая служба; меняется только в главном потоке. */
    private static CameraService running;

    static {
        System.loadLibrary("wificam");
    }

    private Notification shown;
    private int types;
    private MediaProjection projection;
    private VirtualDisplay display;
    private ImageReader screen;

    private String stopLabel = "";
    private String disconnectLabel = "";
    private PowerManager.WakeLock cpu;
    private WifiManager.WifiLock wifi;
    private WifiManager.MulticastLock discovery;

    /** «Выключить \n Отключить \n название канала \n подключён ли ПК \n состояние»; null — работать нечему. */
    private native String created();

    private native void destroyed();

    private native void disconnect();

    /** Ответ на просьбу отдавать звук телефона; false приходит и тогда, когда доступ отозван позже. */
    private native void projection(boolean allowed);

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
        shown = first;
        if (!promote(false)) {
            // окно успели закрыть раньше, чем служба запустилась
            stopSelf();
            return;
        }
        running = this;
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
        } else if (types != wantedTypes(projection != null)) {
            // микрофон могли разрешить уже после запуска
            promote(projection != null);
        }
        // из фона Android не даёт заново включить камеру, перезапускать службу бесполезно
        return START_NOT_STICKY;
    }

    @Override
    public void onDestroy() {
        running = null;
        destroyed();
        stopProjection();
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
    synchronized void status(String text, boolean connected) {
        shown = notification(text, connected);
        getSystemService(NotificationManager.class).notify(ID, shown);
    }

    private int wantedTypes(boolean projecting) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            return projecting ? ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION : 0;
        }
        int t = ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA;
        if (microphoneAllowed()) {
            t |= ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE;
        }
        return projecting ? t | ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION : t;
    }

    /** Сообщает системе, чем занята служба: без этого в фоне нет ни камеры, ни микрофона. */
    private synchronized boolean promote(boolean projecting) {
        int wanted = wantedTypes(projecting);
        try {
            if (wanted != 0) {
                startForeground(ID, shown, wanted);
            } else {
                startForeground(ID, shown);
            }
            types = wanted;
            return true;
        } catch (RuntimeException e) {
            Log.w("WiFiCam", "startForeground", e);
            return false;
        }
    }

    /** Вызывается из Rust. */
    boolean microphoneAllowed() {
        return checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED;
    }

    /** Заряд, заряжается ли, температура в десятых градуса, нагрев (-1 — неизвестно). Вызывается из Rust. */
    String power() {
        Intent b = registerReceiver(null, new IntentFilter(Intent.ACTION_BATTERY_CHANGED));
        int percent = -1;
        int plugged = 0;
        int temperature = -1;
        if (b != null) {
            int scale = b.getIntExtra(BatteryManager.EXTRA_SCALE, 0);
            percent = scale > 0 ? b.getIntExtra(BatteryManager.EXTRA_LEVEL, 0) * 100 / scale : -1;
            plugged = b.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0);
            temperature = b.getIntExtra(BatteryManager.EXTRA_TEMPERATURE, -1);
        }
        int thermal = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q
                ? getSystemService(PowerManager.class).getCurrentThermalStatus()
                : -1;
        return percent + " " + plugged + " " + temperature + " " + thermal;
    }

    /** Микрофон (моно) либо звук, который играет телефон (стерео). Вызывается из Rust. */
    AudioRecord record(boolean system) {
        AudioFormat format = new AudioFormat.Builder()
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .setSampleRate(RATE)
                .setChannelMask(system ? AudioFormat.CHANNEL_IN_STEREO : AudioFormat.CHANNEL_IN_MONO)
                .build();
        int size = Math.max(CHUNK_BYTES * (system ? 8 : 4),
                AudioRecord.getMinBufferSize(RATE, format.getChannelMask(), format.getEncoding()));
        AudioRecord.Builder b = new AudioRecord.Builder().setAudioFormat(format).setBufferSizeInBytes(size);
        if (system) {
            b.setAudioPlaybackCaptureConfig(new AudioPlaybackCaptureConfiguration.Builder(projection)
                    .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                    .addMatchingUsage(AudioAttributes.USAGE_GAME)
                    .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
                    .build());
        } else {
            b.setAudioSource(MediaRecorder.AudioSource.MIC);
        }
        AudioRecord record = b.build();
        record.startRecording();
        if (record.getRecordingState() != AudioRecord.RECORDSTATE_RECORDING) {
            record.release();
            throw new IllegalStateException("not recording");
        }
        return record;
    }

    /** Показывает системный вопрос о звуке телефона. Android разрешает это только при открытом окне. */
    void askProjection() {
        startActivity(new Intent(this, ConsentActivity.class).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
    }

    static void consent(int result, Intent data) {
        if (running != null) {
            running.onConsent(result, data);
        }
    }

    private void onConsent(int result, Intent data) {
        boolean allowed = false;
        // порядок важен для Android 14: сначала тип службы, потом MediaProjection
        if (result == Activity.RESULT_OK && data != null && promote(true)) {
            try {
                startProjection(getSystemService(MediaProjectionManager.class).getMediaProjection(result, data));
                allowed = true;
            } catch (RuntimeException e) {
                Log.w("WiFiCam", "MediaProjection", e);
                stopProjection();
            }
        }
        projection(allowed);
    }

    private synchronized void startProjection(MediaProjection p) {
        projection = p;
        Handler main = new Handler(Looper.getMainLooper());
        p.registerCallback(new MediaProjection.Callback() {
            @Override
            public void onStop() {
                if (projection == p) {
                    stopProjection();
                    projection(false);
                }
            }
        }, main);
        // доступ остаётся активным, пока есть экран; картинка 1×1 никуда не идёт
        screen = ImageReader.newInstance(1, 1, PixelFormat.RGBA_8888, 2);
        display = p.createVirtualDisplay("WiFiCamAudio", 1, 1, 1,
                DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, screen.getSurface(), null, main);
    }

    /** Вызывается и из Rust. */
    synchronized void stopProjection() {
        MediaProjection p = projection;
        projection = null;
        if (display != null) {
            display.release();
            display = null;
        }
        if (screen != null) {
            screen.close();
            screen = null;
        }
        if (p != null) {
            p.stop();
            if (running != null) {
                promote(false);
            }
        }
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
