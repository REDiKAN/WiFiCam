# Сборка WiFiCamVirtualMic.dll (x64). Требуются VS Build Tools 2022 (MSVC + Windows SDK).
# Если build\WiFiCamVirtualMic.dll занят другим процессом, сборка идёт в файл с суффиксом-временем;
# имя актуального файла пишется в build\latest.txt.
$ErrorActionPreference = 'Stop'
$vcvarsCandidates = @(
    'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat',
    'C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat',
    'C:\Program Files\Microsoft Visual Studio\2022\Professional\VC\Auxiliary\Build\vcvars64.bat',
    'C:\Program Files\Microsoft Visual Studio\2022\Enterprise\VC\Auxiliary\Build\vcvars64.bat'
)
$vcvars = $vcvarsCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $vcvars) {
    throw 'vcvars64.bat не найден. Установите Visual Studio Build Tools 2022 с рабочей нагрузкой «Разработка классических приложений на C++» и Windows SDK.'
}
$dir = $PSScriptRoot
$buildDir = Join-Path $dir 'build'
New-Item -ItemType Directory -Force -Path $buildDir | Out-Null

$outName = 'WiFiCamVirtualMic.dll'
$outPath = Join-Path $buildDir $outName
$locked = $false
if (Test-Path $outPath) {
    try {
        $fs = [System.IO.File]::Open($outPath, 'Open', 'ReadWrite', 'None')
        $fs.Close()
    } catch {
        $locked = $true
    }
}
if ($locked) {
    $outName = "WiFiCamVirtualMic_$(Get-Date -Format 'yyyyMMdd_HHmmss').dll"
    Write-Host "build\WiFiCamVirtualMic.dll занят — собираю в $outName"
}

$bat = @"
@echo off
call "$vcvars" >nul
if errorlevel 1 exit /b 1
cd /d "$dir"
cl /nologo /LD /O2 /std:c++17 /EHsc /W3 /DUNICODE /D_UNICODE /Fo:build\ /Fe:build\$outName WiFiCamVirtualMic.cpp /link /DEF:WiFiCamVirtualMic.def strmiids.lib ole32.lib oleaut32.lib advapi32.lib user32.lib winmm.lib
"@
$tmp = Join-Path $env:TEMP 'wificam_build_vmic.bat'
Set-Content -Path $tmp -Value $bat -Encoding ASCII
& cmd.exe /c "`"$tmp`""
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Set-Content -Path (Join-Path $buildDir 'latest.txt') -Value $outName -Encoding ASCII
Write-Host "BUILT: $(Join-Path $buildDir $outName)"
exit 0
