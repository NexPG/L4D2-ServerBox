# Copyright (C) 2026 NexPG
# SPDX-License-Identifier: GPL-3.0-only
#
# Every CLI command must be documented in docs/CLI.md. This guard keeps the
# project rule honest when a new command is added.

param(
    [string]$Cli = "target/release/L4D2ServerBox-cli.exe"
)

$ErrorActionPreference = 'Stop'

if (-not (Test-Path $Cli)) {
    throw "missing CLI executable: $Cli"
}

$help = & $Cli --help 2>&1
$commands = @()
foreach ($line in $help) {
    if ($line -match '^  ([a-z0-9-]+)\s{2,}') {
        $commands += $matches[1]
    }
}
$commands = $commands | Where-Object { $_ -ne 'help' } | Sort-Object -Unique
if ($commands.Count -eq 0) {
    throw "no commands parsed from $Cli --help"
}

$docPath = Join-Path (Split-Path -Parent $PSScriptRoot) 'docs\CLI.md'
$doc = [IO.File]::ReadAllText($docPath)
$missing = @()
foreach ($command in $commands) {
    $pattern = '(?<![a-z0-9-])' + [regex]::Escape($command) + '(?![a-z0-9-])'
    if ($doc -notmatch $pattern) {
        $missing += $command
    }
}

if ($missing.Count -gt 0) {
    throw "docs/CLI.md is missing: $($missing -join ', ')"
}

Write-Output ("CLI docs cover all {0} commands" -f $commands.Count)
