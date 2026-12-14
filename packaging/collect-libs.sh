#!/bin/sh
# Run inside the build container: copies each library Ransack may need, and what
# those need in turn, to OUT/lib/<name>/<name>, with the licences in OUT/licences.
set -eu
out=$1
libs=/usr/lib/x86_64-linux-gnu
wanted="libwayland-client.so.0 libwayland-egl.so.1 libX11.so.6 libX11-xcb.so.1
    libXcursor.so.1 libXi.so.6 libxkbcommon.so.0 libxkbcommon-x11.so.0 libXrender.so.1"
# Every system has these.
base='^(libc|libm|libdl|libpthread|librt)\.so'

all=$(for name in $wanted; do
    echo "$name"
    ldd "$libs/$name" | awk '$2 == "=>" { print $1 }'
done | grep -Ev "$base" | sort -u)

mkdir -p "$out/licences"
for name in $all; do
    mkdir -p "$out/lib/$name"
    cp -L "$libs/$name" "$out/lib/$name/$name"
    package=$(dpkg -S "*/$name" | head -1 | cut -d: -f1)
    cp "/usr/share/doc/$package/copyright" "$out/licences/$package"
done
