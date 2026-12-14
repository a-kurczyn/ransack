#!/usr/bin/env bash
# Installs Ransack for the current user on KDE Plasma. No root needed.
#   packaging/install.sh               app, Meta+Shift+F, Dolphin entry, replaces KFind
#   packaging/install.sh --keep-kfind  same, but Dolphin's search button still opens KFind
#   packaging/install.sh --uninstall
set -euo pipefail
cd "$(dirname "$0")/.."

data=${XDG_DATA_HOME:-$HOME/.local/share}
app=$HOME/Applications/Ransack-x86_64.AppImage
icon=$data/icons/hicolor/scalable/apps/ransack.svg
launcher=$data/applications/ransack.desktop
kfind=$data/applications/org.kde.kfind.desktop
menu=$data/kio/servicemenus/ransack.desktop
hotkey=Meta+Shift+F
marker='X-Ransack-Installed=true'

# Removes a desktop file only if this script wrote it.
remove_ours() {
    if [ -f "$1" ] && grep -qxF "$marker" "$1"; then rm "$1"; fi
}

refresh() {
    if command -v kbuildsycoca6 >/dev/null; then kbuildsycoca6 >/dev/null 2>&1 || true; fi
}

if [ "${1:-}" = --uninstall ]; then
    remove_ours "$launcher"
    remove_ours "$kfind"
    remove_ours "$menu"
    rm -f "$app" "$icon"
    if command -v kwriteconfig6 >/dev/null; then
        kwriteconfig6 --file kglobalshortcutsrc --group services --group ransack.desktop \
            --key _launch --delete
    fi
    refresh
    echo "Ransack removed."
    exit 0
fi

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
built=dist/Ransack-$version-x86_64.AppImage
[ -f "$built" ] || { echo "Missing $built: run packaging/build-appimage.sh first." >&2; exit 1; }

install -Dm755 "$built" "$app"
install -Dm644 packaging/ransack.svg "$icon"

mkdir -p "$(dirname "$launcher")" "$(dirname "$menu")"
cat > "$launcher" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Ransack
Comment=Find files by name or contents
Exec="$app" %f
Icon=ransack
Categories=Utility;FileTools;
Terminal=false
X-KDE-Shortcuts=$hotkey
$marker
DESKTOP

# Dolphin's "Open Preferred Search Tool" (Ctrl+Shift+F) always starts
# org.kde.kfind; a user file of that name takes its place.
if [ "${1:-}" = --keep-kfind ]; then
    remove_ours "$kfind"
elif [ -f "$kfind" ] && ! grep -qxF "$marker" "$kfind"; then
    echo "Left your own $kfind untouched." >&2
else
    cat > "$kfind" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Ransack
Exec="$app" %f
Icon=ransack
NoDisplay=true
Terminal=false
$marker
DESKTOP
fi

cat > "$menu" <<DESKTOP
[Desktop Entry]
Type=Service
MimeType=inode/directory;
Actions=search;
X-KDE-Priority=TopLevel
$marker

[Desktop Action search]
Name=Search here with Ransack
Icon=ransack
Exec="$app" %f
DESKTOP
# Plasma ignores user service menus that are not executable.
chmod +x "$menu"

if command -v kwriteconfig6 >/dev/null; then
    kwriteconfig6 --file kglobalshortcutsrc --group services --group ransack.desktop \
        --key _launch "$hotkey"
fi
refresh
echo "Installed $app"
echo "Hotkey $hotkey; log out and back in if it does not respond yet."
