#!/bin/sh
# Remove what install.sh put in place. Your downloads, settings and download list
# (~/.local/share/ldm) stay.
set -eu
prefix=${PREFIX:-$HOME/.local}
rm -f "$prefix/bin/libre-download-manager" "$prefix/bin/ldm-cli" "$prefix/bin/ldm-nmh" "$prefix/share/applications/libre-download-manager.desktop"
for b in chromium firefox; do
    for f in manifest.json background.js icons/16.png icons/32.png icons/48.png icons/128.png; do
        rm -f "$prefix/share/libre-download-manager/extension/$b/$f"
    done
    rmdir "$prefix/share/libre-download-manager/extension/$b/icons" "$prefix/share/libre-download-manager/extension/$b" 2>/dev/null || true
done
rm -f "$prefix/share/libre-download-manager/install-prefix"
rmdir "$prefix/share/libre-download-manager/extension" "$prefix/share/libre-download-manager" 2>/dev/null || true
# What Options > Browsers registered with each browser.
config=${XDG_CONFIG_HOME:-$HOME/.config}
for d in "$config/google-chrome" "$config/microsoft-edge" "$config/BraveSoftware/Brave-Browser" \
         "$config/vivaldi" "$config/chromium"; do
    rm -f "$d/NativeMessagingHosts/ldm_bridge.json"
done
rm -f "$HOME/.mozilla/native-messaging-hosts/ldm_bridge.json" \
      "$HOME/.librewolf/native-messaging-hosts/ldm_bridge.json"
for s in 16 24 32 48 64 128 256 512; do
    rm -f "$prefix/share/icons/hicolor/${s}x${s}/apps/libre-download-manager.png"
done
rm -f "$prefix/share/icons/hicolor/scalable/apps/libre-download-manager.svg" \
      "$prefix/share/icons/hicolor/symbolic/apps/libre-download-manager-symbolic.svg"
rm -f "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/libre-download-manager.desktop"
echo "LDM is removed. Your settings and download list are still in ~/.local/share/ldm."
