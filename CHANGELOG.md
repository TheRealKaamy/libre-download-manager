# Changes

What changed in each version, for people who use rdm. Versions before 0.12.0
are in the git history.

## 0.13.0

- A new app icon: download streams that join into an arrowhead, in the app's
  colors. A simpler form is used at small sizes and in the tray, and Linux
  desktops get a one-color version for their panels.
- The way other programs talk to rdm (protocol version 2) is now fixed and
  described in `docs/PROTOCOL.md`, so anyone can write their own client.
- Older download lists are now tested: a list from any earlier version opens
  with all its downloads, queues and settings.

## 0.12.0

- An installer for Windows (`.msi`). It installs for the current user without
  admin rights. A newer installer upgrades over an older version, even while
  rdm runs. Uninstalling keeps your download list and settings.
- Text in any language: names in scripts that the built-in fonts don't cover
  (Persian, Chinese, Hindi and others) use the system's fonts, and
  right-to-left text shows in reading order.
- Security updates of three libraries rdm uses.
