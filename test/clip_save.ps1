# Сохраняет изображение из буфера обмена в PNG (проверка «Снимок в буфер»).
param([string]$Out = (Join-Path $PSScriptRoot 'snapshot_clip.png'))
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
$img = [System.Windows.Forms.Clipboard]::GetImage()
if ($img) {
    $img.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
    "clipboard image $($img.Width)x$($img.Height) -> $Out"
    $img.Dispose()
} else {
    'no image in clipboard'
    exit 1
}
