@echo off
rem Запускает uninstall.ps1 с правами администратора (появится запрос UAC).
setlocal
set "VBS=%TEMP%\wificam_uninstall_%RANDOM%.vbs"
> "%VBS%" echo Set sh = CreateObject("Shell.Application")
>> "%VBS%" echo sh.ShellExecute "powershell.exe", "-NoProfile -ExecutionPolicy Bypass -File ""%~dp0uninstall.ps1""", "", "runas", 1
cscript //nologo "%VBS%"
del "%VBS%" >nul 2>&1
