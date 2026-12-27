# Собирает всё для разработки: виртуальную камеру (C++), ПК-приложение (C#), Android APK (debug).
# Результат складывается в dist\pc и dist\WiFiCam-android.apk.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$dist = Join-Path $root 'dist'
New-Item -ItemType Directory -Force -Path $dist | Out-Null

Write-Host '[1/3] Виртуальная камера (C++)...'
& powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root 'pc\WiFiCamVirtualCam\build.ps1')
if ($LASTEXITCODE -ne 0) { throw 'Ошибка сборки WiFiCamVirtualCam.dll' }
$vcamBuild = Join-Path $root 'pc\WiFiCamVirtualCam\build'
$vcamDll = Join-Path $vcamBuild (Get-Content (Join-Path $vcamBuild 'latest.txt')).Trim()
Write-Host "      $vcamDll"
& powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root 'pc\WiFiCamVirtualMic\build.ps1')
if ($LASTEXITCODE -ne 0) { throw 'Ошибка сборки WiFiCamVirtualMic.dll' }
$vmicBuild = Join-Path $root 'pc\WiFiCamVirtualMic\build'
$vmicDll = Join-Path $vmicBuild (Get-Content (Join-Path $vmicBuild 'latest.txt')).Trim()
Write-Host "      $vmicDll"

Write-Host '[2/3] ПК-приложение (C#)...'
if (-not (Get-Command dotnet -ErrorAction SilentlyContinue)) { $env:PATH = "C:\Program Files\dotnet;$env:PATH" }
$env:DOTNET_CLI_TELEMETRY_OPTOUT = '1'
Get-Process WiFiCam -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 400
$pcDist = Join-Path $dist 'pc'
if (Test-Path $pcDist) { Remove-Item $pcDist -Recurse -Force }
& dotnet publish (Join-Path $root 'pc\WiFiCam.App\WiFiCam.App.csproj') -c Release -r win-x64 --self-contained false -o $pcDist
if ($LASTEXITCODE -ne 0) { throw 'Ошибка сборки WiFiCam.App' }
Copy-Item $vcamDll (Join-Path $pcDist 'WiFiCamVirtualCam.dll') -Force
Copy-Item $vmicDll (Join-Path $pcDist 'WiFiCamVirtualMic.dll') -Force

Write-Host '[3/3] Android APK...'
& powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root 'android\build.ps1')
if ($LASTEXITCODE -ne 0) { throw 'Ошибка сборки Android-приложения' }
Copy-Item (Join-Path $root 'android\app\build\outputs\apk\debug\app-debug.apk') (Join-Path $dist 'WiFiCam-android.apk') -Force

Write-Host ''
Write-Host 'Готово:'
Write-Host "  ПК-часть:      $pcDist"
Write-Host "  Android APK:   $(Join-Path $dist 'WiFiCam-android.apk')"
Write-Host 'Установка на ПК: scripts\install.ps1 (от имени администратора).'
Write-Host 'Релизные архивы: scripts\make-release.ps1 (dist\release).'
