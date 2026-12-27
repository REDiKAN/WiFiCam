package com.wificam;

import android.app.Activity;
import android.content.Intent;
import android.media.projection.MediaProjectionConfig;
import android.media.projection.MediaProjectionManager;
import android.os.Build;
import android.os.Bundle;

/**
 * Прозрачное окно, которое задаёт системный вопрос о записи экрана: только так Android отдаёт звук,
 * который играет телефон. NativeActivity ответ получить не может.
 */
public final class ConsentActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        if (state != null) {
            return; // окно пересоздано, вопрос уже задан
        }
        MediaProjectionManager manager = getSystemService(MediaProjectionManager.class);
        // запись одного приложения отдала бы звук только этого приложения
        startActivityForResult(Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE
                ? manager.createScreenCaptureIntent(MediaProjectionConfig.createConfigForDefaultDisplay())
                : manager.createScreenCaptureIntent(), 1);
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        CameraService.consent(result, data);
        finish();
    }
}
