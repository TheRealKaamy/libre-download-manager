rdm @VERSION@ for Windows (test build)
=========================================

rdm is a download manager. This is an early test build.

Install
  Double-click "Install rdm.cmd". It copies rdm to
  %LOCALAPPDATA%\Programs\rdm and adds rdm to the Start menu.
  No admin rights are needed.
  Options (run install.ps1 from PowerShell):
    -Desktop     also add a desktop shortcut
    -Autostart   start rdm when you sign in

  You can also run rdm.exe from this folder without installing.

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

Uninstall
  Double-click "Uninstall rdm.cmd" (in this folder or in the install folder).
  Your settings and download list in %LOCALAPPDATA%\rdm stay.

rdm-cli.exe is the command-line version: rdm-cli get <address>

New in this build, please tell us how they work for you: the tray icon
(closing the window keeps rdm running there), keeping the computer awake while
downloading, pausing when the network is gone, and the browser add-on.
Windows may warn that the app is from an unknown publisher (it isn't signed).
