Libre Download Manager (LDM) @VERSION@ for Windows (portable)
==========================================================

LDM is a download manager.

This zip is the portable version: run libre-download-manager.exe from this
folder, nothing gets installed. To install LDM with a Start menu entry and
updates that replace the old version, use the .msi from the same release
instead.

Use
  Paste an address with Ctrl+V, or click Add URL.
  Add many downloads at once: File > Add many downloads (Ctrl+Shift+N).

Your browser
  LDM can take over downloads from Chrome, Edge, Brave, Vivaldi, Chromium,
  Firefox and LibreWolf, with the site's login (cookies), so they download
  faster and can resume. Open LDM, go to Options > Browsers, click Set up next
  to your browser and follow the steps. In Chrome and the others you turn on
  Developer mode once and choose a folder. Firefox forgets the add-on when it
  closes (for now), so click Set up again after you start Firefox.
  Right-click a link in the browser and choose "Download with LDM" to send
  any link to LDM.

Where things go
  Downloads:   your Downloads folder (change it in Options > Downloads)
  LDM's data:  %LOCALAPPDATA%\ldm   (download list, settings)
  Log file:    %LOCALAPPDATA%\ldm\ldm.log   (send it with a bug report)

While a file downloads, it is saved next to the final file as "name.ldm-part".
LDM only deletes its own .ldm-part / .ldm-tmp files, nothing else.

Remove
  Run "libre-download-manager.exe --uninstall" from a terminal in this folder.
  It closes LDM, turns off starting at sign-in and removes LDM's browser
  registrations. Then delete this folder. Your settings and download list in
  %LOCALAPPDATA%\ldm stay; delete that folder too if you don't want them.

ldm-cli.exe is the command-line version: ldm-cli get <address>

Windows may warn that the app is from an unknown publisher (it isn't signed).
Third-party licenses are in the licenses folder.
