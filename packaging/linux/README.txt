Libre Download Manager (LDM) @VERSION@
======================================

Thank you for trying LDM! It downloads files fast, and it can continue a
download after a crash or a lost connection.


Install
-------
Open a terminal in this folder and run:

    ./install.sh

Then open Libre Download Manager from your app menu. You don't need an admin
password.

Do you want LDM to start when you log in? Run this instead:

    ./install.sh --autostart


Download a file
---------------
Copy a link, open LDM and press Ctrl+V.

When you close the window, LDM keeps working in the tray. To quit, press
Ctrl+Q. (On GNOME, you need the AppIndicator extension to see the tray icon.
Without a tray, closing the window quits LDM.)


Use it with your browser
------------------------
In LDM, open Options > Browsers and click "Set up" next to your browser. LDM
shows you what to do.

Firefox removes the add-on when you close it. For now, click "Set up" again
after you start Firefox. Browsers from Flatpak or Snap don't work yet.


Update LDM
----------
When a new version is out, LDM shows it at the bottom of its window. Click it,
then click "Update now". LDM installs the new version and opens again.


Remove LDM
----------
Run:

    ./uninstall.sh

Your downloads stay. Your settings and download list also stay, in
~/.local/share/ldm. You can delete that folder if you don't need it.


Need help?
----------
Tell us what went wrong:
https://github.com/TheRealKaamy/libre-download-manager/issues

LDM needs glibc @GLIBC@ or newer, and a graphics driver with Vulkan or OpenGL.
LDM is free and open source. You can find all licenses in the "licenses"
folder.
