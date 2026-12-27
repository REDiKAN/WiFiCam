# Устанавливает WiFiCam на ПК: копирует приложение в Program Files, регистрирует виртуальную камеру,
# создаёт ярлык в меню «Пуск». Запускать от имени администратора. Требуется dist (scripts\build-all.ps1).
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$dist = Join-Path $root 'dist\pc'
$srcExe = Join-Path $dist 'WiFiCam.exe'
$srcDll = Join-Path $dist 'WiFiCamVirtualCam.dll'
if (-not (Test-Path $srcExe) -or -not (Test-Path $srcDll)) {
    throw "Нет собранных файлов в $dist. Сначала запустите scripts\build-all.ps1"
}

$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Запустите этот скрипт от имени администратора.'
}

$target = Join-Path $env:ProgramFiles 'WiFiCam'
Get-Process WiFiCam -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 500
New-Item -ItemType Directory -Force -Path $target | Out-Null

# Копируем всё, кроме DLL виртуальной камеры (её кладём отдельно: может быть занята другим процессом).
Get-ChildItem $dist -File | Where-Object { $_.Name -ne 'WiFiCamVirtualCam.dll' } | ForEach-Object {
    Copy-Item $_.FullName (Join-Path $target $_.Name) -Force
}

# Виртуальная камера: если старая DLL загружена (Discord, NVIDIA Broadcast и т.п.) — кладём рядом новую под уникальным именем.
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
Copy-Item $srcDll $dllPath -Force

$p = Start-Process -FilePath "$env:SystemRoot\System32\regsvr32.exe" -ArgumentList '/s', "`"$dllPath`"" -Wait -PassThru
if ($p.ExitCode -ne 0) { throw "regsvr32 завершился с кодом $($p.ExitCode)" }

$key = 'Registry::HKEY_CLASSES_ROOT\CLSID\{860BB310-5D01-11d0-BD3B-00A0C911CE86}\Instance\{8E1B7C4A-6D2F-4A93-B5C8-1F7E9D3A2B64}'
if (-not (Test-Path $key)) { throw 'Виртуальная камера не зарегистрирована в реестре.' }

# Ярлык в меню «Пуск»
$lnk = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\WiFiCam.lnk'
$ws = New-Object -ComObject WScript.Shell
$sc = $ws.CreateShortcut($lnk)
$sc.TargetPath = Join-Path $target 'WiFiCam.exe'
$sc.WorkingDirectory = $target
$sc.Description = 'WiFiCam — камера телефона через Wi-Fi'
$sc.Save()

Write-Host ''
Write-Host 'WiFiCam установлен.'
Write-Host "  Приложение:        $(Join-Path $target 'WiFiCam.exe') (ярлык «WiFiCam» в меню Пуск)"
Write-Host "  Виртуальная камера: WiFiCam Virtual Camera ($dllName)"
Write-Host "  Android APK:        $(Join-Path $root 'dist\WiFiCam-android.apk') — скопируйте на телефон и установите"
