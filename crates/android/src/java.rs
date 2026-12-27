//! То немногое, чего нет в NDK: разрешения, поворот экрана, имя и ID устройства.

use crate::encoder::EncoderInfo;
use android_activity::AndroidApp;
use jni::objects::{JObject, JObjectArray, JString, JValue};
use jni::{jni_sig, jni_str, Env, JavaVM};
use wificam_core::proto::Codec;

const CAMERA_PERMISSION: &str = "android.permission.CAMERA";

/// Выполняет `f` с объектом Activity. Исключения Java становятся `None` и пишутся в журнал.
fn with_activity<T>(
    app: &AndroidApp,
    what: &str,
    f: impl for<'l> FnOnce(&mut Env<'l>, &JObject<'l>) -> jni::errors::Result<T>,
) -> Option<T> {
    // SAFETY: указатели принадлежат android-activity и действительны, пока жив AndroidApp.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let result = vm.attach_current_thread(|env| -> jni::errors::Result<T> {
        let raw = app.activity_as_ptr() as jni::sys::jobject;
        // SAFETY: raw — глобальная ссылка на Activity; new_local_ref создаёт собственную.
        let activity = {
            let borrowed = unsafe { env.as_cast_raw::<JObject>(&raw)? };
            env.new_local_ref(&*borrowed)?
        };
        let result = f(env, &activity);
        if result.is_err() {
            env.exception_clear();
        }
        result
    });
    result.map_err(|e| log::warn!("{what}: {e}")).ok()
}

pub fn has_camera_permission(app: &AndroidApp) -> bool {
    with_activity(app, "checkSelfPermission", |env, activity| {
        let name = env.new_string(CAMERA_PERMISSION)?;
        env.call_method(
            activity,
            jni_str!("checkSelfPermission"),
            jni_sig!("(Ljava/lang/String;)I"),
            &[JValue::Object(&name)],
        )?
        .i()
    }) == Some(0)
}

/// Показывает системный запрос. Ответ проверяется при возвращении фокуса окну.
/// Уведомления (Android 13+) необязательны: без них служба работает, но её не видно в шторке.
pub fn request_permissions(app: &AndroidApp) {
    let mut names = vec![CAMERA_PERMISSION];
    if AndroidApp::sdk_version() >= 33 {
        names.push("android.permission.POST_NOTIFICATIONS");
    }
    with_activity(app, "requestPermissions", |env, activity| {
        let list = env.new_object_array(names.len() as i32, jni_str!("java/lang/String"), JObject::null())?;
        for (i, name) in names.iter().enumerate() {
            let name = env.new_string(name)?;
            list.set_element(env, i, &name)?;
        }
        env.call_method(
            activity,
            jni_str!("requestPermissions"),
            jni_sig!("([Ljava/lang/String;I)V"),
            &[JValue::Object(&list), JValue::Int(1)],
        )?;
        Ok(())
    });
}

/// Запускает CameraService. Возможно только из видимого окна.
pub fn start_service(app: &AndroidApp) {
    with_activity(app, "startService", |env, activity| {
        let intent = env.new_object(jni_str!("android/content/Intent"), jni_sig!("()V"), &[])?;
        let class = env.new_string("com.wificam.CameraService")?;
        env.call_method(
            &intent,
            jni_str!("setClassName"),
            jni_sig!("(Landroid/content/Context;Ljava/lang/String;)Landroid/content/Intent;"),
            &[JValue::Object(activity), JValue::Object(&class)],
        )?;
        env.call_method(
            activity,
            jni_str!("startService"),
            jni_sig!("(Landroid/content/Intent;)Landroid/content/ComponentName;"),
            &[JValue::Object(&intent)],
        )?;
        Ok(())
    });
}

/// Обновляет текст уведомления; вызывается из потоков сервера и камеры.
pub fn set_status(service: &JObject<'static>, text: &str, connected: bool) {
    let Ok(vm) = JavaVM::singleton() else { return };
    let result = vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let result = env.new_string(text).and_then(|text| {
            env.call_method(
                service,
                jni_str!("status"),
                jni_sig!("(Ljava/lang/String;Z)V"),
                &[JValue::Object(&text), JValue::Bool(connected)],
            )
        });
        if result.is_err() {
            env.exception_clear();
        }
        result.map(drop)
    });
    if let Err(e) = result {
        log::warn!("status: {e}");
    }
}

/// Поворот экрана: 0, 90, 180 или 270.
pub fn display_degrees(app: &AndroidApp) -> i32 {
    with_activity(app, "getRotation", |env, activity| {
        let wm = env
            .call_method(
                activity,
                jni_str!("getWindowManager"),
                jni_sig!("()Landroid/view/WindowManager;"),
                &[],
            )?
            .l()?;
        let display = env
            .call_method(&wm, jni_str!("getDefaultDisplay"), jni_sig!("()Landroid/view/Display;"), &[])?
            .l()?;
        env.call_method(&display, jni_str!("getRotation"), jni_sig!("()I"), &[])?.i()
    })
    .unwrap_or(0)
        * 90
}

fn string(env: &mut Env, obj: JObject) -> jni::errors::Result<String> {
    env.cast_local::<JString>(obj)?.try_to_string(env)
}

/// Производитель и модель.
pub fn device_name(app: &AndroidApp) -> String {
    let name = with_activity(app, "Build", |env, _| {
        let class = jni_str!("android/os/Build");
        let sig = jni_sig!("Ljava/lang/String;");
        let maker = env.get_static_field(class, jni_str!("MANUFACTURER"), &sig)?.l()?;
        let model = env.get_static_field(class, jni_str!("MODEL"), &sig)?.l()?;
        Ok(format!("{} {}", string(env, maker)?, string(env, model)?))
    })
    .unwrap_or_default();
    if name.trim().is_empty() {
        "Android".into()
    } else {
        name.trim().to_owned()
    }
}

/// ANDROID_ID: постоянный для пары «устройство + подпись приложения».
pub fn device_id(app: &AndroidApp) -> Option<String> {
    with_activity(app, "ANDROID_ID", |env, activity| {
        let resolver = env
            .call_method(
                activity,
                jni_str!("getContentResolver"),
                jni_sig!("()Landroid/content/ContentResolver;"),
                &[],
            )?
            .l()?;
        let key = env.new_string("android_id")?;
        let id = env
            .call_static_method(
                jni_str!("android/provider/Settings$Secure"),
                jni_str!("getString"),
                jni_sig!("(Landroid/content/ContentResolver;Ljava/lang/String;)Ljava/lang/String;"),
                &[JValue::Object(&resolver), JValue::Object(&key)],
            )?
            .l()?;
        string(env, id)
    })
    .filter(|id| !id.trim().is_empty())
}

/// Кодировщики телефона. H.264 есть всегда, остальные — только аппаратные: программные
/// не успевают за камерой и разряжают батарею.
pub fn encoders(app: &AndroidApp) -> Vec<EncoderInfo> {
    let any = software_allowed();
    let modern = AndroidApp::sdk_version() >= 29;
    let found = with_activity(app, "MediaCodecList", |env, _| {
        let list = env.new_object(
            jni_str!("android/media/MediaCodecList"),
            jni_sig!("(I)V"),
            &[JValue::Int(0)], // REGULAR_CODECS
        )?;
        let infos = env
            .call_method(
                &list,
                jni_str!("getCodecInfos"),
                jni_sig!("()[Landroid/media/MediaCodecInfo;"),
                &[],
            )?
            .l()?;
        let infos = env.cast_local::<JObjectArray<JObject>>(infos)?;
        let mut found = Vec::new();
        for i in 0..infos.len(env)? {
            let info = infos.get_element(env, i)?;
            if !env.call_method(&info, jni_str!("isEncoder"), jni_sig!("()Z"), &[])?.z()? {
                continue;
            }
            let name =
                env.call_method(&info, jni_str!("getName"), jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
            let name = string(env, name)?;
            let hardware = if modern {
                env.call_method(&info, jni_str!("isHardwareAccelerated"), jni_sig!("()Z"), &[])?.z()?
            } else {
                !name.starts_with("OMX.google.") && !name.starts_with("c2.android.")
            };
            if !hardware && !any {
                continue;
            }
            let types = env
                .call_method(&info, jni_str!("getSupportedTypes"), jni_sig!("()[Ljava/lang/String;"), &[])?
                .l()?;
            let types = env.cast_local::<JObjectArray<JString>>(types)?;
            for t in 0..types.len(env)? {
                let mime = types.get_element(env, t)?.try_to_string(env)?;
                found.push((mime, name.clone()));
            }
        }
        Ok(found)
    })
    .unwrap_or_default();
    let mut encoders = vec![EncoderInfo { codec: Codec::H264, name: None }];
    for codec in [Codec::H265, Codec::Av1, Codec::Vp9] {
        if let Some((_, name)) = found.iter().find(|(mime, _)| mime.eq_ignore_ascii_case(codec.mime())) {
            encoders.push(EncoderInfo { codec, name: Some(name.clone()) });
        }
    }
    log::info!("encoders: {encoders:?}");
    encoders
}

/// Для проверки в эмуляторе, где аппаратных кодеков нет: `setprop debug.wificam.softcodecs 1`.
fn software_allowed() -> bool {
    std::process::Command::new("getprop")
        .arg("debug.wificam.softcodecs")
        .output()
        .is_ok_and(|o| o.stdout.trim_ascii() == b"1")
}
