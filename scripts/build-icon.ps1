# Copyright (C) 2026 NexPG
# SPDX-License-Identifier: GPL-3.0-only

# Build a transparent 256x256 DIB ICO from assets/icon.png for the Windows exe.
Add-Type -AssemblyName System.Drawing

$root = Split-Path -Parent $PSScriptRoot
$source = Join-Path $root 'assets/icon.png'
$target = Join-Path $root 'assets/icon.ico'

$original = [System.Drawing.Bitmap]::FromFile($source)
$bitmap = New-Object System.Drawing.Bitmap 256, 256
$graphics = [System.Drawing.Graphics]::FromImage($bitmap)
$graphics.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
$graphics.DrawImage($original, 0, 0, 256, 256)

for ($x = 0; $x -lt 256; $x++) {
    for ($y = 0; $y -lt 256; $y++) {
        $p = $bitmap.GetPixel($x, $y)
        if ($p.R -lt 70 -and $p.G -lt 90 -and $p.B -lt 70) {
            $bitmap.SetPixel($x, $y, [System.Drawing.Color]::FromArgb(0, 0, 0, 0))
        }
    }
}

$data = $bitmap.LockBits(
    (New-Object System.Drawing.Rectangle 0, 0, 256, 256),
    [System.Drawing.Imaging.ImageLockMode]::ReadOnly,
    [System.Drawing.Imaging.PixelFormat]::Format32bppArgb
)
$stride = $data.Stride
$raw = New-Object byte[] ($stride * 256)
[Runtime.InteropServices.Marshal]::Copy($data.Scan0, $raw, 0, $raw.Length)
$bitmap.UnlockBits($data)

# DIB rows are stored bottom-up.
$xor = New-Object byte[] ($stride * 256)
for ($row = 0; $row -lt 256; $row++) {
    [Array]::Copy($raw, $row * $stride, $xor, (255 - $row) * $stride, $stride)
}
$mask = New-Object byte[] (256 * 4)

$info = New-Object byte[] 40
[BitConverter]::GetBytes([int32]40).CopyTo($info, 0)
[BitConverter]::GetBytes([int32]256).CopyTo($info, 4)
[BitConverter]::GetBytes([int32]512).CopyTo($info, 8)
[BitConverter]::GetBytes([int16]1).CopyTo($info, 12)
[BitConverter]::GetBytes([int16]32).CopyTo($info, 14)
[BitConverter]::GetBytes([int32]0).CopyTo($info, 16)
[BitConverter]::GetBytes([int32]($xor.Length + $mask.Length)).CopyTo($info, 20)

$resource = $info + $xor + $mask
$header = New-Object byte[] 22
[BitConverter]::GetBytes([uint16]0).CopyTo($header, 0)
[BitConverter]::GetBytes([uint16]1).CopyTo($header, 2)
[BitConverter]::GetBytes([uint16]1).CopyTo($header, 4)
[byte]0, [byte]0, [byte]0, [byte]0 | ForEach-Object -Begin { $i = 6 } -Process { $header[$i] = $_; $i++ }
[BitConverter]::GetBytes([uint16]1).CopyTo($header, 10)
[BitConverter]::GetBytes([uint16]32).CopyTo($header, 12)
[BitConverter]::GetBytes([int32]$resource.Length).CopyTo($header, 14)
[BitConverter]::GetBytes([int32]22).CopyTo($header, 18)

[System.IO.File]::WriteAllBytes($target, ($header + $resource))
$graphics.Dispose(); $bitmap.Dispose(); $original.Dispose()
Write-Host "Wrote $target ($((Get-Item $target).Length) bytes)"
