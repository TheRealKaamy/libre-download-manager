<img src="packaging/icons/rdm.svg" width="96" height="96" alt="">

# rdm

rdm is a download manager for Linux and Windows, written in Rust.

It does two things well:

- **It is fast.** A file is split into parts that download at the same time over
  several connections. When one part finishes, its connection helps with the
  slowest part that is left, so a slow connection can't hold up the whole file.
- **It can always resume.** rdm writes down what it has saved in a way that
  survives crashes and power loss. When you resume, it checks that the file on
  the server is still the same one. If a download link expires, you can give rdm
  a new link and it carries on where it stopped.

rdm is a hobby project and still early. It works well for daily use, but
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
- Watches the clipboard for copied download links.
- "When done" actions: quit, sleep, hibernate or shut down, with a countdown.
- Tray icon, notifications, and keeps the computer awake while downloading.
- Light and dark themes, and full keyboard use.
- A command line tool, `rdm-cli`.

## Install

Download a package from the releases page.

**Linux:** unpack the `.tar.gz` and run `./install.sh`. It installs for your
user only, into `~/.local`, and needs no root. Add `--autostart` to start rdm in
the tray when you log in. `./uninstall.sh` removes it again.

**Windows:** run the `.msi`. It installs rdm for your user only, needs no
admin rights, and adds rdm to the Start menu. To update, run the newer `.msi`:
it replaces the installed version and keeps your settings and download list.
Remove rdm from Settings > Apps. If you'd rather not use an installer, unpack
the `.zip` and double-click `Install rdm.cmd`, or run `rdm.exe` from the
folder. Windows may warn that the app comes from an unknown publisher, because
it isn't signed yet.

macOS builds, but nobody tests it yet and some parts (tray, notifications) are
missing there.

## Use

- Paste a link with Ctrl+V, or click Add URL.
- To connect your browser, open Options > Browsers and click Set up next to
  your browser.
- Closing the window keeps rdm running in the tray. Quit with Ctrl+Q.

Your settings and download list live in `~/.local/share/rdm` on Linux and in
`%LOCALAPPDATA%\rdm` on Windows. While a file downloads, rdm saves it next to
the final file as `name.rdm-part`.

From the command line:

```sh
rdm-cli get https://example.com/file.iso
rdm-cli get --help
```

Running the same `get` again resumes the download. Ctrl+C pauses it safely.
`rdm-cli` works through the app: if rdm isn't running, it starts it without a
window, and that copy quits by itself when it is done.

## Build from source

You need Rust (the version is pinned in `rust-toolchain.toml`) and
[just](https://github.com/casey/just).

```sh
just build     # release binaries in target/release/
just run       # start rdm from this folder
just test      # run the tests
just --list    # everything else
```

See [CONTRIBUTING.md](CONTRIBUTING.md) to help out,
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for how the code fits together,
[docs/PROTOCOL.md](docs/PROTOCOL.md) to write your own client for rdm, and
[docs/RELEASING.md](docs/RELEASING.md) for the steps of a release. What changed
in each version is in [CHANGELOG.md](CHANGELOG.md).

## License

MIT. See [LICENSE](LICENSE).
