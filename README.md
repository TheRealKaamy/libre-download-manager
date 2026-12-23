<p align="center">
  <img src="packaging/icons/ldm.svg" width="96" height="96" alt="">
</p>

<h1 align="center">Libre Download Manager (LDM)</h1>

<p align="center">
  <b>A download manager for Linux and Windows, written in Rust.</b><br>
  Fast downloads in parts, and downloads that resume after a crash, a lost
  network or an expired link.
</p>

<p align="center">
  <a href="https://github.com/TheRealKaamy/libre-download-manager/actions/workflows/ci.yml"><img src="https://github.com/TheRealKaamy/libre-download-manager/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="License: MIT"></a>
  <img src="https://img.shields.io/badge/platforms-Linux%20%7C%20Windows-informational" alt="Platforms: Linux, Windows">
  <img src="https://img.shields.io/badge/status-early-yellow" alt="Status: early">
</p>

<p align="center">
  <a href="https://github.com/TheRealKaamy/libre-download-manager/releases">Download</a> |
  <a href="#build-from-source">Build from source</a> |
  <a href="#documentation">Documentation</a> |
  <a href="CHANGELOG.md">What's new</a>
</p>

<img src="docs/images/screenshot.png" alt="The Libre Download Manager window, left half in the light theme and right half in the dark theme, with a list of downloads: some downloading over 16 connections each, some queued, finished, paused and failed">

| | |
|---|---|
| **Fast.** A file is split into parts that download at the same time over several connections. When one part finishes, its connection helps with the slowest part left, so one slow connection can't hold up the file. | **It can always resume.** LDM writes down what it has saved in a way that survives crashes and power loss, and checks that the file on the server is still the same one. If a link expires, give LDM a new one and it carries on. |
| **Works with your browser.** LDM takes over downloads from Chrome, Edge, Brave, Vivaldi, Chromium, Firefox and LibreWolf, with the site's login, so they can resume too. | **Runs on its own.** Queues with start and stop times, speed and data limits, and "when done" actions like sleep or shut down. |

LDM is a hobby project and still early. It works well for daily use, but
expect rough edges.

## Features

- Downloads in parts over up to 32 connections, and finds the best number of
  connections for each server on its own.
- Resumes after a pause, a crash, a reboot or a lost network. Pauses when the
  network goes away and goes on when it comes back.
- Resume from a new address when the old link stops working.
- Takes over downloads from your browser (Chrome, Edge, Brave, Vivaldi,
  Chromium, Firefox, LibreWolf), including the site's login, so they can resume.
- Queues with start and stop times, and sync queues that check for new versions
  of files.
- Speed limits per download and for everything, and a download limit per number
  of hours.
- Checks MD5, SHA-1, SHA-256 and SHA-512 checksums, from you or from the server.
- Batch downloads from a list of links or a numbered pattern.
- Offers to download links you copy: when you open LDM, or right away.
- "When done" actions: quit, sleep, hibernate or shut down, with a countdown.
- Tray icon, notifications, and keeps the computer awake while downloading.
- Light and dark themes, and full keyboard use.
- A command line tool, `ldm-cli`.

## Install

Download a package from the
[releases page](https://github.com/TheRealKaamy/libre-download-manager/releases).
Each release has a `SHA256SUMS` file to check the downloads against.

**Linux:** unpack the `.tar.gz` and run `./install.sh`. It installs for your
user only, into `~/.local`, and needs no root. Add `--autostart` to start LDM in
the tray when you log in. `./uninstall.sh` removes it again.

**Windows:** run the `.msi`. It installs LDM for your user only, needs no admin
rights, and adds LDM to the Start menu. Remove LDM from Settings > Apps. The
`.zip` is the portable version: unpack it and run `libre-download-manager.exe`
from the folder. Windows may warn that the app comes from an unknown publisher,
because it isn't signed yet.

**Updates:** LDM shows when a new version is out. Click it, then "Update now":
LDM downloads the new version, installs it and opens again. Your settings and
download list stay, and running downloads continue. The portable version can't
do this, so download the new `.zip`. LDM 0.14 can't do it yet either: install
the newer version over it once, the same way as the first time.

There is no macOS version yet. We want to add one later.

## Use

- Paste a link with Ctrl+V, or click Add URL.
- To connect your browser, open Options > Browsers and click Set up next to
  your browser.
- Closing the window keeps LDM running in the tray. Quit with Ctrl+Q.

Your settings and download list live in `~/.local/share/ldm` on Linux and in
`%LOCALAPPDATA%\ldm` on Windows. While a file downloads, LDM saves it next to
the final file as `name.ldm-part`.

From the command line:

```sh
ldm-cli get https://example.com/file.iso
ldm-cli get --help
```

Running the same `get` again resumes the download. Ctrl+C pauses it safely.
`ldm-cli` works through the app: if LDM isn't running, it starts it without a
window, and that copy quits by itself when it is done.

## Build from source

You need Rust (the version is pinned in `rust-toolchain.toml`) and
[just](https://github.com/casey/just).

```sh
just build     # release binaries in target/release/
just run       # start LDM from this folder
just test      # run the tests
just --list    # everything else
```

## Documentation

- [CONTRIBUTING.md](CONTRIBUTING.md): how to help, the rules and the commands
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): how the code fits together
- [docs/PROTOCOL.md](docs/PROTOCOL.md): write your own client for LDM
- [docs/RELEASING.md](docs/RELEASING.md): how releases are made, and how to check a download
- [CHANGELOG.md](CHANGELOG.md): what changed in each version

## Security

Please report security problems privately, as described in
[SECURITY.md](SECURITY.md), not in a public issue.

## License and credits

LDM is under the MIT license, see [LICENSE](LICENSE).

It is built on many Rust crates; each release package has their licenses in
its `licenses` folder. The fonts are Inter and Fira Sans, both under the SIL
Open Font License. [NOTICE](NOTICE) lists what is bundled in this repository.
