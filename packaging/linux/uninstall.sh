#!/bin/sh
# Remove what install.sh put in place. Your downloads, settings and download list
# (~/.local/share/rdm) stay.
set -eu
prefix=${PREFIX:-$HOME/.local}
rm -f "$prefix/bin/rdm" "$prefix/bin/rdm-cli" "$prefix/share/applications/rdm.desktop"
for s in 16 24 32 48 64 128 256 512; do
    rm -f "$prefix/share/icons/hicolor/${s}x${s}/apps/rdm.png"
done
rm -f "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/rdm.desktop"
echo "rdm is removed. Your settings and download list are still in ~/.local/share/rdm."
