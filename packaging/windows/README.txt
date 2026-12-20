rdm @VERSION@ for Windows (portable)
====================================

rdm is a download manager.

This zip is the portable version: run rdm.exe from this folder, nothing gets
installed. To install rdm with a Start menu entry and updates that replace
the old version, use the .msi from the same release instead.

Use
  Paste an address with Ctrl+V, or click Add URL.
  Add many downloads at once: File > Add many downloads (Ctrl+Shift+N).

Your browser
  rdm can take over downloads from Chrome, Edge, Brave, Vivaldi, Chromium,
  Firefox and LibreWolf, with the site's login (cookies), so they download
  faster and can resume. Open rdm, go to Options > Browsers, click Set up next
  to your browser and follow the steps. In Chrome and the others you turn on
  Developer mode once and choose a folder. Firefox forgets the add-on when it
  closes (for now), so click Set up again after you start Firefox.
  Right-click a link in the browser and choose "Download with rdm" to send
  any link to rdm.

Where things go
  Downloads:   your Downloads folder (change it in Options > Downloads)
  rdm's data:  %LOCALAPPDATA%\rdm   (download list, settings)
  Log file:    %LOCALAPPDATA%\rdm\rdm.log   (send it with a bug report)

While a file downloads, it is saved next to the final file as "name.rdm-part".
rdm only deletes its own .rdm-part / .rdm-tmp files, nothing else.

Remove
  Run "rdm.exe --uninstall" from a terminal in this folder. It closes rdm,
  turns off starting at sign-in and removes rdm's browser registrations. Then
  delete this folder. Your settings and download list in %LOCALAPPDATA%\rdm
  stay; delete that folder too if you don't want them.

rdm-cli.exe is the command-line version: rdm-cli get <address>

Windows may warn that the app is from an unknown publisher (it isn't signed).
Third-party licenses are in the licenses folder.
