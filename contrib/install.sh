#!/bin/sh
# Installs ennyn-vnc from a release archive for the current user, without root: the
# programs in ~/.local/bin, and the "Ennyn-vnc" app menu entry with its icon. Run it from
# the unpacked archive (sh install.sh), then open Ennyn-vnc from the app menu or run
# `ennyn-vnc setup`.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
bin="$HOME/.local/bin"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
app=io.github.hivezga.EnnynVnc

if [ ! -f "$here/ennyn-vnc" ]; then
    echo "no ennyn-vnc program next to this script: run install.sh from the top folder of" \
        "the unpacked release archive (ennyn-vnc-VERSION-ARCH-linux)" >&2
    exit 1
fi

install -Dm755 "$here/ennyn-vnc" "$bin/ennyn-vnc"
echo "installed $bin/ennyn-vnc"

if [ -f "$here/ennyn-vnc-tray" ]; then
    install -Dm755 "$here/ennyn-vnc-tray" "$bin/ennyn-vnc-tray"
    echo "installed $bin/ennyn-vnc-tray"
    # The menu entry names the tray by its full path, so it starts even when ~/.local/bin
    # is not on the desktop's PATH. A path that would need quoting keeps the bare name.
    case "$bin" in
        *[!A-Za-z0-9/._-]*) exec_path=ennyn-vnc-tray ;;
        *) exec_path="$bin/ennyn-vnc-tray" ;;
    esac
    mkdir -p "$data/applications"
    sed "s|^Exec=ennyn-vnc-tray|Exec=$exec_path|" "$here/contrib/$app.desktop" \
        > "$data/applications/$app.desktop"
    install -Dm644 "$here/contrib/icons/$app.svg" "$data/icons/hicolor/scalable/apps/$app.svg"
    echo "added \"Ennyn-vnc\" to the app menu"
fi

case ":$PATH:" in
    *":$bin:"*) ;;
    *) echo "note: $bin is not on your PATH; add it, or run $bin/ennyn-vnc" ;;
esac
if [ -f "$here/ennyn-vnc-tray" ]; then
    echo "next: open Ennyn-vnc from the app menu, or run: ennyn-vnc setup"
else
    echo "next: run ennyn-vnc setup"
fi
echo "updating? ennyn-vnc setup restarts a running ennyn-vnc on this version"
