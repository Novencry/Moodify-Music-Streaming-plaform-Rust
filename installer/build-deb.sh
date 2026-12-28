#!/bin/sh
# Builds moodify_<version>_amd64.deb from a release binary.
# Usage: build-deb.sh <Moodify-binary> <version> <output.deb>
set -eu

BIN="${1:?usage: build-deb.sh <Moodify-binary> <version> <output.deb>}"
VERSION="${2:?version}"
OUT="${3:?output .deb path}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

mkdir -p "$WORK/DEBIAN" \
         "$WORK/usr/bin" \
         "$WORK/usr/lib/moodify" \
         "$WORK/usr/share/applications" \
         "$WORK/usr/share/icons/hicolor/128x128/apps" \
         "$WORK/usr/share/doc/moodify"

# Private directory: /usr/bin/ffmpeg and /usr/bin/yt-dlp belong to the
# distribution's own packages, and dpkg refuses to overwrite them. The app
# looks for its tools next to the real executable.
install -m 0755 "$BIN" "$WORK/usr/lib/moodify/Moodify"
ln -s ../lib/moodify/Moodify "$WORK/usr/bin/moodify"
TOOL_DIR="$(dirname "$BIN")"
for tool in yt-dlp ffmpeg; do
    install -m 0755 "$TOOL_DIR/$tool" "$WORK/usr/lib/moodify/$tool"
done
install -m 0644 "$ROOT/LICENSE" "$WORK/usr/share/doc/moodify/copyright"
install -m 0644 "$ROOT/THIRD_PARTY.md" "$WORK/usr/share/doc/moodify/THIRD_PARTY.md"
if [ -d "$TOOL_DIR/licenses" ]; then
    install -m 0644 "$TOOL_DIR"/licenses/* "$WORK/usr/share/doc/moodify/"
fi

# Linked libraries, with the versions this binary was built against.
SHLIB="$(mktemp -d)"
trap 'rm -rf "$WORK" "$SHLIB"' EXIT
mkdir "$SHLIB/debian"
touch "$SHLIB/debian/control"
cp "$BIN" "$SHLIB/Moodify"
LINKED="$(cd "$SHLIB" && dpkg-shlibdeps -O Moodify | sed -n 's/^shlibs:Depends=//p')"
test -n "$LINKED"

install -m 0644 "$ROOT/assets/moodify-logo.png" "$WORK/usr/share/icons/hicolor/128x128/apps/moodify.png"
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
Homepage: https://github.com/Novencry/Moodify-Music-Streaming-plaform-Rust
Depends: $LINKED, libxkbcommon0, libwayland-client0, libx11-6, libvulkan1, ca-certificates
Description: Desktop music player
 Spotify, YouTube, live radio, Deezer and local-file playback
 with downloads for offline listening.
EOF

mkdir -p "$(dirname "$OUT")"
dpkg-deb --build --root-owner-group "$WORK" "$OUT"
echo "built $OUT"
