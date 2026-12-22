# Changes

What changed in each version, for people who use LDM. Versions before 0.12.0
are in the git history.

## 0.14.0

- A new name: Libre Download Manager, or LDM for short. It was called rdm
  before. The command line tool is now `ldm-cli`, and unfinished files end in
  `.ldm-part`.
- LDM tells you when a new version is out. It looks once a day, when you open
  it (you can turn that off in Options, General), and shows the new version in
  the status bar, with what's new. Help, Check for updates looks at any time.
  The information is signed, so only LDM's own releases are offered.
- In the menu bar, once a menu is open, moving the pointer to another title
  opens that menu. Menus open with a short slide.
- `ldm-cli` works with long download lists. Before, every command failed once
  the list held about a thousand downloads with long addresses.
- `ldm-cli` no longer fails when it reaches an LDM that is just quitting
  because it had nothing to do. It waits for that one to go and starts a new
  one.
- A download whose file changed on the server, started over with your
  consent, no longer gives up too early. Retries count the new file's
  progress, not what the old file had reached.
- A file that changes again and again on the server is started over at most 3
  times in a row, then it stops with "the file changed".
- The Windows `.zip` is now the portable version: unpack it and run
  `libre-download-manager.exe`. It no longer has install scripts; the `.msi` is
  the way to install.
- Every package has the licenses of the code it contains in its `licenses`
  folder, and each release lists checksums in `SHA256SUMS`.
- Protocol version 3. Builds of LDM between 0.9.0 and 0.10.0 said they used
  version 2, but they didn't understand later builds. Now they say so on
  connecting. Two new requests: `items.get` (only some downloads) and
  `queues.list`.

## 0.13.0

- A new app icon: download streams that join into an arrowhead, in the app's
  colors. A simpler form is used at small sizes and in the tray, and Linux
  desktops get a one-color version for their panels.
- The way other programs talk to LDM (protocol version 2) is now fixed and
  described in `docs/PROTOCOL.md`, so anyone can write their own client.
- Older download lists are now tested: a list from any earlier version opens
  with all its downloads, queues and settings.

## 0.12.0

- An installer for Windows (`.msi`). It installs for the current user without
  admin rights. A newer installer upgrades over an older version, even while
  LDM runs. Uninstalling keeps your download list and settings.
- Text in any language: names in scripts that the built-in fonts don't cover
  (Persian, Chinese, Hindi and others) use the system's fonts, and
  right-to-left text shows in reading order.
- Security updates of three libraries LDM uses.
