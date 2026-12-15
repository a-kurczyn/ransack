#!/bin/sh
# Builds the Ransack .deb from a built program and the source folder.
# Usage: build-deb.sh PROGRAM SOURCE_FOLDER OUTPUT_FOLDER [REVISION]
# PROGRAM should be the build used for the AppImage (glibc 2.35), so the
# package works on Debian 12 and Ubuntu 22.04 or newer.
# Needs dpkg-deb; run it as a normal user.
set -eu
umask 022

program=$1
src=$2
out=$3
revision=${4:-1}

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$src/Cargo.toml" | head -n 1)
date=$(git -C "$src" log -1 --format=%aD 2>/dev/null || date -R)
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
chmod 755 "$root"

install -Dm755 "$program" "$root/usr/bin/ransack"
install -Dm644 "$src/packaging/ransack.desktop" "$root/usr/share/applications/ransack.desktop"
install -Dm644 "$src/packaging/ransack.svg" "$root/usr/share/icons/hicolor/scalable/apps/ransack.svg"
install -Dm644 "$src/packaging/io.github.a_kurczyn.ransack.metainfo.xml" \
    "$root/usr/share/metainfo/io.github.a_kurczyn.ransack.metainfo.xml"
mkdir -p "$root/usr/share/man/man1"
gzip -9n < "$src/packaging/ransack.1" > "$root/usr/share/man/man1/ransack.1.gz"
install -Dm644 "$src/packaging/deb/lintian-overrides" "$root/usr/share/lintian/overrides/ransack"

doc="$root/usr/share/doc/ransack"
install -Dm644 "$src/packaging/deb/copyright" "$doc/copyright"
gzip -9n < "$src/THIRD-PARTY-NOTICES.txt" > "$doc/THIRD-PARTY-NOTICES.txt.gz"
printf '%s\n' \
    "ransack ($version-$revision) unstable; urgency=medium" \
    "" \
    "  * Ransack $version." \
    "" \
    " -- Alejandro Kurczyn <335237751+a-kurczyn@users.noreply.github.com>  $date" |
    gzip -9n > "$doc/changelog.Debian.gz"

mkdir -p "$root/DEBIAN"
size=$(du -sk --exclude=DEBIAN "$root" | cut -f1)
sed -e "s/@VERSION@/$version-$revision/" -e "s/@SIZE@/$size/" \
    "$src/packaging/deb/control" > "$root/DEBIAN/control"
(cd "$root" && find usr -type f -exec md5sum {} +) > "$root/DEBIAN/md5sums"

mkdir -p "$out"
dpkg-deb --root-owner-group -Zxz --build "$root" "$out/ransack_${version}-${revision}_amd64.deb"
