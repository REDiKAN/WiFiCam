# Скачивает зависимости для сборки: FFmpeg n8.1 (shared) и Android command-line tools.
# Использование: scripts\download-deps.ps1 [-AndroidSdkRoot C:\Android\sdk]
param([string]$AndroidSdkRoot = 'C:\Android\sdk')

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$root = Split-Path -Parent $PSScriptRoot
$tp = Join-Path $root 'third_party'
New-Item -ItemType Directory -Force -Path $tp | Out-Null

# --- FFmpeg n8.1 shared (avcodec-62 и др.) ---
$ffZip = Join-Path $tp 'ffmpeg-n8.1-win64-gpl-shared.zip'
if (-not (Test-Path $ffZip) -or (Get-Item $ffZip).Length -lt 50MB) {
    Write-Host 'Скачиваю FFmpeg n8.1 shared...'
    & curl.exe -L --retry 3 --retry-delay 2 -s -o $ffZip 'https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-n8.1-latest-win64-gpl-shared-8.1.zip'
}
$ffExtract = Join-Path $tp 'ffmpeg-n8.1'
if (-not (Test-Path $ffExtract)) {
    Write-Host 'Распаковываю FFmpeg...'
    & 7z.exe x $ffZip "-o$ffExtract" -y | Out-Null
}
$ffInner = Get-ChildItem $ffExtract -Directory | Select-Object -First 1
$ffBinSrc = if ($ffInner -and (Test-Path (Join-Path $ffInner.FullName 'bin'))) { Join-Path $ffInner.FullName 'bin' } else { Join-Path $ffExtract 'bin' }
$ffBinDst = Join-Path $tp 'ffmpeg\bin'
New-Item -ItemType Directory -Force -Path $ffBinDst | Out-Null
Copy-Item (Join-Path $ffBinSrc '*.dll') $ffBinDst -Force
Copy-Item (Join-Path $ffBinSrc 'ffmpeg.exe') $ffBinDst -Force
Copy-Item (Join-Path $ffBinSrc 'ffprobe.exe') $ffBinDst -Force
Write-Host "FFmpeg готов: $ffBinDst"

# --- Android command-line tools ---
$sdk = $AndroidSdkRoot
$toolsZip = Join-Path $tp 'cmdline-tools-win.zip'
if (-not (Test-Path $toolsZip) -or (Get-Item $toolsZip).Length -lt 100MB) {
    Write-Host 'Скачиваю Android command-line tools...'
    & curl.exe -L --retry 3 --retry-delay 2 -s -o $toolsZip 'https://dl.google.com/android/repository/commandlinetools-win-13114758_latest.zip'
}
$latest = Join-Path $sdk 'cmdline-tools\latest'
if (-not (Test-Path (Join-Path $latest 'bin\sdkmanager.bat'))) {
    Write-Host 'Распаковываю Android command-line tools...'
    $tmp = Join-Path $sdk 'cmdline-tools\_extract_tmp'
    if (Test-Path $tmp) { Remove-Item $tmp -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $tmp | Out-Null
    & 7z.exe x $toolsZip "-o$tmp" -y | Out-Null
    $inner = Join-Path $tmp 'cmdline-tools'
    if (Test-Path $latest) { Remove-Item $latest -Recurse -Force }
    New-Item -ItemType Directory -Force -Path (Split-Path $latest -Parent) | Out-Null
    Move-Item $inner $latest
    Remove-Item $tmp -Recurse -Force
}
Write-Host "Android cmdline-tools готов: $latest"
Write-Host ''
Write-Host 'Дальше (JDK 17 должен быть установлен, JAVA_HOME задан):'
Write-Host "  & `"$latest\bin\sdkmanager.bat`" --sdk_root=$sdk --licenses"
Write-Host "  & `"$latest\bin\sdkmanager.bat`" --sdk_root=$sdk `"platform-tools`" `"platforms;android-35`" `"build-tools;35.0.0`""
