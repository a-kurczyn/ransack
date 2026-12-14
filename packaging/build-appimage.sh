#!/usr/bin/env bash
# Builds dist/Ransack-<version>-x86_64.AppImage. Needs podman and curl.
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

rm -rf target/portable
podman build -f packaging/Containerfile --output type=local,dest=target/portable .

tool=target/appimage/appimagetool
mkdir -p target/appimage dist
if [ ! -x "$tool" ]; then
    curl -fL -o "$tool" https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
    chmod +x "$tool"
fi

appdir=target/appimage/AppDir
rm -rf "$appdir"
install -Dm755 target/portable/ransack "$appdir/usr/bin/ransack"
install -Dm644 packaging/ransack.desktop "$appdir/usr/share/applications/ransack.desktop"
install -Dm644 packaging/ransack.svg "$appdir/usr/share/icons/hicolor/scalable/apps/ransack.svg"
install -Dm644 -t "$appdir/usr/share/doc/ransack" LICENSE THIRD-PARTY-NOTICES.txt
cp -r target/portable/lib "$appdir/usr/lib"
cp -r target/portable/licences "$appdir/usr/share/doc/ransack/libraries"
cp packaging/ransack.desktop packaging/ransack.svg "$appdir/"
ln -s ransack.svg "$appdir/.DirIcon"
install -m755 packaging/AppRun "$appdir/AppRun"

ARCH=x86_64 "$tool" --appimage-extract-and-run --no-appstream \
    "$appdir" "dist/Ransack-$version-x86_64.AppImage"
