namespace WiFiCam.Models;

public sealed class PhoneDevice
{
    public string Id { get; init; } = "";
    public string Name { get; init; } = "";
    public string Ip { get; init; } = "";
    public int Port { get; init; } = 45891;
    public DateTime LastSeenUtc { get; init; }

    public override string ToString() => Name;
}

/// <summary>Сообщение STATUS (0x03) от телефона.</summary>
public sealed class StreamStatusDto
{
    public string? State { get; set; }
    public string? Camera { get; set; }
    public int Width { get; set; }
    public int Height { get; set; }
    public int Rotation { get; set; }
    public string? Error { get; set; }

    // Фонарик: старые версии телефона эти поля не присылают — тогда остаётся null
    public bool? Torch { get; set; }
    public bool? TorchAvailable { get; set; }

    // Фокус/экспозиция (необязательные поля: старые версии телефона их не присылают → null).
    public bool? FocusSupported { get; set; }
    public double? Exposure { get; set; }
    public double? ExposureMin { get; set; }
    public double? ExposureMax { get; set; }
    public double? ExposureStep { get; set; }

    // Зум относительно основного объектива 1× (0.5 — ультраширик, 2/3 — телевик или цифровой кроп).
    // null — старый протокол без полей зума.
    public double? Zoom { get; set; }
    public double? ZoomMin { get; set; }
    public double? ZoomMax { get; set; }

    // Питание и тепловое состояние телефона (необязательные поля STATUS; null — старый телефон).
    public int? Battery { get; set; }         // заряд, %
    public bool? Charging { get; set; }       // подключена ли зарядка
    public double? BatteryTemp { get; set; }  // температура батареи, °C
    public string? Thermal { get; set; }      // none|light|moderate|severe|critical|emergency|shutdown
    public bool? Paused { get; set; }         // трансляция приостановлена (экономия батареи)

    // Звук (необязательные поля STATUS).
    public bool? AudioActive { get; set; }    // телефон сейчас шлёт AUDIO-пакеты
    public string? AudioSource { get; set; }  // фактический источник: mic|mic_system
    public bool? AudioSupported { get; set; } // есть ли разрешение/кодек для звука
    public string? AudioNote { get; set; }    // пояснение (например, «нет разрешения на системный звук»)
}

/// <summary>Параметры, передаваемые телефону в HELLO. Codec: "h264" или "hevc".</summary>
public sealed record HelloConfig(int Width, int Height, int Fps, int Bitrate, string Camera, string Codec = "h264");
