# Contributing

Thanks for wanting to help. This page explains how to build rdm, how to test
it, and the few rules we keep.

## Setup

You need:

- Rust. `rust-toolchain.toml` pins the version, and rustup picks it up on its own.
- [just](https://github.com/casey/just) to run the project's commands.
- [cargo-nextest](https://nexte.st) for the tests.
- [cargo-deny](https://github.com/EmbarkStudios/cargo-deny) for license and
  security checks.

`just setup` tells you what is missing. It doesn't install anything.

## Everyday commands

```sh
just build              # release binaries
just run                # start rdm from this folder
just test               # all tests
just t rdm-core download   # tests of one crate, with a filter
just lint               # clippy, warnings are errors
just docs               # API docs of the libraries, broken links are errors
just fmt                # format the code
just check              # everything CI runs; do this before you send a change
```

Heavier checks:

```sh
just crash      # kills downloads at random points, resumes them, compares the files
just fuzz       # random mixes of server faults; every finished file must be exact
just prop       # longer run of the allocator property test
just bench      # speed against curl and aria2c, on your own machine
just renders    # pictures of the GUI, without opening a window
```

`just` runs tests in release mode and at low CPU and disk priority. Debug test
builds are slow and can make a desktop lag, so please use the recipes.

## Rules

**Tests never use the internet.** Every test talks to `rdm-testsrv`, a local
server that can fake slow links, dropped connections, broken servers, expired
links, changed files and more. If you need a new kind of bad server, add it to
testsrv. `just srv` runs it on its own, so you can try things by hand:

```sh
just srv
just get 'http://127.0.0.1:8080/file/x.bin?size=64MiB&rate=1MB'
```

**Keep test files small.** The tools refuse files over 256 MiB unless you pass
`--allow-large`.

**Delete files only through the safe helpers.** In code, use
`rdm_core::storage::remove_owned_file` (rdm's own temp files) or
`remove_tree_within` (tests and tools). Never call `remove_file` or
`remove_dir_all` directly. rdm must never delete a file it didn't make.

**Engine changes need tests against testsrv.** Changes to the allocator also
need property tests for the rules it must always keep. If you touch how data
reaches the disk, run `just crash`.

**Look at GUI changes with `just renders`.** It writes PNGs to
`target/gui-renders/`. If you add a screen or dialog, add a scene for it in
`crates/gui/tests/render.rs`.

**Write your own work.** Don't copy code, text, icons, images or sounds from
other download managers. Base behavior on public documentation and on using
programs as a normal user. No DRM circumvention and no code made for one
particular website.

## Code

- Rust 2024 with tokio.
- Libraries use `thiserror` for errors. Only binaries use `anyhow`. Log with
  `tracing`.
- No `unwrap`, `expect` or `panic` outside tests in `core` and `catalog`.
  Clippy checks this.
- `unsafe` is denied. The few exceptions (Windows APIs, giving memory back to
  the system) are small, in one place each, and explained in the code.
- `crates/core` must not depend on UI, desktop or SQLite crates, so it can run
  on Android later.
- Every public item of `core`, `catalog`, `sched`, `ipc` and `model` has a doc
  comment (the `missing_docs` lint). `just docs` builds them and fails on broken
  links.
- Each new dependency needs a reason in the commit message, and `just deny`
  must pass.
- Talk to us before you change the format of saved data (the download list and
  journal), break the protocol between the app and its clients
  (`docs/PROTOCOL.md` says what counts as breaking), or add a crate.

## Writing

Everything we write, from UI text to comments to commit messages, uses plain,
simple English. Short sentences, everyday words. Explain things so that anyone
can follow.

In the app, longer explanations go in the small "i" tooltips, not in the main
layout.

## Commits

- One logical change per commit.
- The first line says what changed, starting with the area: `engine: ...`,
  `gui: ...`, `host: ...`.
- The body says why, and anything a reviewer should know.

## Versions

The version lives in `[workspace.package]` in the root `Cargo.toml`. A release
with only bug fixes bumps the last number (0.7.1 to 0.7.2). Anything else bumps
the middle one and resets the last (0.7.1 to 0.8.0).
