# Copyright (C) 2026 NexPG
# SPDX-License-Identifier: GPL-3.0-only
#
# Guard the Windows metadata that keeps Defender's ML heuristic from treating
# the unsigned beta as Trojan:Win32/Bearfoos.A!ml. Losing the version resource
# or the asInvoker manifest brings the false positive back.

param(
    [string]$File = "target/release/L4D2ServerBox.exe"
)

$ErrorActionPreference = 'Stop'

if (-not (Test-Path $File)) {
    throw "missing executable: $File"
}

$vi = (Get-Item $File).VersionInfo
$expected = [ordered]@{
    CompanyName      = 'NexPG'
    FileDescription  = 'L4D2 ServerBox'
    ProductName      = 'L4D2 ServerBox'
    OriginalFilename = 'L4D2ServerBox.exe'
    InternalName     = 'L4D2ServerBox'
}
foreach ($key in $expected.Keys) {
    if ($vi.$key -ne $expected[$key]) {
        throw "version info $key is '$($vi.$key)', expected '$($expected[$key])'"
    }
}
foreach ($key in @('FileVersion', 'ProductVersion', 'LegalCopyright')) {
    if ([string]::IsNullOrWhiteSpace($vi.$key)) {
        throw "version info $key is empty"
    }
}

$bytes = [IO.File]::ReadAllBytes($File)
$text = [Text.Encoding]::ASCII.GetString($bytes)
foreach ($needle in @(
        'requestedExecutionLevel level="asInvoker"',
        'longPathAware',
        'PerMonitorV2',
        'NexPG.L4D2ServerBox'
    )) {
    if (-not $text.Contains($needle)) {
        throw "embedded manifest is missing: $needle"
    }
}

Write-Output ("Windows resources OK: {0} {1}" -f $vi.FileVersion, $File)
