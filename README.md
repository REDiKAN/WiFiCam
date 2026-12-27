# WiFiCam

**Камера Android-телефона как веб-камера для Windows и Discord — по Wi-Fi, без проводов, OBS и драйверов ядра.**

Телефон передаёт видео с фронтальной или основной камеры на компьютер. На ПК создаётся виртуальная
камера **«WiFiCam Virtual Camera»**, которую видит Discord (и любая другая программа). Управление
(переключение камеры, зеркало, разрешение) — из окна приложения на ПК.

![Интерфейс WiFiCam на ПК](docs/screenshot.png)

## Возможности

- **Телефон → ПК по локальной Wi-Fi сети**: автопоиск телефона, подключение в один клик, автопереподключение.
- **Своя виртуальная камера** (DirectShow-фильтр, без OBS): форматы I420 / YUY2 / NV12, 1920×1080 и 1280×720 при 30 к/с.
  Проверено: Discord/Chromium (Edge) и ffmpeg захватывают живые кадры.
- **Переключение камеры на лету**: «Основная» ↔ «Фронтальная» (в окне ПК).
- **Зеркало на лету**: горизонтальное отражение для превью и виртуальной камеры.
- **Настройки**: разрешение 1080p/720p, камера при запуске, зеркало по умолчанию для каждой камеры.
- **H.264**: аппаратное кодирование на телефоне (Camera2 + MediaCodec), декодирование на ПК (FFmpeg), низкая задержка.
- Только Android (8.0+) и Windows (10/11 x64). Без звука, без интернета, без аккаунтов.

## Скачать

Готовые сборки лежат в разделе **[Releases](../../releases/latest)**:

| Файл | Что это |
|---|---|
| `WiFiCam-1.0.0-win-x64.zip` | Приложение для Windows x64 (self-contained, .NET устанавливать не нужно). Внутри `install.cmd` и `uninstall.cmd`. |
| `WiFiCam-1.0.0-android.apk` | Приложение для Android 8.0+ (подписано release-ключом). |

> Сборки не подписаны сертификатом Microsoft: Windows SmartScreen может предупредить про `install.cmd` —
> выберите «Подробнее → Выполнить в любом случае». APK при установке попросит разрешить установку из
> неизвестных источников.

## Установка и использование

### 1. Телефон
1. Скопируйте APK на телефон и установите (или `adb install WiFiCam-1.0.0-android.apk`).
2. Запустите **WiFiCam**, разрешите доступ к камере. Экран заблокируется в альбомной ориентации и не будет гаснуть.
   Приложение покажет «Ожидание подключения ПК…». Телефон и ПК должны быть **в одной Wi-Fi сети**.

### 2. ПК (Windows 10/11 x64)
1. Распакуйте `WiFiCam-1.0.0-win-x64.zip` в любую папку и запустите **`install.cmd`** (подтвердите запрос администратора).
   Приложение установится в `C:\Program Files\WiFiCam`, виртуальная камера зарегистрируется в системе, в меню «Пуск»
   появится ярлык **WiFiCam**.
2. Запустите **WiFiCam**. При первом запуске выберите телефон в списке и нажмите **«Подключиться»**.
   Дальше ПК запоминает телефон и подключается к нему сам (и переподключается после обрывов).
3. В окне: превью, статус, кнопки **«Основная» / «Фронтальная»**, **«Зеркало»**, настройки.

Удаление: `uninstall.cmd` из папки, куда распаковывали архив (или удалите `C:\Program Files\WiFiCam` и выполните
`regsvr32 /u WiFiCamVirtualCam.dll` от администратора).

### 3. Discord
**Настройки пользователя → Голос и видео → Камера → «WiFiCam Virtual Camera»**.

- Если камеры нет в списке или Discord пишет, что не может её запустить — **полностью закройте Discord**
  (включая значок в трее) и запустите снова.
- Если приложение WiFiCam на ПК не запущено или телефон не подключён, камера отдаёт чёрный кадр.

## Как это работает

```
Android (Kotlin)                                         Windows 11
┌──────────────────────────────┐   UDP 45890 (поиск)   ┌──────────────────────────────────────────┐
│ Camera2 → Surface → MediaCodec│ ◄───────────────────► │ WiFiCam.exe (C# .NET 10, WPF)            │
│ H.264 (Baseline, 30 к/с)      │   TCP 45891 (видео,   │ поиск, TCP-клиент, декодер FFmpeg,        │
│ статус на экране телефона     │   управление)         │ зеркало/поворот, превью, настройки        │
└──────────────────────────────┘ ────────────────────► │        │ разделяемая память (NV12-кадр)    │
                                                        │        ▼                                  │
                                                        │ WiFiCamVirtualCam.dll (C++ DirectShow)   │
                                                        │ I420 / YUY2 / NV12 → Discord, ffmpeg, ... │
                                                        └──────────────────────────────────────────┘
```

- **Поиск:** ПК шлёт UDP-broadcast `WIFICAM_DISCOVER_V1` на порт 45890; телефон отвечает оффером
  `{"proto":1,"type":"offer","id":"...","name":"...","port":45891}`.
- **Поток:** TCP 45891 (сервер — телефон). Сообщения: `[u8 type][u32 len LE][payload]`:
  `0x01 HELLO` (ПК→телефон, JSON `width/height/fps/bitrate/camera`), `0x02 CONTROL` (`set_camera`),
  `0x03 STATUS` (JSON `state/camera/width/height/rotation/error`), `0x11 CONFIG` (SPS+PPS Annex-B),
  `0x10 VIDEO` (`[u8 flags][i64 ptsUs][H.264 Annex-B]`), `0x7F ERROR` (JSON).
- **Виртуальная камера** читает последний кадр из разделяемой памяти `Local\WiFiCamFrames_v1` (seqlock) и
  конвертирует в выбранный потребителем формат (Chromium/Discord не принимают NV12 от DirectShow, поэтому
  первыми идут I420 и YUY2).

## Сборка из исходников

Требования: Windows 10/11 x64, [Visual Studio Build Tools 2022](https://visualstudio.microsoft.com/downloads/)
(workload «Разработка классических приложений на C++» + Windows SDK), .NET SDK 10, JDK 17, Android SDK
(`platforms;android-35`, `build-tools;35.0.0`), FFmpeg **n8.1 shared** (`avcodec-62.dll` и др. в
`third_party\ffmpeg\bin`).

```powershell
# 1. Инструменты (однократно, от администратора): VS Build Tools, .NET SDK 10, OpenJDK 17
powershell -ExecutionPolicy Bypass -File scripts\install-toolchain.ps1

# 2. FFmpeg n8.1 shared + Android command-line tools в third_party\ffmpeg\bin и C:\Android\sdk
powershell -ExecutionPolicy Bypass -File scripts\download-deps.ps1
#    затем принять лицензии и поставить пакеты SDK (JAVA_HOME = JDK 17):
#    sdkmanager.bat --sdk_root=C:\Android\sdk --licenses
#    sdkmanager.bat --sdk_root=C:\Android\sdk "platform-tools" "platforms;android-35" "build-tools;35.0.0"

# 3. Сборка всего (виртуальная камера, ПК-приложение, debug APK)
powershell -ExecutionPolicy Bypass -File scripts\build-all.ps1

# 4. Установка собранного на ПК (от администратора)
powershell -ExecutionPolicy Bypass -File scripts\install.ps1

# 5. Релизные архивы в dist\release (self-contained ZIP + подписанный APK)
powershell -ExecutionPolicy Bypass -File scripts\make-release.ps1 -Version 1.0.0
```

Отдельно:
- Android: `android\gradlew.bat assembleDebug` (или `android\build.ps1 assembleRelease`).
  Для подписи release-сборки нужен `android\keystore.properties` (в репозиторий не входит):
  `storeFile=../keystore/wificam-release.jks`, `storePassword`, `keyAlias`, `keyPassword`.
  Без него `assembleRelease` даст неподписанный APK.
- Виртуальная камера: `pc\WiFiCamVirtualCam\build.ps1` (если `build\WiFiCamVirtualCam.dll` занят запущенными
  программами, сборка идёт в файл с суффиксом времени, актуальное имя — в `build\latest.txt`).
- ПК-приложение: `dotnet publish pc\WiFiCam.App\WiFiCam.App.csproj -c Release -r win-x64 --self-contained true`.

## Структура репозитория

```
android/                 Android-приложение (Kotlin, Camera2 + MediaCodec), Gradle-проект
  app/src/main/java/com/wificam/
    MainActivity.kt      экран статуса, разрешение и keep-screen-on
    StreamServer.kt      UDP-поиск, TCP-сервер, протокол, управление камерой
    CameraEncoder.kt     Camera2 + MediaCodec H.264 (Annex-B)
pc/
  WiFiCam.App/           ПК-приложение (C# .NET 10, WPF): UI, поиск, декодер, настройки, общий буфер
  WiFiCamVirtualCam/     DirectShow-фильтр «WiFiCam Virtual Camera» (C++, без BaseClasses)
packaging/windows/       install.cmd / install.ps1 / uninstall.* для релизного ZIP
scripts/                 build-all.ps1, make-release.ps1, install.ps1, uninstall.ps1, download-deps.ps1, install-toolchain.ps1
docs/SPEC.md             техническое задание и протокол; docs/screenshot.png
test/                    sim_phone.py (виртуальный телефон), cdp_camera_test.py (проверка захвата в Chromium),
                         вспомогательные скрипты для скриншотов/кликов
```

## Тестирование без телефона

`test\sim_phone.py` изображает телефон: отвечает на UDP-поиск, принимает TCP, генерирует H.264 (ffmpeg) и
переключает картинку по команде смены камеры. Удобно для проверки ПК-части:

```powershell
python test\sim_phone.py                      # запустить «телефон» (нужен ffmpeg.exe в third_party\ffmpeg\bin или в PATH)
# в %LOCALAPPDATA%\WiFiCam\settings.json прописать "LastPhoneId": "sim-phone" (или выбрать «SimPhone (тест)» в окне)
python test\cdp_camera_test.py                # Edge/Chromium: список камер и getUserMedia для WiFiCam
```

Лог ПК: `%LOCALAPPDATA%\WiFiCam\wificam.log`, настройки: `%LOCALAPPDATA%\WiFiCam\settings.json`.

## Ограничения и заметки

- Один телефон ↔ один ПК, только одна локальная Wi-Fi сеть (без интернета/relay), без звука.
- Android-приложение работает только на переднем плане с включённым экраном.
- На телефоне нет превью и кнопок — управление только с ПК.
- На роутере должна быть выключена «изоляция клиентов» (AP isolation), иначе ПК не найдёт телефон.
- APK подписан самодельным ключом (не из Google Play); при установке нужно разрешить неизвестные источники.
- Статус v1.0.0: ПК-часть и виртуальная камера проверены с симулятором телефона, ffmpeg и Chromium (Edge);
  Android-приложение собрано и проверено статически — при первом запуске на конкретном устройстве возможны
  особенности (ориентация, поддержка разрешений).

## Лицензия

[MIT](LICENSE) © 2026 REDiKAN.
