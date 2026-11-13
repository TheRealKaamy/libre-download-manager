rdm @VERSION@ for Windows (test build)
=========================================

rdm is a download manager. This is an early test build.

Start rdm.exe. Paste an address with Ctrl+V, or click Add URL.

Where things go
  Downloads:    your Downloads folder (change it in Options > Downloads)
  rdm's data:   %LOCALAPPDATA%\rdm   (list of downloads, settings)
  Log file:     %LOCALAPPDATA%\rdm\rdm.log   (send this along with any bug report)

While a file downloads, it's saved next to the final file as "name.rdm-part".
rdm only ever deletes its own .rdm-part / .rdm-tmp files, never anything else.

To remove rdm, delete this folder and %LOCALAPPDATA%\rdm.

rdm-cli.exe is the command-line version: rdm-cli get <address>

Not in this build yet: tray icon, browser extension, a global speed limit.
Windows may warn that the app is from an unknown publisher (it isn't signed).
