#!/bin/sh
# Install rdm for this user (no root needed).
#   ./install.sh               install into ~/.local
#   ./install.sh --autostart   also start rdm in the tray when you log in
#   PREFIX=/usr/local sudo -E ./install.sh   install for everyone
set -eu
here=$(cd "$(dirname "$0")" && pwd)
prefix=${PREFIX:-$HOME/.local}
autostart=no
for a in "$@"; do
    case "$a" in
        --autostart) autostart=yes ;;
        *) echo "unknown option: $a" >&2; exit 2 ;;
    esac
done

install -Dm755 "$here/bin/rdm" "$prefix/bin/rdm"
install -Dm755 "$here/bin/rdm-cli" "$prefix/bin/rdm-cli"
for s in 16 24 32 48 64 128 256 512; do
    install -Dm644 "$here/icons/rdm-$s.png" "$prefix/share/icons/hicolor/${s}x${s}/apps/rdm.png"
done
mkdir -p "$prefix/share/applications"
sed "s|@BIN@|$prefix/bin/rdm|" "$here/rdm.desktop" > "$prefix/share/applications/rdm.desktop"
chmod 644 "$prefix/share/applications/rdm.desktop"

if [ "$autostart" = yes ]; then
    dir=${XDG_CONFIG_HOME:-$HOME/.config}/autostart
    mkdir -p "$dir"
    sed "s|@BIN@ %U|$prefix/bin/rdm --minimized|" "$here/rdm.desktop" > "$dir/rdm.desktop"
fi

command -v update-desktop-database >/dev/null 2>&1 &&
    update-desktop-database -q "$prefix/share/applications" 2>/dev/null || true
command -v gtk-update-icon-cache >/dev/null 2>&1 &&
    gtk-update-icon-cache -q -t "$prefix/share/icons/hicolor" 2>/dev/null || true

echo "rdm is installed in $prefix/bin."
case ":$PATH:" in
    *":$prefix/bin:"*) ;;
    *) echo "Note: $prefix/bin is not in your PATH. Start rdm from your app menu, or add it." ;;
esac
