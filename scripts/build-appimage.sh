#!/usr/bin/env bash
# Builds dist/varco-x86_64.AppImage. Needs appimagetool on PATH.
set -euo pipefail
cd "$(dirname "$0")/.."

command -v appimagetool >/dev/null || {
  echo "appimagetool not found (Arch: paru -S appimagetool-bin)" >&2
  exit 1
}

cargo build --release

appdir=target/AppDir
rm -rf "$appdir"
install -Dm755 target/release/varco "$appdir/usr/bin/varco"
install -Dm644 assets/varco.desktop "$appdir/varco.desktop"
install -Dm644 assets/varco.svg "$appdir/usr/share/icons/hicolor/scalable/apps/varco.svg"
# appimagetool derives .DirIcon from this PNG; it rejects an SVG one.
rsvg-convert -w 256 -h 256 assets/varco.svg -o "$appdir/varco.png"
ln -s usr/bin/varco "$appdir/AppRun"

mkdir -p dist
# Build aside then rename: the previous AppImage may still be running.
ARCH=x86_64 appimagetool --no-appstream "$appdir" dist/varco-x86_64.AppImage.new
mv -f dist/varco-x86_64.AppImage.new dist/varco-x86_64.AppImage
echo "dist/varco-x86_64.AppImage"
