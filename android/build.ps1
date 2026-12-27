# Сборка Android-приложения WiFiCam.
# Использование: build.ps1 [задачи Gradle...]   (по умолчанию assembleDebug; для релиза: assembleRelease)
# Нужны JDK 17 (JAVA_HOME) и Android SDK (ANDROID_HOME: platforms;android-35, build-tools;35.0.0).
$ErrorActionPreference = 'Stop'

if (-not $env:JAVA_HOME -or -not (Test-Path (Join-Path $env:JAVA_HOME 'bin\java.exe'))) {
    $knownJdk = 'C:\Program Files\Microsoft\jdk-17.0.21.103-hotspot'
    if (Test-Path (Join-Path $knownJdk 'bin\java.exe')) { $env:JAVA_HOME = $knownJdk }
}
if (-not $env:ANDROID_HOME) {
    if ($env:ANDROID_SDK_ROOT) { $env:ANDROID_HOME = $env:ANDROID_SDK_ROOT }
    elseif (Test-Path 'C:\Android\sdk') { $env:ANDROID_HOME = 'C:\Android\sdk' }
}
if ($env:ANDROID_HOME) { $env:ANDROID_SDK_ROOT = $env:ANDROID_HOME }

if (-not $env:JAVA_HOME) { throw 'Не задан JAVA_HOME (нужен JDK 17).' }
if (-not $env:ANDROID_HOME) { throw 'Не задан ANDROID_HOME (нужен Android SDK: platforms;android-35, build-tools;35.0.0).' }

Set-Location $PSScriptRoot
$tasks = @($args)
if ($tasks.Count -eq 0) { $tasks = @('assembleDebug') }
& (Join-Path $PSScriptRoot 'gradlew.bat') --no-daemon @tasks
exit $LASTEXITCODE
