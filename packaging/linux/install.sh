#!/bin/sh
# Install LDM for this user (no root needed).
#   ./install.sh               install into ~/.local
#   ./install.sh --autostart   also start LDM in the tray when you log in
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

install -Dm755 "$here/bin/libre-download-manager" "$prefix/bin/libre-download-manager"
install -Dm755 "$here/bin/ldm-cli" "$prefix/bin/ldm-cli"
# The browser add-on and the small program browsers start to reach LDM.
install -Dm755 "$here/bin/ldm-nmh" "$prefix/bin/ldm-nmh"
for b in chromium firefox; do
    for f in manifest.json background.js icons/16.png icons/32.png icons/48.png icons/128.png; do
        install -Dm644 "$here/extension/$b/$f" "$prefix/share/libre-download-manager/extension/$b/$f"
    done
done
for s in 16 24 32 48 64 128 256 512; do
    install -Dm644 "$here/icons/ldm-$s.png" "$prefix/share/icons/hicolor/${s}x${s}/apps/libre-download-manager.png"
done
install -Dm644 "$here/icons/ldm.svg" "$prefix/share/icons/hicolor/scalable/apps/libre-download-manager.svg"
install -Dm644 "$here/icons/ldm-symbolic.svg" "$prefix/share/icons/hicolor/symbolic/apps/libre-download-manager-symbolic.svg"
mkdir -p "$prefix/share/applications"
sed "s|@BIN@|$prefix/bin/libre-download-manager|" "$here/libre-download-manager.desktop" > "$prefix/share/applications/libre-download-manager.desktop"
chmod 644 "$prefix/share/applications/libre-download-manager.desktop"

if [ "$autostart" = yes ]; then
    dir=${XDG_CONFIG_HOME:-$HOME/.config}/autostart
    mkdir -p "$dir"
    sed "s|@BIN@ %U|$prefix/bin/libre-download-manager --minimized|" "$here/libre-download-manager.desktop" > "$dir/libre-download-manager.desktop"
fi

# LDM reads this to update itself: a copy without it is left alone.
printf '%s\n' "$prefix" > "$prefix/share/libre-download-manager/install-prefix"

command -v update-desktop-database >/dev/null 2>&1 &&
    update-desktop-database -q "$prefix/share/applications" 2>/dev/null || true
command -v gtk-update-icon-cache >/dev/null 2>&1 &&
    gtk-update-icon-cache -q -t "$prefix/share/icons/hicolor" 2>/dev/null || true

echo "LDM is installed in $prefix/bin."
case ":$PATH:" in
    *":$prefix/bin:"*) ;;
    *) echo "Note: $prefix/bin is not in your PATH. Start LDM from your app menu, or add it." ;;
esac
