# Libre Download Manager (LDM)

A download manager for Linux and Windows, written in Rust. Fast downloads in
parts over many connections, and resume that keeps working after crashes,
lost networks and expired links. The engine comes first; the GUI and CLI are
clients of it.

Read `CONTRIBUTING.md` (rules and commands) and `docs/ARCHITECTURE.md` (how it
fits together) before larger changes. Read only the parts the task needs.

## Rules

- **No internet in tests or benchmarks.** Use `crates/testsrv` on loopback. If a
  test needs a new kind of server fault, add it to testsrv.
- **Small test files.** The tools refuse more than 256 MiB without `--allow-large`.
- **Run tests through `just`** (release mode, low priority). Don't run plain
  `cargo test` in debug mode.
- **Safe deletes only.** In code: `ldm_core::storage::remove_owned_file` or
  `remove_tree_within`, never raw `remove_file`/`remove_dir_all`. In the shell:
  never `rm -rf $VAR/...`; use literal paths under `target/` or a scratch folder.
- **Engine disk I/O goes through `storage::io_gate`.**
- **Don't open GUI windows.** Check the GUI with `just renders [filter]`, which
  writes PNGs to `target/gui-renders/`. Add a scene in
  `crates/gui/tests/render.rs` for anything new.
- **Own work only.** Don't copy code, text, icons, images or sounds from other
  download managers, and don't use their names or look-alike branding. No DRM
  circumvention and no site-specific extractors.
- **Ask the maintainer first** before changing saved data formats (catalog and
  journal; adding a migration is fine), breaking the IPC protocol, or adding a
  crate. Don't push to a remote unless asked. Commit locally in logical steps.

## Local rules

If a file `CLAUDE.local.md` exists in the repo root, read it first and follow
its rules. They are the maintainer's own rules (kept out of git) and they count
as much as this file.

## Docs

Everything in `docs/`, the README and the changelog is for users and
contributors. Write it for a reader who doesn't know the project's history. The
maintainer's own steps, plans and notes don't belong in the repo.

## GUI text

In the GUI, explanations go in "i" tooltips, not in the layout.

## Code

- Rust stable (pinned in `rust-toolchain.toml`), edition 2024, tokio.
- `thiserror` in libraries, `anyhow` only in binaries, `tracing` for logs.
- No `unwrap`/`expect`/`panic` in non-test code of `core` and `catalog` (lint).
- `unsafe_code = "deny"`. The few exceptions are small and explained where they are.
- `crates/core` has no UI, desktop or SQLite dependencies (Android later).
- Engine changes need tests against testsrv. Allocator changes need proptest
  invariants. Check crash safety with `just crash`.
- Give the reason for each new dependency in the commit message. `just deny`
  must pass.
- Version (`[workspace.package]` in the root `Cargo.toml`): bump once at the end
  of a working session, in its own commit. Only bug fixes: patch. Anything else:
  minor, and patch goes back to 0. Major stays 0 for now.

## Commands

`just` lists them all.

| Command | What |
|---------|------|
| `just build` | release binaries |
| `just test` / `just t ldm-core download` | all tests / one crate with a filter |
| `just lint`, `just fmt`, `just deny`, `just docs` | clippy, format, dependency checks, API docs |
| `just check` | the checks CI runs, with the tests on this OS only (CI runs them on Linux and Windows) |
| `just prop`, `just crash`, `just fuzz` | allocator property test, kill test, fault mixes |
| `just bench --runs 3` | loopback speed against curl and aria2c |
| `just srv` | testsrv on its own (HTTP 8080, HTTPS 8443, FTP 2121) |
| `just get 'http://127.0.0.1:8080/file/x.bin?size=64MiB&rate=1MB'` | try a download |
| `just renders [filter]` | GUI pictures, no window |
| `just clean-tmp` | remove leftover test folders |
| `just dist` | Linux tar.gz, Windows zip and Windows installer (.msi) in `dist/` |

## Code map

| Path | What |
|------|------|
| `crates/core/src/download/` | `mod.rs` `run` (retry loop), `attempt_once`, `Policy`, `DownloadView`, `DownloadError`; `probe.rs`, `fresh.rs`, `resume.rs` (checks), `finish.rs` (verify and rename), `checksum.rs`, `worker.rs` (one connection), `journal_io.rs` (commits); `engine/` the transfer (`mod.rs` the I/O loop, `state.rs` `Coordinator` with every decision and its tests, `ramp.rs` connection count) |
| `crates/core/src/alloc.rs` | `SegmentTable`: `claim`, `assign`, `pick_split`, `split_point`, `write_done`, `snapshot`/`coalesce`/`restore` |
| `crates/core/src/transport.rs` | `HttpTransport` (resolve, connect, TLS roots), `HttpConn` (one TCP/TLS connection) |
| `crates/core/src/storage.rs` | `PartFile`, `finalize`, `unique_path`, safe deletes, `io_gate`, `check_space` |
| `crates/core/src/proto.rs` | Content-Range, ETag, Content-Disposition, checksums, `Identity`, `sanitize_filename` |
| `crates/core/src/limit.rs` | `Limiter` (token bucket, live rate changes) |
| `crates/core/src/journal.rs` | `Journal` trait, `JournalRecord`, `MemJournal` |
| `crates/catalog/src/` | `lib.rs` `Catalog` (SQLite, journal, `host_state`), `schema.rs` (tables and migrations), `db.rs` `Db` (the catalog thread, async `call`), `queues.rs`, `rules.rs` |
| `crates/sched/src/` | `queue.rs` `QueueRunner`, `quota.rs`, `actions.rs`, `manager.rs` `Manager` (running downloads, slots), `service.rs` `run_queue` (a `Session` per run) |
| `crates/testsrv/src/` | `http/` (`mod.rs` routing, `resource.rs` files, `sums.rs` checksum files, `admin.rs` admin API), `ftp.rs`, `stream.rs` (bodies, shared), `faults.rs` (all parameters), `state.rs`, `content.rs` |
| `crates/host/src/` | `host.rs` `Host` (the services and the router), `ctx.rs` (shared lookups, catalog calls, events), services `app/` (snapshot, `after.rs` "when done"), `items/` (add, checksum, progress), `queues/` (runs, `scheduler.rs`), `browser.rs`, `settings.rs`; `publish.rs` (views to events), `instance.rs` (single instance, socket), `capture.rs` and `browsers.rs` (pure rules and setup), `updates/` (LDM's own updates: `mod.rs` the daily check, `release.rs` the signed `update.json`, `install.rs`), `running.rs` (what runs, to start it again later), `background.rs` (keeping awake, limit hours, memory), `net.rs`, `clip.rs`, `desktop.rs` |
| `crates/gui/src/` | `app/` `LdmApp` (`router.rs` requests, answers and window acts; `actions.rs` commands and keys; `settings.rs`; `copied.rs` copied links), `chrome/` (menus, toolbar, status bar, title bar), `sidebar.rs`, `list/` (header, rows, text), `store/`, `win/` the other windows as components (`mod.rs` `Window`, `Win`, `Act`; `frame.rs` the OS window around each; `progress/`, `queues/`, `options/` one file per page, `batch/`), `theme.rs` (all colors and sizes), `widgets/` (the one shared widget set; `binder.rs` forms from a list of fields) |
| `crates/model/src/` | Shared types: `ids.rs`, `kinds.rs`, `actions.rs`, `schedule.rs`, `settings.rs` (`Settings`: one field per stored key, with default and range; `SettingsPatch`), `num.rs` |
| `crates/ipc` | API types (`Request` grouped per service: `AppReq`, `ItemReq`, `QueueReq`, `BrowserReq`, `SettingsReq`), in-process client, `local.rs` socket client (blocking `call`, async `Conn` with events) |
| `crates/platform` | Tray, notifications, power, network, browser registration, installing updates (`update/`), per OS |
| `crates/cli`, `crates/nmh`, `extension/` | `ldm-cli`, a client of the app (`connect.rs` starts `libre-download-manager --exit-when-idle` when none runs, `get.rs`, `queue.rs`, `show.rs`); browser helper; browser add-on (`just extension`) |
| `xtask/src/` | `main.rs` `crash` (kills the app), `bench`, `icons`; `licenses.rs` and `update_info.rs` (for releases); `apps.rs` (build, start, stop the app); the bench's engine runner is `crates/core/examples/fetch.rs` |
| Tests | `crates/core/tests/`, `crates/sched/tests/service.rs`, `crates/testsrv/tests/`, `crates/host/tests/`, `crates/cli/tests/cli.rs` (the binary against an in-process app), `crates/gui/tests/` (`ui.rs`, `copied_links.rs`, `update.rs`, `render.rs`), unit tests in each module |
