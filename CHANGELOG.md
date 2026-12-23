# Changes

What changed in each version of LDM.

## 0.14.2

- Fixed: closing the main window while another LDM window was open (Options,
  for example) could leave the main window on screen, not responding.
- Fixed: a speed limit of 1 MB/s could not be changed to KB/s, because LDM did
  not allow 1 KB/s.
- Fixed: while LDM was minimized, Quit in the tray did not close it, and Open
  LDM did nothing.
- Windows: the Start menu entry is now called "Libre Download Manager (LDM)",
  so a search for LDM can find it.

## 0.14.1

- Fixed: when a server allows only a few connections, LDM could remember a
  limit that was too high. The next download from that server could then be
  refused a few times at the start.

## 0.14.0

This is the first public version of LDM. It is an early version: it works, but
you may find bugs. If something goes wrong, please
[tell us](https://github.com/TheRealKaamy/libre-download-manager/issues).

- Fast downloads: LDM downloads a file in many parts at the same time.
- Downloads can continue after a pause, a crash or a lost connection.
- If a link stops working, you can give LDM a new link and continue.
- LDM can take downloads from your browser: Chrome, Edge, Brave, Vivaldi,
  Chromium, Firefox and LibreWolf.
- Queues with start and stop times, speed limits and checksum checks.
- LDM tells you when a new version is out.

Which file do you need?

- Windows: the `.msi` file installs LDM. The `.zip` file works without
  installing. Windows may show a warning, because LDM is not signed yet.
- Linux: unpack the `.tar.gz` file and run `./install.sh`.
