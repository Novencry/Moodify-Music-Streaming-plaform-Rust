# Stops leftover Moodify helper processes whose image lives in the
# install directory, so setup/uninstall can overwrite or delete them.
#
# Extracted by Moodify.nsi into $PLUGINSDIR and run as:
#   powershell -File kill-moodify-helpers.ps1 -InstDir "$INSTDIR"
#
# Scoping is deliberate:
#   * only Moodify.exe / ffmpeg.exe / yt-dlp.exe (the bundled binaries
#     that can hold locks on install-dir files),
#   * only when ExecutablePath is under $InstDir (a user's unrelated
#     ffmpeg/yt-dlp elsewhere on the system is never touched),
#   * never this PowerShell process itself ($PID) — and, by the name
#     filter, never the setup/uninstaller binaries either.
param([string]$InstDir)

if (-not $InstDir) {
    exit 0
}

$names = @('Moodify.exe', 'ffmpeg.exe', 'yt-dlp.exe')
$prefix = $InstDir.TrimEnd('\') + '\'

Get-CimInstance Win32_Process |
    Where-Object {
        $_.ProcessId -ne $PID -and
        $_.Name -in $names -and
        $_.ExecutablePath -and
        $_.ExecutablePath.StartsWith($prefix)
    } |
    ForEach-Object {
        Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue
    }
