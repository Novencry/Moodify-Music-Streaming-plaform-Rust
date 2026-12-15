<#
.SYNOPSIS
  Stages the Rust Moodify build for the NSIS installer.

.DESCRIPTION
  Builds the release binary (unless -SkipBuild), copies it to
  rust\dist\stage\Moodify.exe, and copies the pinned bundled tools
  (assets\tools\yt-dlp.exe / ffmpeg.exe, fetched by the top-level
  scripts\fetch-tools.ps1) alongside when present. Then build the
  installer with: makensis packaging\Moodify.nsi  (NSIS 3.x).

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File packaging\stage.ps1
#>
param([switch]$SkipBuild)

$ErrorActionPreference = 'Stop'
$rustDir = Split-Path -Parent $PSScriptRoot
$repoRoot = Split-Path -Parent $rustDir
$stage = Join-Path $rustDir 'dist\stage'

if (-not $SkipBuild) {
    Push-Location $rustDir
    try {
        cargo build --release --bin moodify
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
    } finally {
        Pop-Location
    }
}

$exe = Join-Path $rustDir 'target\release\moodify.exe'
if (-not (Test-Path $exe)) {
    throw "release binary not found at $exe (build first or drop -SkipBuild)"
}

New-Item -ItemType Directory -Force -Path $stage | Out-Null
Copy-Item $exe (Join-Path $stage 'Moodify.exe') -Force
Write-Host "staged Moodify.exe -> $stage"

foreach ($tool in @('yt-dlp.exe', 'ffmpeg.exe')) {
    $source = Join-Path $repoRoot "assets\tools\$tool"
    if (Test-Path $source) {
        Copy-Item $source (Join-Path $stage $tool) -Force
        Write-Host "staged $tool -> $stage"
    } else {
        Write-Warning "$tool not found at $source; run scripts\fetch-tools.ps1 to bundle it (the app also discovers system installs at runtime)"
    }
}

Write-Host "stage ready: $stage"
Write-Host "next: makensis `"$PSScriptRoot\Moodify.nsi`""
