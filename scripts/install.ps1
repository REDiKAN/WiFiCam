# Устанавливает WiFiCam на ПК: копирует приложение в Program Files, регистрирует виртуальную камеру
# и виртуальный микрофон, создаёт ярлык в меню «Пуск». Запускать от имени администратора.
# Требуется dist (scripts\build-all.ps1).
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$dist = Join-Path $root 'dist\pc'
$srcExe = Join-Path $dist 'WiFiCam.exe'
$srcDll = Join-Path $dist 'WiFiCamVirtualCam.dll'
$srcMicDll = Join-Path $dist 'WiFiCamVirtualMic.dll'
if (-not (Test-Path $srcExe) -or -not (Test-Path $srcDll) -or -not (Test-Path $srcMicDll)) {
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

# Копируем всё, кроме DLL фильтров (их кладём отдельно: могут быть заняты другим процессом).
Get-ChildItem $dist -File | Where-Object { $_.Name -ne 'WiFiCamVirtualCam.dll' -and $_.Name -ne 'WiFiCamVirtualMic.dll' } | ForEach-Object {
    Copy-Item $_.FullName (Join-Path $target $_.Name) -Force
}

# Фильтры: если старая DLL загружена (Discord, браузер и т.п.) — кладём рядом новую под уникальным именем.
$filters = @(
    @{ Src = $srcDll; Base = 'WiFiCamVirtualCam.dll';
       Key = 'Registry::HKEY_CLASSES_ROOT\CLSID\{860BB310-5D01-11d0-BD3B-00A0C911CE86}\Instance\{8E1B7C4A-6D2F-4A93-B5C8-1F7E9D3A2B64}' },
    @{ Src = $srcMicDll; Base = 'WiFiCamVirtualMic.dll';
       Key = 'Registry::HKEY_CLASSES_ROOT\CLSID\{33D9A762-90C8-11d0-BD43-00A0C911CE86}\Instance\{C7A1E5B2-3F4D-4B8E-9A6C-2D5E8F1B7C4A}' }
)
foreach ($f in $filters) {
    $dllName = $f.Base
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
        $stem = [System.IO.Path]::GetFileNameWithoutExtension($f.Base)
        $dllName = "${stem}_$(Get-Date -Format 'yyyyMMdd_HHmmss').dll"
        $dllPath = Join-Path $target $dllName
        Write-Host "Прежняя DLL загружена другим процессом — новый файл: $dllName"
    }
    Copy-Item $f.Src $dllPath -Force

    $p = Start-Process -FilePath "$env:SystemRoot\System32\regsvr32.exe" -ArgumentList '/s', "`"$dllPath`"" -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "regsvr32 завершился с кодом $($p.ExitCode) ($dllName)" }
    if (-not (Test-Path $f.Key)) { throw "Устройство не зарегистрировано в реестре ($dllName)." }
}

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
Write-Host '  Виртуальная камера: WiFiCam Virtual Camera'
Write-Host '  Виртуальный микрофон: WiFiCam Virtual Microphone'
Write-Host "  Android APK:        $(Join-Path $root 'dist\WiFiCam-android.apk') — скопируйте на телефон и установите"
