using System.Globalization;
using System.Runtime.CompilerServices;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Data;
using System.Windows.Media;

namespace WiFiCam.Services;

/// <summary>
/// Локализация интерфейса (русский / английский). Статические строки XAML переводятся обходом
/// логического/визуального дерева окон (оригинал запоминается), динамические строки в коде
/// формируются через Loc.T / Loc.F. Язык хранится в AppSettings.Language ("ru" | "en").
/// </summary>
public static class Loc
{
    public const string LangRu = "ru";
    public const string LangEn = "en";

    public static string Current { get; private set; } = LangRu;
    public static bool IsEnglish => Current == LangEn;

    public static event Action? LanguageChanged;

    public static string Normalize(string? language) => language == LangEn ? LangEn : LangRu;

    /// <summary>Перевод строки (ключ — русский оригинал).</summary>
    public static string T(string ru)
    {
        if (Current != LangEn || string.IsNullOrEmpty(ru)) return ru;
        return En.TryGetValue(ru, out var en) ? en : ru;
    }

    /// <summary>Перевод шаблона с подстановкой аргументов (string.Format, InvariantCulture).</summary>
    public static string F(string ruTemplate, params object?[] args)
    {
        string tpl = T(ruTemplate);
        try { return string.Format(CultureInfo.InvariantCulture, tpl, args); }
        catch { return tpl; }
    }

    /// <summary>Устанавливает язык и уведомляет окна/меню (без сохранения в настройки).</summary>
    public static void SetLanguage(string? language)
    {
        string lang = Normalize(language);
        if (lang == Current) return;
        Current = lang;
        try { LanguageChanged?.Invoke(); } catch { }
    }

    // ------------------------------------------------------------ перевод статического XAML

    private static readonly ConditionalWeakTable<DependencyObject, Dictionary<string, string>> Originals = new();

    /// <summary>Переводит статические строки в окне (TextBlock.Text, ContentControl.Content, ToolTip, Title).</summary>
    public static void ApplyToWindow(Window window)
    {
        try { Walk(window, new HashSet<DependencyObject>()); } catch { }
    }

    private static void Walk(DependencyObject d, HashSet<DependencyObject> seen)
    {
        if (!seen.Add(d)) return;
        try
        {
            if (d is TextBlock tb && !string.IsNullOrEmpty(tb.Text) && !IsGeneratedContentText(tb) &&
                !BindingOperations.IsDataBound(tb, TextBlock.TextProperty))
                tb.Text = TranslateProperty(d, "Text", tb.Text);
            else if (d is ContentControl cc && d is not Window && cc.Content is string cs && cs.Length > 0)
                cc.Content = TranslateProperty(d, "Content", cs);
            if (d is FrameworkElement fe && fe.ToolTip is string tip && tip.Length > 0)
                fe.ToolTip = TranslateProperty(d, "ToolTip", tip);
            if (d is Window w && !string.IsNullOrEmpty(w.Title))
                w.Title = TranslateProperty(d, "Title", w.Title);
        }
        catch { }

        try
        {
            foreach (var child in LogicalTreeHelper.GetChildren(d))
                if (child is DependencyObject cd) Walk(cd, seen);
        }
        catch { }

        if (d is ItemsControl ic && ic.Items != null)
        {
            try
            {
                foreach (var item in ic.Items)
                    if (item is DependencyObject id) Walk(id, seen);
            }
            catch { }
        }

        try
        {
            int count = VisualTreeHelper.GetChildrenCount(d);
            for (int i = 0; i < count; i++) Walk(VisualTreeHelper.GetChild(d, i), seen);
        }
        catch { }
    }

    /// <summary>
    /// TextBlock, сгенерированный ContentPresenter'ом для строкового Content (например, текст внутри Button/CheckBox).
    /// Его нельзя переводить напрямую: локальное значение Text ломает обновление при смене Content — переводится сам Content.
    /// </summary>
    private static bool IsGeneratedContentText(TextBlock tb)
    {
        try
        {
            DependencyObject? parent = VisualTreeHelper.GetParent(tb);
            if (parent is ContentPresenter cp && cp.TemplatedParent is ContentControl cc && cc.Content is string)
                return true;
        }
        catch { }
        return false;
    }

    private static string TranslateProperty(DependencyObject d, string prop, string current)
    {
        var table = Originals.GetOrCreateValue(d);
        if (!table.TryGetValue(prop, out var original))
        {
            if (!En.ContainsKey(current)) return current;
            table[prop] = current;
            original = current;
        }
        if (Current == LangEn) return En.TryGetValue(original, out var en) ? en : original;
        return original;
    }

    // ------------------------------------------------------------ словарь ru → en

    private static readonly Dictionary<string, string> En = new()
    {
        // ---- Главное окно ----
        ["WiFiCam"] = "WiFiCam",
        ["Клик — фокус, двойной клик — сброс; колесо мыши — зум"] = "Click — focus, double-click — reset; mouse wheel — zoom",
        ["Нет сигнала"] = "No signal",
        ["Отключено"] = "Disconnected",
        ["Шторка включена"] = "Shutter on",
        ["Статистика появится при подключении"] = "Statistics will appear when connected",
        ["Телефон как веб-камера для Discord"] = "Phone as a webcam for Discord",
        ["ТЕЛЕФОН"] = "PHONE",
        ["Поиск телефонов в сети…"] = "Searching for phones on the network…",
        ["Подключиться"] = "Connect",
        ["Отключиться"] = "Disconnect",
        ["КАМЕРА И ЗЕРКАЛО"] = "CAMERA & MIRROR",
        ["Основная"] = "Back",
        ["Фронтальная"] = "Front",
        ["Зеркало"] = "Mirror",
        ["Горизонтальное отражение изображения"] = "Horizontal image flip",
        ["Фонарик"] = "Torch",
        ["Вспышка телефона (только основная камера)"] = "Phone flash (back camera only)",
        ["Шторка"] = "Shutter",
        ["Приватная шторка: чёрный кадр в виртуальную камеру (Ctrl+Alt+S)"] = "Privacy shutter: black frame to the virtual camera (Ctrl+Alt+S)",
        ["Приватная шторка: чёрный кадр в виртуальную камеру ({0})"] = "Privacy shutter: black frame to the virtual camera ({0})",
        ["Приватная шторка: чёрный кадр в виртуальную камеру"] = "Privacy shutter: black frame to the virtual camera",
        ["горячая клавиша занята"] = "hotkey is busy",
        ["Снимок в буфер"] = "Copy snapshot",
        ["Скопировать текущий кадр в буфер обмена"] = "Copy the current frame to the clipboard",
        ["Снимок в буфер обмена"] = "Copy snapshot to clipboard",
        ["ПОВОРОТ И ОРИЕНТАЦИЯ"] = "ROTATION & ORIENTATION",
        ["Портретный режим"] = "Portrait mode",
        ["Вертикальное видео (90°/270°): вписывается в кадр 16:9 без искажений"] = "Vertical video (90°/270°): fitted into a 16:9 frame without distortion",
        ["ЗУМ И ОБЪЕКТИВ"] = "ZOOM & LENS",
        ["ФОКУС И ЭКСПОЗИЦИЯ"] = "FOCUS & EXPOSURE",
        ["Экспозиция (EV)"] = "Exposure (EV)",
        ["не поддерживается"] = "not supported",
        ["Сброс фокуса"] = "Reset focus",
        ["Клик по превью — фокус, двойной клик — сброс"] = "Click preview to focus, double-click to reset",
        ["Настройки…"] = "Settings…",
        ["Разрешение, кодек, оверлеи (время, имя, рамка, водяной знак, ч/б), трей, автозапуск"] = "Resolution, codec, overlays (clock, name, frame, watermark, B/W), tray, autostart, security, themes",
        ["Виртуальная камера не зарегистрирована. Запустите от имени администратора C:\\WiFiCam\\scripts\\install.ps1 — после этого «WiFiCam Virtual Camera» появится в Discord."] = "Virtual camera is not registered. Run C:\\WiFiCam\\scripts\\install.ps1 as administrator — after that “WiFiCam Virtual Camera” will appear in Discord.",
        ["В Discord: Настройки пользователя → Голос и видео → Камера → «WiFiCam Virtual Camera». Шторка: Ctrl+Alt+S."] = "In Discord: User Settings → Voice & Video → Camera → “WiFiCam Virtual Camera”. Shutter: Ctrl+Alt+S.",
        ["Запись"] = "Record",
        ["Стоп запись"] = "Stop recording",
        ["Записать видео (с оверлеями) в MJPEG AVI: папка «Видео\\WiFiCam», 1280×720, 30 к/с"] = "Record video (with overlays) to MJPEG AVI: Videos\\WiFiCam folder, 1280×720, 30 fps",
        ["Начать запись"] = "Start recording",
        ["Остановить запись"] = "Stop recording",

        // ---- Общие динамические строки главного окна ----
        ["Найдено устройств: {0}"] = "Devices found: {0}",
        ["телефон"] = "phone",
        ["Подключение…"] = "Connecting…",
        ["Подключение к «{0}»…"] = "Connecting to “{0}”…",
        ["Пауза (экономия батареи)"] = "Paused (battery saver)",
        ["Трансляция приостановлена настройками экономии батареи."] = "Streaming is paused by battery saver settings.",
        ["{0} — трансляция приостановлена."] = "{0} — streaming paused.",
        ["Трансляция"] = "Streaming",
        ["основная"] = "back",
        ["фронтальная"] = "front",
        ["Камера: {0} · {1}×{2} · {3} к/с"] = "Camera: {0} · {1}×{2} · {3} fps",
        [" · экономия батареи"] = " · battery saver",
        [" · защищено (AES-256-GCM)"] = " · secured (AES-256-GCM)",
        ["Подключено"] = "Connected",
        ["Ожидание видеопотока…"] = "Waiting for video…",
        ["Ошибка камеры на телефоне: {0}"] = "Phone camera error: {0}",
        ["Переподключение…"] = "Reconnecting…",
        ["Повторное подключение…"] = "Reconnecting…",
        ["{0}. Повторное подключение…"] = "{0}. Reconnecting…",
        ["Ожидание телефона"] = "Waiting for phone",
        ["Телефон «{0}» не найден в сети. Запустите приложение WiFiCam на телефоне (тот же Wi-Fi)."] = "Phone “{0}” was not found on the network. Start WiFiCam on the phone (same Wi-Fi).",
        ["Запустите приложение WiFiCam на телефоне в той же Wi-Fi сети — телефон появится в списке."] = "Start WiFiCam on the phone in the same Wi-Fi network — the phone will appear in the list.",
        ["Выберите телефон из списка и нажмите «Подключиться»."] = "Select a phone from the list and click “Connect”.",
        ["{0}×{1} · {2} к/с"] = "{0}×{1} · {2} fps",

        // ---- Статистика ----
        ["FPS: {0}  ·  Битрейт: {1} Мбит/с  ·  Задержка: {2} мс  ·  Потери: {3}%  ·  Цель: {4} Мбит/с ({5})"] = "FPS: {0}  ·  Bitrate: {1} Mbps  ·  Latency: {2} ms  ·  Loss: {3}%  ·  Target: {4} Mbps ({5})",

        // ---- Снимок ----
        ["Нет кадра"] = "No frame",
        ["Скопировано ✓"] = "Copied ✓",
        ["Буфер занят"] = "Clipboard busy",
        ["Ошибка"] = "Error",

        // ---- Трей ----
        ["Открыть WiFiCam"] = "Open WiFiCam",
        ["Выход"] = "Exit",
        ["Приложение свёрнуто в трей и продолжает работать. Выход — через меню значка в трее."] = "The app is minimized to the tray and keeps running. Use the tray menu to exit.",
        ["запись"] = "recording",
        ["шторка"] = "shutter",
        ["пауза"] = "paused",
        ["Запись сохранена: {0}"] = "Recording saved: {0}",

        // ---- Экономия батареи ----
        ["лёгкий нагрев"] = "light heating",
        ["умеренный нагрев"] = "moderate heating",
        ["сильный перегрев"] = "severe overheating",
        ["критический перегрев"] = "critical overheating",
        ["аварийный перегрев"] = "emergency overheating",
        ["отключение из-за перегрева"] = "thermal shutdown",
        ["норма"] = "normal",
        ["Низкий заряд: {0}% (порог {1}%)"] = "Low battery: {0}% (threshold {1}%)",
        ["Перегрев: {0} °C (порог {1} °C)"] = "Overheating: {0} °C (threshold {1} °C)",
        ["Перегрев: {0} °C, {1}"] = "Overheating: {0} °C, {1}",
        ["Перегрев: {0}"] = "Overheating: {0}",
        ["снижено качество (720p30 H.264, 2.5 Мбит/с)"] = "reduced quality (720p30 H.264, 2.5 Mbps)",
        ["трансляция приостановлена"] = "streaming paused",
        ["только предупреждение"] = "warning only",
        ["обычный"] = "normal",

        // ---- Безопасность / звук в главном окне ----
        ["Нет подключения."] = "Not connected.",
        ["Текущее соединение защищено: AES-256-GCM."] = "Current connection is secured: AES-256-GCM.",
        ["Текущее соединение не защищено — поток передаётся открыто."] = "Current connection is not secured — the stream is sent in plaintext.",

        // ---- Обновления ----
        ["Проверка обновлений…"] = "Checking for updates…",
        ["Автообновление выключено"] = "Auto-update is off",
        ["Доступна новая версия {0}"] = "New version available: {0}",
        ["У вас последняя версия ({0})"] = "You have the latest version ({0})",
        ["Не удалось определить версию последнего релиза"] = "Could not determine the latest release version",
        ["Не удалось проверить обновления: {0}"] = "Could not check for updates: {0}",

        // ---- Темы ----
        ["Стандартная тёмная"] = "Standard Dark",
        ["Текущая тема WiFiCam — тёмный графит и синий акцент"] = "The classic WiFiCam theme — dark graphite with a blue accent",
        ["Корпоративный синий"] = "Corporate Blue",
        ["Глубокий тёмно-синий с ярким деловым акцентом"] = "Deep navy blue with a vivid business accent",
        ["Чистый монохром"] = "Pure Monochrome",
        ["Контрастный чёрно-белый интерфейс без цвета"] = "High-contrast black-and-white interface without color",
        ["Тёплый песочный"] = "Warm Sand",
        ["Светлая тема: кремовый песок, тёплый коричневый и янтарный акцент"] = "Light theme: creamy sand, warm brown and an amber accent",
        ["Свежий мятно-бирюзовый"] = "Fresh Mint & Teal",
        ["Светлая тема: прохладная мята и бирюзовый акцент"] = "Light theme: cool mint with a teal accent",
        ["Лавандовый пастельный"] = "Pastel Lavender",
        ["Светлая тема: пастельная лаванда и фиолетовый акцент"] = "Light theme: pastel lavender with a violet accent",

        // ---- Настройки: статические строки XAML ----
        ["Настройки — WiFiCam"] = "Settings — WiFiCam",
        ["Общие"] = "General",
        ["Оверлеи"] = "Overlays",
        ["Экономия батареи"] = "Battery saver",
        ["Звук"] = "Sound",
        ["Обновления"] = "Updates",
        ["Локализация"] = "Language",
        ["Темы"] = "Themes",
        ["Закрыть"] = "Close",
        ["ИЗОБРАЖЕНИЕ И СЕТЬ"] = "VIDEO & NETWORK",
        ["Разрешение"] = "Resolution",
        ["1920×1080, 30 к/с"] = "1920×1080, 30 fps",
        ["1280×720, 30 к/с"] = "1280×720, 30 fps",
        ["1280×720, 60 к/с"] = "1280×720, 60 fps",
        ["Кодек"] = "Codec",
        ["Совместимость со всеми устройствами"] = "Compatible with all devices",
        ["Меньше трафика при том же качестве (если телефон поддерживает)"] = "Less traffic at the same quality (if the phone supports it)",
        ["Адаптивный битрейт под Wi-Fi (авто-снижение при просадке)"] = "Adaptive bitrate for Wi-Fi (auto-reduce on drops)",
        ["Смена разрешения/кодека применяется с переподключением к телефону."] = "Changing resolution/codec reconnects to the phone.",
        ["БЕЗОПАСНОСТЬ СОЕДИНЕНИЯ"] = "CONNECTION SECURITY",
        ["Требовать пароль и шифровать поток (AES-256-GCM)"] = "Require password and encrypt the stream (AES-256-GCM)",
        ["Пароль для подключения (должен совпадать с паролем в приложении WiFiCam на телефоне)"] = "Connection password (must match the password in the WiFiCam app on the phone)",
        ["Показать"] = "Show",
        ["КАМЕРА И ЗЕРКАЛО"] = "CAMERA & MIRROR",
        ["Камера при запуске"] = "Camera at startup",
        ["Зеркало по умолчанию (при переключении камеры)"] = "Default mirror (when switching camera)",
        ["ПРИЛОЖЕНИЕ"] = "APPLICATION",
        ["Сворачивать в трей при закрытии окна"] = "Minimize to tray when closing the window",
        ["Автозапуск с Windows (свёрнутым в трей)"] = "Start with Windows (minimized to tray)",
        ["Полный выход из приложения — «Выход» в меню значка в трее. Шторка: Ctrl+Alt+S (работает и когда окно свёрнуто). Снимок в буфер и переключение шторки также доступны из меню трея."] = "To fully exit the app, use “Exit” in the tray menu. Shutter: Ctrl+Alt+S (also works when the window is minimized). Copy snapshot and shutter toggle are also available from the tray menu.",
        ["ВРЕМЯ И ДАТА (С КОМПЬЮТЕРА)"] = "TIME & DATE (FROM PC)",
        ["Выкл"] = "Off",
        ["Только время"] = "Time only",
        ["Только дата"] = "Date only",
        ["Дата и время"] = "Date and time",
        ["ИМЯ, ФАМИЛИЯ, ДОЛЖНОСТЬ"] = "NAME, SURNAME, TITLE",
        ["Имя"] = "Name",
        ["Фамилия"] = "Surname",
        ["Должность"] = "Title",
        ["Положение блока (X/Y, % кадра)"] = "Block position (X/Y, % of frame)",
        ["РАМКА"] = "FRAME",
        ["Нет"] = "None",
        ["Тонкая линия"] = "Thin line",
        ["Двойная линия"] = "Double line",
        ["Уголки"] = "Corners",
        ["Своя рамка (PNG)…"] = "Custom frame (PNG)…",
        ["Выбрать PNG…"] = "Choose PNG…",
        ["файл не выбран"] = "no file selected",
        ["Своя рамка — PNG с прозрачностью, растягивается на весь кадр."] = "Custom frame — a PNG with transparency, stretched to the whole frame.",
        ["ВОДЯНОЙ ЗНАК"] = "WATERMARK",
        ["Картинка (PNG)"] = "Image (PNG)",
        ["Ширина"] = "Width",
        ["Надпись"] = "Text",
        ["ЧЁРНО-БЕЛОЕ ИЗОБРАЖЕНИЕ"] = "BLACK & WHITE",
        ["Ч/Б — чёрно-белое изображение"] = "B/W — black-and-white image",
        ["Предпросмотр — как в виртуальной камере (Discord)"] = "Preview — same as the virtual camera (Discord)",
        ["Оверлеи рисуются на ПК поверх кадра и попадают в превью, виртуальную камеру и снимок. Изменения применяются сразу; при включённой шторке оверлеи не показываются."] = "Overlays are drawn on the PC on top of the frame and appear in the preview, virtual camera and snapshots. Changes apply immediately; overlays are hidden while the shutter is on.",
        ["Координаты X/Y — положение элемента в процентах от ширины/высоты кадра (0% — левый/верхний край)."] = "X/Y coordinates — element position as a percentage of frame width/height (0% — left/top edge).",

        // ---- Шторка: надпись, таймер, фон (вкладка «Шторка») ----
        ["НАДПИСЬ НА ЭКРАНЕ ШТОРКИ"] = "TEXT ON THE SHUTTER SCREEN",
        ["Текст показывается в превью, виртуальной камере, снимке и записи, пока шторка включена. Можно несколько строк. Если оставить поле пустым и не включать таймер и фон, шторка будет чёрным кадром, как раньше."] = "The text is shown in the preview, virtual camera, snapshots and recordings while the shutter is on. Multiple lines are supported. If you leave it empty and do not enable the timer or a background, the shutter stays a black frame as before.",
        ["ТАЙМЕР"] = "TIMER",
        ["Показывать таймер — сколько времени прошло с открытия шторки"] = "Show a timer — how long the shutter has been open",
        ["Таймер запускается заново при каждом включении шторки и отображается в формате ЧЧ:ММ:СС."] = "The timer restarts every time the shutter is turned on and is shown as HH:MM:SS.",
        ["ФОН ЭКРАНА ШТОРКИ"] = "SHUTTER BACKGROUND",
        ["Выбрать картинку…"] = "Choose image…",
        ["Убрать фон"] = "Remove background",
        ["Как разместить картинку"] = "How to fit the image",
        ["Заполнить кадр (обрезать края)"] = "Fill the frame (crop edges)",
        ["Вписать целиком (чёрные поля)"] = "Fit entirely (black bars)",
        ["Поддерживаются PNG, JPG, BMP, GIF. Прозрачные участки PNG будут чёрными. Картинка масштабируется на весь кадр с сохранением пропорций."] = "PNG, JPG, BMP and GIF are supported. Transparent areas of a PNG become black. The image is scaled to the whole frame while keeping its aspect ratio.",
        ["Экран шторки заменяет кадр с камеры, пока шторка включена. Оверлеи, зеркало и поворот на него не действуют. Изменения применяются сразу."] = "The shutter screen replaces the camera frame while the shutter is on. Overlays, mirror and rotation do not apply to it. Changes are applied immediately.",
        ["Пока шторка выключена, предпросмотр показывает, как будет выглядеть экран при включении; таймер в нём — 00:00:00."] = "While the shutter is off, the preview shows how the screen will look when enabled; its timer reads 00:00:00.",
        ["Выберите картинку для фона шторки"] = "Choose a background image for the shutter",
        ["Изображения (*.png;*.jpg;*.jpeg;*.bmp;*.gif)|*.png;*.jpg;*.jpeg;*.bmp;*.gif|Все файлы (*.*)|*.*"] = "Images (*.png;*.jpg;*.jpeg;*.bmp;*.gif)|*.png;*.jpg;*.jpeg;*.bmp;*.gif|All files (*.*)|*.*",
        ["Приватная шторка: экран-заглушка в виртуальную камеру ({0}). Надпись, таймер и фон — в «Настройки… → Шторка»."] = "Privacy shutter: cover screen to the virtual camera ({0}). Text, timer and background are in “Settings… → Shutter”.",
        ["Приватная шторка: экран-заглушка в виртуальную камеру. Надпись, таймер и фон — в «Настройки… → Шторка»."] = "Privacy shutter: cover screen to the virtual camera. Text, timer and background are in “Settings… → Shutter”.",

        // ---- Шторка: сигналограмма голоса с микрофона ----
        ["СИГНАЛОГРАММА ГОЛОСА"] = "VOICE VISUALIZER",
        ["Показывать сигналограмму голоса (визуализацию звука с микрофона)"] = "Show the voice visualizer (microphone audio visualizer)",
        ["Микрофон"] = "Microphone",
        ["Обновить"] = "Refresh",
        ["Микрофоны не найдены"] = "No microphones found",
        ["Сигнал берётся с выбранного микрофона ПК; визуализация отображается на экране шторки и в предпросмотре."] = "Audio is captured from the selected PC microphone; the visualizer is shown on the shutter screen and in the preview.",
        ["Вид сигналограммы"] = "Visualizer style",
        ["Спектр"] = "Spectrum",
        ["Волна"] = "Wave",
        ["Пульс"] = "Pulse",
        ["Спектр — столбики по частотам; Волна — осциллограмма; Пульс — радиальные столбики по кругу."] = "Spectrum — frequency bars; Wave — oscilloscope line; Pulse — radial bars in a circle.",
        ["Полупрозрачная тёмная подложка под сигналограммой"] = "Translucent dark backdrop behind the visualizer",
        ["Цвета сигналограммы"] = "Visualizer colors",
        ["Верхний цвет"] = "Top color",
        ["Нижний цвет"] = "Bottom color",
        ["Цвет волны"] = "Wave color",
        ["Цвет свечения"] = "Glow color",
        ["Цвет 1"] = "Color 1",
        ["Цвет 2"] = "Color 2",
        ["Нажмите, чтобы выбрать цвет"] = "Click to choose a color",

        // ---- Рисование жестами ----
        ["Рисование"] = "Drawing",
        ["Очистить"] = "Clear",
        ["Очистить всё"] = "Clear all",
        ["Очистить рисунок"] = "Clear drawing",
        ["Рисовать жестами: поднимите указательный палец — линия идёт за кончиком, кулак или открытая ладонь — пауза. В режиме «По точкам» наведите палец и подержите неподвижно, затем переведите и снова подержите. Настройки — в «Настройки… → Рисование»."] = "Draw with gestures: raise your index finger — a line follows its tip; a fist or open palm pauses drawing. In “Points” mode, point and hold still, then move and hold again. Settings are in “Settings… → Drawing”.",
        ["Включить рисование жестами"] = "Enable gesture drawing",
        ["Поднимите только указательный палец — линия рисуется за его кончиком; сожмите руку в кулак или откройте ладонь — рисование останавливается. В режиме «По точкам» наведите указательный палец и подержите неподвижно — появится точка; переведите палец и снова подержите — точки соединятся линией. Рука должна быть видна в кадре камеры; лучше при хорошем освещении."] = "Raise only your index finger — a line is drawn following its tip; make a fist or open your palm to pause. In “Points” mode, point with your index finger and hold still — a point appears; move your finger and hold again — the points are connected by a line. Your hand must be visible in the camera frame; good lighting helps.",
        ["Рисунок накладывается поверх видео: виден в превью, виртуальной камере, снимке и записи (при включённой шторке скрыт). Кисть распознаётся на ПК моделью MediaPipe Hands ~20–25 раз в секунду по чистому кадру камеры; первая загрузка модели занимает пару секунд."] = "The drawing is overlaid on the video: visible in the preview, virtual camera, snapshots and recordings (hidden while the shutter is on). The hand is recognized on the PC by the MediaPipe Hands model ~20–25 times per second using the clean camera frame; the first model load takes a couple of seconds.",
        ["РЕЖИМ, ЦВЕТ И ТОЛЩИНА"] = "MODE, COLOR AND THICKNESS",
        ["Режим рисования"] = "Drawing mode",
        ["Линия — рисовать указательным пальцем"] = "Line — draw with your index finger",
        ["По точкам — навести и подождать"] = "Points — point and dwell",
        ["Задержка наведения"] = "Dwell time",
        ["В предпросмотре виден живой кадр с рисунком и курсором руки; кольцо вокруг курсора показывает прогресс удержания в режиме «По точкам»."] = "The preview shows the live frame with the drawing and the hand cursor; the ring around the cursor shows the dwell progress in “Points” mode.",
        ["Рисовать жестами: соедините три пальца вместе — ставится точка; разведите пальцы, подвигайте рукой и снова соедините три пальца — появится линия. Настройки — в «Настройки… → Рисование»."] = "Draw with gestures: bring three fingers together to set a point; spread them, move your hand and bring three fingers together again to draw a line. Settings are in “Settings… → Drawing”.",
        ["РИСОВАНИЕ ЖЕСТАМИ"] = "GESTURE DRAWING",
        ["Включить рисование жестами (три пальца вместе)"] = "Enable gesture drawing (three fingers together)",
        ["Соедините три пальца вместе — в этом месте ставится точка. Затем разведите пальцы, подвигайте рукой и снова соедините три пальца — появится линия между точками. Рука должна быть видна в кадре камеры; лучше при хорошем освещении."] = "Bring three fingers together — a point is placed there. Then spread your fingers, move your hand and bring three fingers together again — a line appears between the points. Your hand must be visible in the camera frame; good lighting helps.",
        ["Рисунок накладывается поверх видео: виден в превью, виртуальной камере, снимке и записи (при включённой шторке скрыт). Кисть распознаётся на ПК моделью MediaPipe Hands ~10–15 раз в секунду; первая загрузка модели занимает пару секунд."] = "The drawing is overlaid on the video: visible in the preview, virtual camera, snapshots and recordings (hidden while the shutter is on). The hand is recognized on the PC by the MediaPipe Hands model ~10–15 times per second; the first model load takes a couple of seconds.",
        ["ЦВЕТ И ТОЛЩИНА"] = "COLOR AND THICKNESS",
        ["Цвет линии"] = "Line color",
        ["Толщина линии"] = "Line thickness",
        ["УПРАВЛЕНИЕ РИСУНКОМ"] = "DRAWING CONTROLS",
        ["Отменить последнюю линию"] = "Undo last line",
        ["Рисование выключено"] = "Drawing is off",
        ["Рисование выключено."] = "Drawing is off.",
        ["Загрузка модели…"] = "Loading model…",
        ["Модель загружена"] = "Model loaded",
        ["Рука не найдена"] = "Hand not found",
        ["Рука найдена"] = "Hand found",
        ["Ошибка модели распознавания рук"] = "Hand recognition model error",
        ["Линий: {0}"] = "Lines: {0}",
        ["В предпросмотре виден живой кадр с рисунком и курсором руки. Когда рисование включено, в главном окне также показываются точка-якорь и пунктир будущей линии."] = "The preview shows the live frame with the drawing and the hand cursor. When drawing is on, the main window also shows the anchor point and a dashed preview of the next line.",
        ["Положение и поворот"] = "Position and rotation",
        ["Размер"] = "Size",
        ["Поворот"] = "Rotation",
        ["Положение — центр сигналограммы в процентах кадра; размер — ширина в процентах ширины кадра; поворот — по часовой стрелке."] = "Position is the visualizer center as a percentage of the frame; size is its width as a percentage of frame width; rotation is clockwise.",

        // ---- Вкладка «Сигналограмма» (поверх обычного видео) ----
        ["Сигналограмма"] = "Visualizer",
        ["СИГНАЛОГРАММА ГОЛОСА ПОВЕРХ ВИДЕО"] = "VOICE VISUALIZER OVER VIDEO",
        ["Показывать сигналограмму голоса поверх видео с камеры"] = "Show the voice visualizer on top of the camera video",
        ["Сигналограмма накладывается поверх обычного кадра с камеры — в превью, виртуальной камере, снимке и записи (как оверлей). При включённой шторке показывается экран шторки со своей сигналограммой из вкладки «Шторка»."] = "The visualizer is drawn on top of the regular camera frame — in the preview, virtual camera, snapshots and recordings (like an overlay). While the shutter is on, the shutter screen with its own visualizer from the Shutter tab is shown.",
        ["МИКРОФОН"] = "MICROPHONE",
        ["Сигнал берётся с выбранного микрофона ПК; визуализация отображается на видео и в предпросмотре."] = "Audio is captured from the selected PC microphone; the visualizer is shown on the video and in the preview.",
        ["ВИД СИГНАЛОГРАММЫ"] = "VISUALIZER STYLE",
        ["При включённой шторке оверлеи и эта сигналограмма скрываются; на экране шторки используется своя сигналограмма (вкладка «Шторка»)."] = "While the shutter is on, overlays and this visualizer are hidden; the shutter screen uses its own visualizer (Shutter tab).",
        ["При включённой сигналограмме и подключённом телефоне предпросмотр показывает её поверх живого кадра с камеры. Если сигналограмма выключена или телефон не подключён — она показывается на тёмном фоне."] = "With the visualizer enabled and a phone connected, the preview shows it over the live camera frame. If the visualizer is off or no phone is connected, it is shown on a dark background.",

        ["ЭКОНОМИЯ БАТАРЕИ И ЗАЩИТА ОТ ПЕРЕГРЕВА"] = "BATTERY SAVER & OVERHEAT PROTECTION",
        ["Реагировать на низкий заряд и перегрев телефона"] = "React to low phone battery and overheating",
        ["Телефон сообщает заряд, зарядку, температуру батареи и тепловой статус Android (нужна версия приложения на телефоне 1.4.0). Действия выполняются на ПК автоматически; когда заряд и температура восстановятся, обычный режим вернётся сам."] = "The phone reports its battery level, charging state, battery temperature and Android thermal status (phone app 1.4.0 or newer is required). Actions are applied on the PC automatically; the normal mode returns once the battery and temperature recover.",
        ["НИЗКИЙ ЗАРЯД БАТАРЕИ"] = "LOW BATTERY",
        ["Порог"] = "Threshold",
        ["Действие при низком заряде"] = "Action on low battery",
        ["Только предупредить (показать предупреждение в окне)"] = "Warn only (show a warning in the window)",
        ["Снизить качество: 720p30, H.264, 2.5 Мбит/с"] = "Reduce quality: 720p30, H.264, 2.5 Mbps",
        ["Приостановить трансляцию (камера и микрофон выключаются)"] = "Pause streaming (camera and microphone are turned off)",
        ["Не экономить, пока телефон заряжается"] = "Do not save battery while the phone is charging",
        ["ПЕРЕГРЕВ ТЕЛЕФОНА"] = "PHONE OVERHEATING",
        ["Действие при перегреве"] = "Action on overheating",
        ["Перегрев определяется по температуре батареи выше порога или по тепловому статусу Android «сильный перегрев» и выше. «Снизить качество» переподключает поток в 720p30 H.264 (2.5 Мбит/с) с возвратом к вашим настройкам после восстановления. «Приостановить» выключает камеру и микрофон на телефоне (команда set_paused), соединение сохраняется."] = "Overheating is detected when the battery temperature exceeds the threshold or the Android thermal status is “severe” or higher. “Reduce quality” reconnects at 720p30 H.264 (2.5 Mbps) and restores your settings afterwards. “Pause” turns off the phone camera and microphone (set_paused command) while keeping the connection.",
        ["СОСТОЯНИЕ ТЕЛЕФОНА СЕЙЧАС"] = "PHONE STATUS NOW",
        ["Нет данных: телефон не подключён."] = "No data: phone is not connected.",
        ["ВИРТУАЛЬНЫЙ МИКРОФОН «WiFiCam Virtual Microphone»"] = "VIRTUAL MICROPHONE “WiFiCam Virtual Microphone”",
        ["Звук с микрофона телефона кодируется в AAC-LC (48 кГц, моно, 64 кбит/с), идёт по тому же TCP-соединению и отдаётся на ПК как аудио-устройство DirectShow «WiFiCam Virtual Microphone». Оно доступно DirectShow-приложениям (ffmpeg и др.)."] = "Phone microphone audio is encoded as AAC-LC (48 kHz, mono, 64 kbps), sent over the same TCP connection and exposed on the PC as the DirectShow audio device “WiFiCam Virtual Microphone”. It is available to DirectShow applications (ffmpeg, etc.).",
        ["Передавать звук с телефона"] = "Send phone audio",
        ["Источник звука"] = "Audio source",
        ["Микрофон телефона"] = "Phone microphone",
        ["Микрофон + системный звук телефона (Android 10+, нужно разрешение на телефоне)"] = "Phone microphone + system audio (Android 10+, permission required on the phone)",
        ["Mute — выключить микрофон"] = "Mute — turn off microphone",
        ["−∞ дБ"] = "−∞ dB",
        ["ГДЕ ВЫБРАТЬ МИКРОФОН"] = "WHERE TO SELECT THE MICROPHONE",
        ["DirectShow-приложения (ffmpeg, OBS через DirectShow-источник и др.) видят «WiFiCam Virtual Microphone». Discord и браузеры на Chromium перечисляют только системные микрофоны Windows (WASAPI), поэтому в списке микрофонов Discord это устройство не появится без отдельного виртуального аудиодрайвера (например, VB-CABLE). Видео в Discord работает как обычно — через «WiFiCam Virtual Camera»."] = "DirectShow applications (ffmpeg, OBS via a DirectShow source, etc.) see “WiFiCam Virtual Microphone”. Discord and Chromium-based browsers list only Windows system microphones (WASAPI), so this device will not appear in Discord's microphone list without a separate virtual audio driver (for example, VB-CABLE). Video in Discord works as usual via “WiFiCam Virtual Camera”.",
        ["Mute выключает микрофон на телефоне (экономия батареи) и мгновенно замолкает виртуальный микрофон на ПК. Источник «микрофон + системный звук» требует на телефоне разрешения Android на захват звука; без разрешения используется только микрофон."] = "Mute turns off the phone microphone (saving battery) and instantly silences the virtual microphone on the PC. The “microphone + system audio” source requires Android audio-capture permission on the phone; without it only the microphone is used.",
        ["ОБНОВЛЕНИЯ"] = "UPDATES",
        ["Автообновление — автоматически проверять новые версии при запуске"] = "Auto-update — check for new versions at startup",
        ["Версия программы"] = "Program version",
        ["Проверить обновления"] = "Check for updates",
        ["Открыть релиз на GitHub →"] = "Open the release on GitHub →",
        ["Исходный код, релизы и история изменений. Автообновление проверяет последний релиз на GitHub и сообщает о новой версии; скачивание и установка выполняются из релиза (ZIP для Windows, APK для Android)."] = "Source code, releases and changelog. Auto-update checks the latest GitHub release and notifies you about a new version; downloading and installation are done from the release (ZIP for Windows, APK for Android).",
        ["ЯЗЫК ИНТЕРФЕЙСА"] = "INTERFACE LANGUAGE",
        ["Язык"] = "Language",
        ["Сейчас доступен только русский язык. Выбор языка сохраняется в настройках; другие языки можно добавить позже."] = "Choose the interface language (Russian / English). The selection is saved in settings and applies immediately to open windows.",
        ["Выберите язык интерфейса (русский / английский). Выбор сохраняется в настройках и применяется сразу ко всем открытым окнам."] = "Choose the interface language (Russian / English). The selection is saved in settings and applies immediately to all open windows.",
        ["ТЕМА ОФОРМЛЕНИЯ"] = "APPEARANCE THEME",
        ["Выберите цветовую схему интерфейса. Тема применяется сразу ко всем окнам и сохраняется в настройках."] = "Choose a color scheme. The theme applies immediately to all windows and is saved in settings.",

        // ---- Настройки: динамические строки ----
        ["Поток видео, звука и команды шифруются (AES-256-GCM), подключение без пароля отклоняется телефоном. Изменения применяются при следующем подключении."] = "Video, audio and commands are encrypted (AES-256-GCM); the phone rejects connections without the password. Changes apply on the next connection.",
        ["Шифрование выключено — поток передаётся открыто. Пароль сохранён для следующего включения."] = "Encryption is off — the stream is sent in plaintext. The password is kept for the next time you enable it.",
        ["Шифрование выключено. Для общих Wi-Fi сетей задайте пароль (не короче 4 символов), включите защиту и укажите тот же пароль в приложении WiFiCam на телефоне."] = "Encryption is off. For shared Wi-Fi networks, set a password (at least 4 characters), enable protection and enter the same password in the WiFiCam app on the phone.",
        ["Для включения шифрования задайте пароль не короче 4 символов."] = "To enable encryption, set a password of at least 4 characters.",
        ["Выберите PNG-рамку (с прозрачностью)"] = "Choose a PNG frame (with transparency)",
        ["Выберите PNG для водяного знака"] = "Choose a PNG watermark",
        ["PNG изображения (*.png)|*.png"] = "PNG images (*.png)|*.png",
        ["Телефон не присылает данные о питании (нужна версия приложения на телефоне 1.4.0)."] = "The phone does not report power data (phone app 1.4.0 or newer is required).",
        ["Экономия батареи выключена."] = "Battery saver is disabled.",
        ["Заряд: {0}%"] = "Battery: {0}%",
        ["Заряд: —"] = "Battery: —",
        ["на зарядке"] = "charging",
        ["не заряжается"] = "not charging",
        ["Температура батареи: {0:0.0} °C"] = "Battery temperature: {0:0.0} °C",
        ["Температура: —"] = "Temperature: —",
        ["Тепловой статус: {0}"] = "Thermal status: {0}",
        ["Режим: {0}."] = "Mode: {0}.",
        ["Причина: {0}."] = "Reason: {0}.",
        ["Порог сработал: действует правило из настроек выше."] = "Threshold triggered: the rule configured above is active.",
        ["Mute"] = "Mute",
        ["{0:0.0} дБ"] = "{0:0.0} dB",
        ["Передача звука выключена: телефон не присылает звук, виртуальный микрофон отдаёт тишину."] = "Audio transfer is off: the phone sends no audio, the virtual microphone outputs silence.",
        ["Mute включён: микрофон на телефоне выключен, виртуальный микрофон на ПК молчит."] = "Mute is on: the phone microphone is off and the virtual microphone on the PC is silent.",
        ["Телефон не подключён."] = "Phone is not connected.",
        ["микрофон + системный звук"] = "microphone + system audio",
        ["микрофон"] = "microphone",
        ["Телефон передаёт звук ({0}). {1}"] = "The phone is sending audio ({0}). {1}",
        ["AAC-декодер работает, PCM идёт в виртуальный микрофон."] = "AAC decoder is running, PCM goes to the virtual microphone.",
        ["Ожидание AUDIO_CONFIG…"] = "Waiting for AUDIO_CONFIG…",
        ["Телефон не может передавать звук: на телефоне нет разрешения на микрофон или установлена старая версия WiFiCam (нужна 1.4.0)."] = "The phone cannot send audio: microphone permission is missing or an old WiFiCam version is installed on the phone (1.4.0+ is required).",
        ["Ожидание звука от телефона…"] = "Waiting for audio from the phone…",
        ["Телефон: {0}."] = "Phone: {0}.",
        ["Запрошенный источник пока недоступен — используется то, что указано в статусе телефона."] = "The requested source is not available yet — using the one reported by the phone.",
        ["Виртуальный микрофон зарегистрирован в системе: DirectShow-устройство «WiFiCam Virtual Microphone» (видно ffmpeg и DirectShow-приложениям)."] = "Virtual microphone is registered: DirectShow device “WiFiCam Virtual Microphone” (visible to ffmpeg and DirectShow applications).",
        ["Виртуальный микрофон не зарегистрирован в системе. Запустите install.cmd из релизного архива (или regsvr32 WiFiCamVirtualMic.dll от администратора)."] = "Virtual microphone is not registered. Run install.cmd from the release archive (or regsvr32 WiFiCamVirtualMic.dll as administrator).",
        ["Не удалось открыть ссылку: {0}"] = "Could not open the link: {0}",
        ["✓ Выбрана"] = "✓ Selected",
        ["Нажмите, чтобы применить"] = "Click to apply",

        // ---- Ошибки и статусы StreamClient ----
        ["телефон не отвечает"] = "phone is not responding",
        ["Для шифрования задайте пароль не короче 4 символов"] = "Set a password of at least 4 characters to enable encryption",
        ["Телефон отклонил подключение"] = "Phone rejected the connection",
        ["Телефон не поддерживает шифрование потока (нужна версия WiFiCam 1.6.0 на телефоне)"] = "The phone does not support stream encryption (WiFiCam 1.6.0 or newer is required on the phone)",
        ["Некорректный ответ телефона при установке шифрования"] = "Invalid phone response during encryption setup",
        ["Неверный пароль: телефон не подтвердил ключ шифрования"] = "Wrong password: the phone did not confirm the encryption key",
        ["Телефон закрыл соединение при установке шифрования: проверьте пароль и что на телефоне WiFiCam 1.6.0 с заданным паролем."] = "The phone closed the connection during encryption setup: check the password and that WiFiCam 1.6.0 with a configured password is running on the phone.",
        ["Не удалось установить защищённое соединение (таймаут или обрыв): {0}"] = "Could not establish a secure connection (timeout or disconnect): {0}",
        ["Ошибка установки защищённого соединения: {0}"] = "Secure connection setup error: {0}",
        ["Нет потока"] = "No stream",
        ["Нет соединения"] = "Not connected",
        ["Некорректный размер пакета"] = "Invalid packet size",
        ["Ошибка отправки команды: {0}"] = "Failed to send command: {0}",
        ["Соединение закрыто"] = "Connection closed",
        ["Ошибка на телефоне"] = "Phone error",
        ["Телефон закрыл соединение"] = "Phone closed the connection",
        ["Обрыв связи: {0}"] = "Connection lost: {0}",
        ["Ошибка расшифровки потока (неверный пароль или повреждённые данные)"] = "Stream decryption error (wrong password or corrupted data)",
        ["Требуется пароль для подключения"] = "Password is required to connect",
        ["На телефоне не задан пароль доступа — задайте пароль в приложении WiFiCam"] = "No access password is set on the phone — set it in the WiFiCam app",
        ["Неверный пароль для подключения"] = "Wrong connection password",
        ["Ошибка установки шифрования"] = "Encryption setup error",
        ["Ожидался ответ аутентификации"] = "Authentication response expected",
        ["Некорректные параметры шифрования"] = "Invalid encryption parameters",
    };
}
