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

Not in this build yet: the tray icon on Windows (closing the window quits rdm),
the browser extension.
Windows may warn that the app is from an unknown publisher (it isn't signed).
