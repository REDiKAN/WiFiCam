# Устанавливает инструменты сборки WiFiCam через winget: VS Build Tools 2022 (C++), .NET SDK 10, OpenJDK 17.
# Запускать от имени администратора. Логи — в <корень>\logs.
$ErrorActionPreference = 'Continue'
$root = Split-Path -Parent $PSScriptRoot
$log = Join-Path $root 'logs'
New-Item -ItemType Directory -Force -Path $log | Out-Null
$done = Join-Path $log 'toolchain.done'
"START $(Get-Date -Format o)" | Out-File $done -Append -Encoding utf8

function Run-Winget([string]$name, [string[]]$wingetArgs) {
    "=== $name ===" | Out-File $done -Append -Encoding utf8
    $sw = [Diagnostics.Stopwatch]::StartNew()
    & winget @wingetArgs *> (Join-Path $log "$name.log")
    $code = $LASTEXITCODE
    "$name exit=$code elapsed=$([int]$sw.Elapsed.TotalSeconds)s" | Out-File $done -Append -Encoding utf8
}

# Visual Studio Build Tools 2022: MSVC v143 + Windows 11 SDK (нужны для DirectShow DLL)
Run-Winget 'vs_buildtools' @(
    'install', '--id', 'Microsoft.VisualStudio.2022.BuildTools', '--exact', '--silent',
    '--accept-package-agreements', '--accept-source-agreements',
    '--override', '--quiet --wait --norestart --nocache --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended'
)

# .NET SDK 10 (WPF-приложение)
Run-Winget 'dotnet_sdk' @(
    'install', '--id', 'Microsoft.DotNet.SDK.10', '--exact', '--silent',
    '--accept-package-agreements', '--accept-source-agreements'
)

# JDK 17 (сборка Android-приложения)
Run-Winget 'openjdk17' @(
    'install', '--id', 'Microsoft.OpenJDK.17', '--exact', '--silent',
    '--accept-package-agreements', '--accept-source-agreements'
)

"DONE $(Get-Date -Format o)" | Out-File $done -Append -Encoding utf8
