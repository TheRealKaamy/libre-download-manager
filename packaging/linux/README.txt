rdm @VERSION@ for Linux (x86_64, test build)
=============================================

rdm is a download manager. This is an early test build.

Install (for you only, no root needed)
  ./install.sh               puts rdm in ~/.local and in your app menu
  ./install.sh --autostart   also starts rdm in the tray when you log in
  You can also run bin/rdm from this folder without installing.

Use
  Paste an address with Ctrl+V, or click Add URL.
  Add many downloads at once: File > Add many downloads (Ctrl+Shift+N).
  Closing the window keeps rdm in the tray. Quit with File > Exit or Ctrl+Q.
  The tray needs a desktop with a tray (KDE, XFCE, waybar's tray, ...);
  GNOME needs the AppIndicator extension. Without a tray, closing quits.

Your browser
  rdm can take over downloads from Chrome, Edge, Brave, Vivaldi, Chromium,
  Firefox and LibreWolf, with the site's login (cookies), so they download
  faster and can resume. Open rdm, go to Options > Browsers, click Set up next
  to your browser and follow the steps. In Chrome and the others you turn on
  Developer mode once and choose a folder. Firefox forgets the add-on when it
  closes (for now), so click Set up again after you start Firefox.
  Right-click a link in the browser and choose "Download with rdm" to send
  any link to rdm. Browsers installed as Flatpak or Snap can't be connected.

Where things go
  Downloads:   your Downloads folder (change it in Options > Downloads)
  rdm's data:  ~/.local/share/rdm   (download list, settings, rdm.log)

Uninstall
  ./uninstall.sh   (your settings and download list stay)

Needs: glibc @GLIBC@ or newer, a Vulkan or OpenGL driver, D-Bus (tray, notifications).
