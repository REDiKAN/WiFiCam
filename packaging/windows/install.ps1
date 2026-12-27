# Установка WiFiCam (Windows x64): копирует приложение в Program Files, регистрирует виртуальную камеру
# «WiFiCam Virtual Camera», создаёт ярлык в меню «Пуск». Запускать от имени администратора (install.cmd делает это сам).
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

    # Убираем файлы прошлой версии (кроме DLL виртуальной камеры: она может быть загружена другими программами).
    Get-ChildItem $target -File -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -notlike 'WiFiCamVirtualCam*.dll' } |
        ForEach-Object {
            try { Remove-Item $_.FullName -Force -ErrorAction Stop } catch { }
        }

    # Копируем все файлы приложения из архива (включая runtime .NET — сборка self-contained).
    $service = @('install.ps1', 'uninstall.ps1', 'install.cmd', 'uninstall.cmd', 'README.txt', 'LICENSE', 'WiFiCamVirtualCam.dll')
    Get-ChildItem $src -File | Where-Object { $service -notcontains $_.Name } | ForEach-Object {
        Copy-Item $_.FullName (Join-Path $target $_.Name) -Force
    }

    # Виртуальная камера: если старая DLL загружена другим процессом (Discord, NVIDIA Broadcast и т.п.),
    # кладём новую рядом под уникальным именем и регистрируем её.
    $dllName = 'WiFiCamVirtualCam.dll'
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
        $dllName = "WiFiCamVirtualCam_$(Get-Date -Format 'yyyyMMdd_HHmmss').dll"
        $dllPath = Join-Path $target $dllName
        Write-Host "Прежняя DLL загружена другим процессом — новые файлы: $dllName"
    }
    Copy-Item (Join-Path $src 'WiFiCamVirtualCam.dll') $dllPath -Force

    $p = Start-Process -FilePath "$env:SystemRoot\System32\regsvr32.exe" -ArgumentList '/s', "`"$dllPath`"" -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "Не удалось зарегистрировать виртуальную камеру (regsvr32, код $($p.ExitCode))." }

    $key = 'Registry::HKEY_CLASSES_ROOT\CLSID\{860BB310-5D01-11d0-BD3B-00A0C911CE86}\Instance\{8E1B7C4A-6D2F-4A93-B5C8-1F7E9D3A2B64}'
    if (-not (Test-Path $key)) { throw 'Виртуальная камера не появилась в реестре.' }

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
    Write-Host ''
    Write-Host 'Если Discord был открыт — полностью закройте его (включая значок в трее) и запустите снова.'
    Write-Host 'В Discord: Настройки пользователя -> Голос и видео -> Камера -> WiFiCam Virtual Camera.'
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
