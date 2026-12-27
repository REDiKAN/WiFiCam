# Удаление WiFiCam (Windows): снимает регистрацию виртуальной камеры и виртуального микрофона,
# удаляет файлы из Program Files и ярлык.
# Настройки в %LOCALAPPDATA%\WiFiCam не удаляются. Запускать от имени администратора (uninstall.cmd делает это сам).
param([switch]$NoPause)

$ErrorActionPreference = 'Continue'
try {
    $principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Нужны права администратора: запустите uninstall.cmd.'
    }

    Get-Process WiFiCam -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep -Milliseconds 400

    foreach ($clsid in @('{8E1B7C4A-6D2F-4A93-B5C8-1F7E9D3A2B64}', '{C7A1E5B2-3F4D-4B8E-9A6C-2D5E8F1B7C4A}')) {
        $key = "Registry::HKEY_CLASSES_ROOT\CLSID\$clsid\InprocServer32"
        $dllPath = $null
        if (Test-Path $key) {
            $dllPath = (Get-ItemProperty $key).'(default)'
        }
        if ($dllPath -and (Test-Path $dllPath)) {
            Start-Process -FilePath "$env:SystemRoot\System32\regsvr32.exe" -ArgumentList '/s', '/u', "`"$dllPath`"" -Wait | Out-Null
        }
    }

    $target = Join-Path $env:ProgramFiles 'WiFiCam'
    $lnk = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\WiFiCam.lnk'
    Remove-Item $lnk -ErrorAction SilentlyContinue
    if (Test-Path $target) {
        Remove-Item $target -Recurse -Force -ErrorAction SilentlyContinue
    }

    Write-Host 'WiFiCam удалён с компьютера.' -ForegroundColor Green
    Write-Host 'Настройки (если нужны) остались в %LOCALAPPDATA%\WiFiCam.'
    Write-Host 'Если камера или микрофон всё ещё видны в Discord — перезапустите Discord (DLL могли остаться загруженными).'
} catch {
    Write-Host ''
    Write-Host "ОШИБКА: $($_.Exception.Message)" -ForegroundColor Red
} finally {
    if (-not $NoPause) {
        Write-Host ''
        Read-Host 'Нажмите Enter, чтобы закрыть окно' | Out-Null
    }
}
