# SPDX-License-Identifier: GPL-3.0-or-later
#
# Measures RGView start-up on this PC: time to the first window frame and time until the
# first image is on screen. Run it once straight after a reboot (cold start) and again
# straight afterwards (warm start).
#
#   powershell -ExecutionPolicy Bypass -File tools\measure-startup.ps1 -Image "C:\Photos\IMG_0001.JPG"
#
# Works from any folder. Uses the release build (cargo build --release -p rgview-app) next to
# this script's repository unless -Exe gives another rgview.exe. Uses the --log option.

param(
    [Parameter(Mandatory = $true)][string]$Image,
    # Path to rgview.exe. Default: <repo>\target\release\rgview.exe.
    [string]$Exe = "",
    # Longest to wait for the first image before giving up.
    [int]$WaitSeconds = 30
)

$ErrorActionPreference = "Stop"

# Windows PowerShell 5.1 leaves $PSScriptRoot empty inside param() defaults, so the default
# path is worked out here, where it is set.
$scriptDir = if ($PSScriptRoot) { $PSScriptRoot } else { Split-Path -Parent $MyInvocation.MyCommand.Path }
if (-not $Exe) {
    $Exe = Join-Path $scriptDir "..\target\release\rgview.exe"
}
if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) {
    throw "rgview.exe not found at $Exe. Build it first (cargo build --release -p rgview-app) or pass -Exe."
}
$Exe = (Resolve-Path -LiteralPath $Exe).Path
if (-not (Test-Path -LiteralPath $Image -PathType Leaf)) { throw "Image not found: $Image" }
$Image = (Resolve-Path -LiteralPath $Image).Path
"Using $Exe"

$log = Join-Path $env:LOCALAPPDATA "RGView\rgview.log"
$before = if (Test-Path $log) { (Get-Content $log).Count } else { 0 }

$uptime = (Get-Date) - (Get-CimInstance Win32_OperatingSystem).LastBootUpTime
$process = Start-Process -FilePath $Exe -ArgumentList @("--log", "`"$Image`"") -PassThru
# Wait until the first image is logged (or the time limit passes). Closing RGView before its
# first frame would look like a renderer failure and make the next launch fall back.
$clock = [Diagnostics.Stopwatch]::StartNew()
do {
    Start-Sleep -Milliseconds 250
    $done = (Test-Path $log) -and ((Get-Content $log | Select-Object -Skip $before) -match "first image on screen")
} until ($done -or $process.HasExited -or $clock.Elapsed.TotalSeconds -ge $WaitSeconds)
Start-Sleep -Milliseconds 500
if (-not $process.HasExited) { $process.CloseMainWindow() | Out-Null; Start-Sleep -Milliseconds 500 }
if (-not $process.HasExited) { Stop-Process -Id $process.Id }
Start-Sleep -Milliseconds 300

$lines = Get-Content $log | Select-Object -Skip $before
$renderer = $lines | Select-String "\] rgview: renderer: (\S+)" | Select-Object -First 1
$frame = $lines | Select-String "first frame drawn after (\d+) ms" | Select-Object -First 1
$first = $lines | Select-String "first image on screen (\d+) ms after start \(decode (\d+) ms\)" | Select-Object -First 1

"PC up for:            {0:N0} minutes" -f $uptime.TotalMinutes
"Renderer:             $(if ($renderer) { $renderer.Matches[0].Groups[1].Value } else { 'not logged' })"
if ($frame) { "First window frame:   $($frame.Matches[0].Groups[1].Value) ms" } else { "First window frame:   not logged" }
if ($first) {
    "First image on screen: $($first.Matches[0].Groups[1].Value) ms (decoding took $($first.Matches[0].Groups[2].Value) ms)"
} else {
    "First image on screen: not logged (did the image open?)"
}
