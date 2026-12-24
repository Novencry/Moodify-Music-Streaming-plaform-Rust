#!/bin/sh
# Builds moodify_<version>_amd64.deb from a release binary.
# Usage: build-deb.sh <Moodify-binary> <version> <output.deb>
set -eu

BIN="${1:?usage: build-deb.sh <Moodify-binary> <version> <output.deb>}"
VERSION="${2:-0.1.0}"
OUT="${3:?output .deb path}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

mkdir -p "$WORK/DEBIAN" \
         "$WORK/usr/bin" \
         "$WORK/usr/share/applications" \
         "$WORK/usr/share/icons/hicolor/512x512/apps" \
         "$WORK/usr/share/doc/moodify"

install -m 0755 "$BIN" "$WORK/usr/bin/moodify"
# Bundle yt-dlp/ffmpeg when they sit next to the binary (release tarball).
TOOL_DIR="$(dirname "$BIN")"
if [ -f "$TOOL_DIR/yt-dlp" ]; then install -m 0755 "$TOOL_DIR/yt-dlp" "$WORK/usr/bin/yt-dlp"; fi
if [ -f "$TOOL_DIR/ffmpeg" ]; then install -m 0755 "$TOOL_DIR/ffmpeg" "$WORK/usr/bin/ffmpeg"; fi
install -m 0644 "$ROOT/assets/moodify-logo.png" "$WORK/usr/share/icons/hicolor/512x512/apps/moodify.png"
install -m 0644 "$ROOT/README.md" "$WORK/usr/share/doc/moodify/README.md"

cat > "$WORK/usr/share/applications/moodify.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Moodify
Comment=Music player with Spotify, YouTube, radio and local files
Exec=moodify
Icon=moodify
Terminal=false
Categories=AudioVideo;Audio;Player;Music;
MimeType=audio/mpeg;audio/flac;audio/ogg;audio/x-wav;application/ogg;
EOF

cat > "$WORK/DEBIAN/control" <<EOF
Package: moodify
Version: $VERSION
Section: sound
Priority: optional
Architecture: amd64
Maintainer: Moodify contributors
Description: Moodify music player (combined)
 Spotify, YouTube, live radio, Deezer and local-file playback
 with downloads for offline listening.
EOF

mkdir -p "$(dirname "$OUT")"
dpkg-deb --build --root-owner-group "$WORK" "$OUT"
echo "built $OUT"
