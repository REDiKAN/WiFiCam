# Собирает релизные артефакты в dist\release:
#   WiFiCam-<Version>-win-x64.zip  — ПК-приложение (self-contained, не требует установленного .NET) + установщик
#   WiFiCam-<Version>-android.apk  — подписанный release APK (нужен android\keystore.properties)
param([string]$Version = '1.6.0')

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$rel = Join-Path $root 'build_release'
$outDir = Join-Path $root 'dist\release'
$stage = Join-Path $rel "stage\WiFiCam-$Version-win-x64"
$pcOut = Join-Path $rel 'pc'
New-Item -ItemType Directory -Force -Path $rel, $outDir | Out-Null

Write-Host '[1/4] Фильтры DirectShow (C++): виртуальная камера и виртуальный микрофон...'
& powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root 'pc\WiFiCamVirtualCam\build.ps1')
if ($LASTEXITCODE -ne 0) { throw 'Ошибка сборки WiFiCamVirtualCam.dll' }
$vcamBuild = Join-Path $root 'pc\WiFiCamVirtualCam\build'
$vcamDll = Join-Path $vcamBuild (Get-Content (Join-Path $vcamBuild 'latest.txt')).Trim()
& powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root 'pc\WiFiCamVirtualMic\build.ps1')
if ($LASTEXITCODE -ne 0) { throw 'Ошибка сборки WiFiCamVirtualMic.dll' }
$vmicBuild = Join-Path $root 'pc\WiFiCamVirtualMic\build'
$vmicDll = Join-Path $vmicBuild (Get-Content (Join-Path $vmicBuild 'latest.txt')).Trim()

Write-Host '[2/4] ПК-приложение (self-contained win-x64)...'
if (-not (Get-Command dotnet -ErrorAction SilentlyContinue)) { $env:PATH = "C:\Program Files\dotnet;$env:PATH" }
$env:DOTNET_CLI_TELEMETRY_OPTOUT = '1'
Get-Process WiFiCam -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 400
if (Test-Path $pcOut) { Remove-Item $pcOut -Recurse -Force }
& dotnet publish (Join-Path $root 'pc\WiFiCam.App\WiFiCam.App.csproj') -c Release -r win-x64 --self-contained true -o $pcOut
if ($LASTEXITCODE -ne 0) { throw 'Ошибка dotnet publish' }

Write-Host '[3/4] Упаковка ZIP...'
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null
Get-ChildItem $pcOut | Where-Object { $_.Name -notlike '*.pdb' } | ForEach-Object {
    Copy-Item $_.FullName (Join-Path $stage $_.Name) -Recurse -Force
}
Copy-Item $vcamDll (Join-Path $stage 'WiFiCamVirtualCam.dll') -Force
Copy-Item $vmicDll (Join-Path $stage 'WiFiCamVirtualMic.dll') -Force
Copy-Item (Join-Path $root 'packaging\windows\*') $stage -Force
Copy-Item (Join-Path $root 'LICENSE') $stage -Force

$zip = Join-Path $outDir "WiFiCam-$Version-win-x64.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path $stage -DestinationPath $zip -CompressionLevel Optimal
Write-Host ("      {0} ({1:N1} МБ)" -f $zip, ((Get-Item $zip).Length / 1MB))

Write-Host '[4/4] Android release APK...'
if (-not (Test-Path (Join-Path $root 'android\keystore.properties'))) {
    throw 'Нет android\keystore.properties — release APK не будет подписан.'
}
& powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root 'android\build.ps1') assembleRelease
if ($LASTEXITCODE -ne 0) { throw 'Ошибка сборки Android release' }
$apkSrc = Join-Path $root 'android\app\build\outputs\apk\release\app-release.apk'
$apk = Join-Path $outDir "WiFiCam-$Version-android.apk"
Copy-Item $apkSrc $apk -Force
Write-Host ("      {0} ({1:N1} МБ)" -f $apk, ((Get-Item $apk).Length / 1MB))

Write-Host ''
Write-Host 'Готово:'
Get-ChildItem $outDir | Select-Object Name, @{n='MB';e={[math]::Round($_.Length / 1MB, 1)}} | Format-Table -AutoSize
