# Copyright (C) 2026 NexPG
# SPDX-License-Identifier: GPL-3.0-only

# Build a proper multi-resolution 32bpp ICO from assets/icon.png for the exe.
# Every entry must include a correctly sized AND mask, otherwise Windows
# renders the icon as a black square.
Add-Type -AssemblyName System.Drawing

$root = Split-Path -Parent $PSScriptRoot
$source = Join-Path $root 'assets/icon.png'
$target = Join-Path $root 'assets/icon.ico'

$original = [System.Drawing.Bitmap]::FromFile($source)
$sizes = @(16, 32, 48, 64, 128, 256)
$images = @()

foreach ($size in $sizes) {
    $bitmap = New-Object System.Drawing.Bitmap $size, $size
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    $graphics.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $graphics.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $graphics.DrawImage($original, 0, 0, $size, $size)
    $graphics.Dispose()

    # Remove the dark green background so the gear sits on transparency.
    for ($x = 0; $x -lt $size; $x++) {
        for ($y = 0; $y -lt $size; $y++) {
            $p = $bitmap.GetPixel($x, $y)
            if ($p.R -lt 75 -and $p.G -lt 95 -and $p.B -lt 75) {
                $bitmap.SetPixel($x, $y, [System.Drawing.Color]::FromArgb(0, 0, 0, 0))
            }
        }
    }

    $rect = New-Object System.Drawing.Rectangle 0, 0, $size, $size
    $data = $bitmap.LockBits(
        $rect,
        [System.Drawing.Imaging.ImageLockMode]::ReadOnly,
        [System.Drawing.Imaging.PixelFormat]::Format32bppArgb
    )
    $stride = $data.Stride
    $raw = New-Object byte[] ($stride * $size)
    [Runtime.InteropServices.Marshal]::Copy($data.Scan0, $raw, 0, $raw.Length)
    $bitmap.UnlockBits($data)
    $bitmap.Dispose()

    # DIB rows are stored bottom-up.
    $xor = New-Object byte[] ($stride * $size)
    for ($row = 0; $row -lt $size; $row++) {
        [Array]::Copy($raw, $row * $stride, $xor, ($size - 1 - $row) * $stride, $stride)
    }
    $maskRowBytes = [int][math]::Floor(($size + 31) / 32) * 4
    $mask = New-Object byte[] ($maskRowBytes * $size)

    $info = New-Object byte[] 40
    [BitConverter]::GetBytes([int32]40).CopyTo($info, 0)
    [BitConverter]::GetBytes([int32]$size).CopyTo($info, 4)
    [BitConverter]::GetBytes([int32]($size * 2)).CopyTo($info, 8)
    [BitConverter]::GetBytes([int16]1).CopyTo($info, 12)
    [BitConverter]::GetBytes([int16]32).CopyTo($info, 14)
    [BitConverter]::GetBytes([int32]0).CopyTo($info, 16)
    [BitConverter]::GetBytes([int32]($xor.Length + $mask.Length)).CopyTo($info, 20)

    $images += @{
        Size = $size
        Data = $info + $xor + $mask
    }
}

$count = $images.Count
$header = New-Object byte[] (6 + 16 * $count)
[BitConverter]::GetBytes([uint16]0).CopyTo($header, 0)
[BitConverter]::GetBytes([uint16]1).CopyTo($header, 2)
[BitConverter]::GetBytes([uint16]$count).CopyTo($header, 4)

$offset = $header.Length
for ($i = 0; $i -lt $count; $i++) {
    $entry = New-Object byte[] 16
    $dim = if ($images[$i].Size -eq 256) { 0 } else { $images[$i].Size }
    $entry[0] = [byte]$dim
    $entry[1] = [byte]$dim
    [BitConverter]::GetBytes([int32]$images[$i].Data.Length).CopyTo($entry, 8)
    [BitConverter]::GetBytes([int32]$offset).CopyTo($entry, 12)
    [Array]::Copy($entry, 0, $header, 6 + 16 * $i, 16)
    $offset += $images[$i].Data.Length
}

$all = $header
foreach ($image in $images) {
    $all += $image.Data
}
[System.IO.File]::WriteAllBytes($target, $all)
$original.Dispose()
Write-Host "Wrote $target ($((Get-Item $target).Length) bytes, $count sizes)"
