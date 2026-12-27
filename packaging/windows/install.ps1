# Установка WiFiCam (Windows x64): копирует приложение в Program Files, регистрирует виртуальную камеру
# «WiFiCam Virtual Camera» и виртуальный микрофон «WiFiCam Virtual Microphone», создаёт ярлык в меню «Пуск».
# Запускать от имени администратора (install.cmd делает это сам).
param([switch]$NoPause)

$ErrorActionPreference = 'Stop'
$src = $PSScriptRoot

try {
    $principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Нужны права администратора: запустите install.cmd (или PowerShell от имени администратора).'
    }

    $target = Join-Path $env:ProgramFiles 'WiFiCam'
    Get-Process WiFiCam -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep -Milliseconds 500
    New-Item -ItemType Directory -Force -Path $target | Out-Null

    # Убираем файлы прошлой версии (кроме DLL фильтров: они могут быть загружены другими программами).
    Get-ChildItem $target -File -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -notlike 'WiFiCamVirtualCam*.dll' -and $_.Name -notlike 'WiFiCamVirtualMic*.dll' } |
        ForEach-Object {
            try { Remove-Item $_.FullName -Force -ErrorAction Stop } catch { }
        }

    # Копируем все файлы приложения из архива (включая runtime .NET — сборка self-contained).
    $service = @('install.ps1', 'uninstall.ps1', 'install.cmd', 'uninstall.cmd', 'README.txt', 'LICENSE', 'WiFiCamVirtualCam.dll', 'WiFiCamVirtualMic.dll')
    Get-ChildItem $src -File | Where-Object { $service -notcontains $_.Name } | ForEach-Object {
        Copy-Item $_.FullName (Join-Path $target $_.Name) -Force
    }

    # Фильтры DirectShow: если старая DLL загружена другим процессом (Discord, браузер и т.п.),
    # кладём новую рядом под уникальным именем и регистрируем её.
    $dshows = @(
        @{ Dll = 'WiFiCamVirtualCam.dll'; Title = 'виртуальную камеру';
           Key = 'Registry::HKEY_CLASSES_ROOT\CLSID\{860BB310-5D01-11d0-BD3B-00A0C911CE86}\Instance\{8E1B7C4A-6D2F-4A93-B5C8-1F7E9D3A2B64}' },
        @{ Dll = 'WiFiCamVirtualMic.dll'; Title = 'виртуальный микрофон';
           Key = 'Registry::HKEY_CLASSES_ROOT\CLSID\{33D9A762-90C8-11d0-BD43-00A0C911CE86}\Instance\{C7A1E5B2-3F4D-4B8E-9A6C-2D5E8F1B7C4A}' }
    )
    foreach ($d in $dshows) {
        $baseName = $d.Dll
        $dllName = $baseName
        $dllPath = Join-Path $target $dllName
        $needUnique = $false
        if (Test-Path $dllPath) {
            try {
                $fs = [System.IO.File]::Open($dllPath, 'Open', 'ReadWrite', 'None')
                $fs.Close()
            } catch {
                $needUnique = $true
            }
        }
        if ($needUnique) {
            $stem = [System.IO.Path]::GetFileNameWithoutExtension($baseName)
            $dllName = "${stem}_$(Get-Date -Format 'yyyyMMdd_HHmmss').dll"
            $dllPath = Join-Path $target $dllName
            Write-Host "Прежняя DLL загружена другим процессом — новый файл: $dllName"
        }
        Copy-Item (Join-Path $src $baseName) $dllPath -Force

        $p = Start-Process -FilePath "$env:SystemRoot\System32\regsvr32.exe" -ArgumentList '/s', "`"$dllPath`"" -Wait -PassThru
        if ($p.ExitCode -ne 0) { throw "Не удалось зарегистрировать $($d.Title) (regsvr32, код $($p.ExitCode))." }

        if (-not (Test-Path $d.Key)) { throw "Не удалось зарегистрировать $($d.Title) в реестре." }
    }

    $lnk = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\WiFiCam.lnk'
    $ws = New-Object -ComObject WScript.Shell
    $sc = $ws.CreateShortcut($lnk)
    $sc.TargetPath = Join-Path $target 'WiFiCam.exe'
    $sc.WorkingDirectory = $target
    $sc.Description = 'WiFiCam — камера телефона через Wi-Fi'
    $sc.Save()

    Write-Host ''
    Write-Host 'WiFiCam установлен.' -ForegroundColor Green
    Write-Host "  Приложение:        $(Join-Path $target 'WiFiCam.exe') (ярлык «WiFiCam» в меню «Пуск»)"
    Write-Host '  Виртуальная камера: WiFiCam Virtual Camera'
    Write-Host '  Виртуальный микрофон: WiFiCam Virtual Microphone'
    Write-Host ''
    Write-Host 'Если Discord был открыт — полностью закройте его (включая значок в трее) и запустите снова.'
    Write-Host 'В Discord: Настройки пользователя -> Голос и видео -> Камера -> WiFiCam Virtual Camera.'
    Write-Host 'Виртуальный микрофон WiFiCam Virtual Microphone — DirectShow-устройство (ffmpeg, DirectShow-приложения);'
    Write-Host 'Discord/Chromium перечисляют только системные микрофоны WASAPI — подробности в README.txt.'
    Write-Host 'Android-приложение: файл WiFiCam-*-android.apk из того же релиза (установить на телефон).'
} catch {
    Write-Host ''
    Write-Host "ОШИБКА: $($_.Exception.Message)" -ForegroundColor Red
} finally {
    if (-not $NoPause) {
        Write-Host ''
        Read-Host 'Нажмите Enter, чтобы закрыть окно' | Out-Null
    }
}
