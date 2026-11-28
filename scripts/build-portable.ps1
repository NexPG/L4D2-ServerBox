# Copyright (C) 2026 NexPG
# SPDX-License-Identifier: GPL-3.0-only

# Builds a portable folder with the GUI executable and the `portable` marker.
# Run from the repository root: powershell -File scripts/build-portable.ps1

$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
$out = Join-Path $repo "artifacts/portable"

cargo build --release --manifest-path (Join-Path $repo "Cargo.toml") -p l4d2-serverbox
New-Item -ItemType Directory -Force -Path $out | Out-Null
Copy-Item (Join-Path $repo "target/release/L4D2ServerBox.exe") (Join-Path $out "L4D2ServerBox.exe") -Force
New-Item -ItemType File -Force -Path (Join-Path $out "portable") | Out-Null

Write-Host "Portable folder ready: $out"
Write-Host "Run L4D2ServerBox.exe from that folder."
