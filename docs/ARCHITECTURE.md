# How LDM works

This page gives you the big picture: which programs there are, what each crate
does, and how a download moves from a link to a finished file. The code
comments have the details.

## Programs

- **`libre-download-manager`** is the app. Only one copy runs at a time. It
  holds the download engine, the download list, the scheduler, the tray icon
  and the window. Closing the window keeps it running in the tray.
  `libre-download-manager --headless` runs it without a window.
- **`ldm-cli`** is the command line tool. It is a client of the app: each
  command is a request over the socket. When no app runs, it starts
  `libre-download-manager --exit-when-idle`, which has no window and quits a
  few seconds after its work is done. So only the app ever writes the download
  list.
- **`ldm-nmh`** is a small helper that the browser starts. It passes messages
  between the browser add-on and the app (this is called native messaging).
- **`extension/`** is the browser add-on, written in TypeScript.

The app listens on a local socket (a named pipe on Windows). Clients send
JSON-RPC 2.0 messages, each one prefixed with its length. The message types
live in `crates/ipc`. When a second copy of `libre-download-manager` starts, it
finds the first one through this socket and hands over to it. A client that
sends `app.subscribe` also gets every event, as `app.event` messages between
the answers (this is how `ldm-cli` follows a download).

## Crates

| Crate | What it does |
|-------|--------------|
| `core` | The download engine: checking a link, splitting the file, connections, writing to disk, resume, speed limits. Pure Rust with no UI or database, so it can run on Android later. |
| `catalog` | The download list, queues, categories, settings and the engine's journal, all in one SQLite file, run on a thread of its own. |
| `sched` | Schedules, queues, download limits over time, and "when done" actions. |
| `platform` | Everything that differs between Linux, Windows and macOS: tray, notifications, sleep and shut down, network state, browser setup. |
| `ipc` | The messages between the app and its clients. |
| `host` | The `libre-download-manager` program itself: the services that answer requests and tie the engine, catalog and scheduler together. |
| `gui` | The window, built with egui. It only talks to the host through the `ipc` types. |
| `cli` | `ldm-cli`, a client of the app. |
| `nmh` | `ldm-nmh`, the browser helper. |
| `testsrv` | A local test server for HTTP, HTTPS and FTP that can act like a bad server on purpose. |
| `xtask` | Tools: the crash test (kills the app while it downloads), the benchmark and icon drawing. The benchmark runs the engine alone with `core/examples/fetch.rs`, and through the app with `ldm-cli`. |

## A download, step by step

### 1. Checking the link

LDM first asks the server about the file: its size, its name, whether it
supports range requests (asking for one piece of the file), and anything that
identifies this exact version of the file, like the ETag and Last-Modified
headers. This identity is saved. Later, resume uses it to tell whether the
file changed.

### 2. Splitting the file

`core/src/alloc.rs` keeps a table of parts (called segments). Each connection
works on one part. When a connection is free, it gets work in this order:

1. a piece left over by a connection that failed, next to where it already is
2. the biggest left-over piece
3. half of a part that someone else is still downloading, split so that both
   connections should finish at about the same time
4. near the end, a copy of the slowest part, to race it
5. nothing, and the connection closes

A connection only writes bytes it has claimed in the table, and each byte can
be claimed once. So two connections never write the same place, even while
racing.

LDM starts with the most connections allowed (16 by default, up to 32). If the
server pushes back (HTTP 429 or 503, or refused connections), LDM lowers the
number and remembers it for that server for a week. While things go well, it
tries a few more now and then, and keeps them if the speed goes up.

### 3. Connections

LDM talks HTTP/1.1 through hyper, with rustls for TLS. Each connection is its
own TCP socket, so LDM decides when to reuse a connection, drain it or close
it. After a part is done, the same connection asks for the next part instead of
opening a new one.

Every range request carries `If-Range` with the file's ETag. If the file on the
server changed, the server sends the whole new file instead of a piece, and LDM
notices.

### 4. Writing to disk

While downloading, the file is called `name.ldm-part` and sits next to where
the final file goes. LDM checks for free space first and makes the file its full
size up front (as a sparse file, so it doesn't fill the disk with zeros).

Each connection collects data in a buffer and writes it out in large blocks.
All buffers together share one memory budget, and only a few writes run at a
time. When the disk is slow, connections simply wait, and TCP slows the server
down.

When everything is saved, LDM checks the size, checks the checksum if there is
one, and renames the file to its final name. It never replaces a file that is
already there.

### 5. The journal: surviving a crash

Every few seconds, LDM writes down which bytes are safely on disk. The order
matters:

1. Take a copy of the parts table.
2. Flush the file to disk (fsync).
3. Save the table in SQLite, in one transaction.

Because the flush happens before the journal is saved, the journal never claims
more than what is really on disk. After a crash, a power cut or `kill -9`, LDM
reads the journal and downloads only what was not saved yet. A new download
writes its journal entry before it creates the `.ldm-part` file, so there is
never a temp file that LDM doesn't know about.

`just crash` tests this: it kills downloads at random moments, resumes them and
compares the result byte by byte.

### 6. Resume

Before resuming, LDM asks the server for a small piece of the file that it
already has (64 KiB). One request tells it two things: whether the identity
still matches, and whether those bytes are still the same. If the file
changed, LDM says so and doesn't mix old and new bytes.

If a link expired, you can give LDM a new address for the same download. LDM
checks that the new address gives the same file (size, identity and a sample of
bytes) before using it.

### 7. Problems along the way

- A connection that fails or stalls gives its unfinished piece back to the
  table, and another connection picks it up.
- Failed downloads are retried after short waits: 1, 2, 4 and 8 s, then every
  15 s. A server that asks for a longer wait (Retry-After) gets it. An attempt
  that saved new bytes starts the count again, so a download that keeps moving
  never gives up.
- When the network goes away, downloads pause without using up retries, and go
  on when it comes back.
- When the disk is full, the download pauses and goes on once there is space.

### 8. Who decides what

The transfer has two halves. `core/src/download/engine/state.rs` holds every
decision: when to open another connection, what to do after each kind of
fault, when to save progress, and how the transfer ends. It is plain code with
no tasks, sockets or clock: it gets each event with the current time and
answers with what to do. `engine/mod.rs` is the loop that does the work: it
starts connections, waits for events and carries out the answers. So the rules
are tested in `state/tests.rs` with simulated time, thousands of transfers in
a second, and the loop is tested against testsrv.

## The host

Every client (the window, `ldm-cli`, the browser helper, a second launch)
sends the host requests and listens to its events, all defined in `ipc`. A
request belongs to one group, and its method name says which:
`app.*`, `items.*`, `queues.*`, `browser.*` or `settings.*`. The first request
of a client is `app.hello`, which checks that both sides speak the same
protocol version. `docs/PROTOCOL.md` describes the socket protocol for
writers of other clients.

`host/src/host.rs` hands each request to the service of its group. Each
service is a module that keeps its own state and its own background tasks:
`app` (the snapshot, "when done" actions, quitting), `items` (adding,
starting, pausing, editing, progress), `queues` (queue runs and the
scheduler), `browser` (downloads taken from the browser, browser setup) and
`settings`. They share one `Ctx` with the download manager, the configuration,
the event stream and the catalog.

The catalog is SQLite, which blocks. It runs on its own thread, and the
services send it work with `db.call(|c| ...)` and wait for the answer without
blocking the async tasks. One call can do several reads and writes, so a
request usually needs only one or two.

The user's settings are one type, `Settings` in `ldm-model`: a field per
setting, each with its default and its allowed range. Each one is stored under
its own key. `settings.get` answers all of them, `settings.update` changes
some (all are checked first), and every client then gets the whole new
`Settings` in an event.

### Updating LDM

`host/src/updates/` looks for a newer version once a day, and installs it when
the user asks. `release.rs` reads the signed `update.json` of the release.
`install.rs` downloads the package with the same engine as every other
download and checks its SHA-256. Then `platform/src/update/` installs it:

- On Linux the `install.sh` of the new package replaces the files while LDM
  runs. LDM closes and becomes the new program in the same process.
- On Windows a running program can't be replaced. The new `.msi` asks LDM to
  close, replaces the files and starts LDM again.

Both `install.sh` and the `.msi` leave a note that says where they put LDM. A
copy without a note that fits is never replaced: a portable folder, for
example, or a package of a Linux distribution.

Before LDM closes for an update, it stores what is running. The next start
continues it and tells the user if the update worked.

## The window

The GUI uses egui (through eframe and wgpu). There is one set of shared widgets
in `crates/gui/src/widgets`, and all colors and sizes come from
`crates/gui/src/theme.rs`. The window doesn't redraw while nothing changes, so
an idle LDM uses no CPU.

The bundled fonts cover Latin, Greek and Cyrillic. When text has a character
none of them has (a Persian or Japanese file name), `fallback.rs` finds a
system font for it on a background thread (fontconfig on Linux, the fonts
Windows ships per script) and adds it behind the UI font. Nothing is read
until such text shows up. egui doesn't order text by direction, so `bidi.rs`
lays out text that has right-to-left letters in reading order. Text fields
keep egui's typing order.

`LdmApp` holds the connection to the host, the store (what the host told it),
the main window and a list of the other open windows. Each of those windows is
a component (`crates/gui/src/win`): a struct with its own state that implements
`Window`. Its `show` reads what the app shares and changes nothing else; it
returns what should happen instead (send a request, close, open another window,
change a setting), and the app does it after drawing. Each request remembers
which window sent it, so the answer goes back to that window's `on_reply`.

Forms are lists of fields (`widgets/binder.rs`): each field names its label,
its control and the part of a draft value it edits, and one function draws the
list. Options edits a copy of `Settings`, a queue's Settings page a small
draft of the queue, Properties a draft of the download. There is one rule for
when changes are saved. Windows for settings and queues save each change at
once (a text field when you leave it or press Enter). Dialogs that create or
change a download save nothing until OK.

On Wayland the desktop tells a window when to draw, and a window that nobody can
see (covered, or on another workspace) isn't told. So LDM never waits for the
screen while it draws. And if the main window can't close because it is hidden,
LDM ends without it, a few seconds after everything is saved.

`just renders` draws the screens into PNG files without opening a window. This
is how we check GUI changes.

## Tests

| What | Where |
|------|-------|
| Small pure pieces (allocator, limiter, schedules, rules) | unit tests in each module |
| Rules the allocator must always keep | `crates/core/tests/alloc_prop.rs` (proptest) |
| The engine against a misbehaving server | `crates/core/tests/download.rs` and others |
| Queues with real downloads | `crates/sched/tests/service.rs` |
| The GUI | `crates/gui/tests/ui.rs`, and pictures from `render.rs` |
| Crash safety | `just crash` |
| Random fault mixes | `just fuzz` |
| Speed | `just bench` |

Every test starts its own testsrv on free local ports, so tests run in
parallel and never touch the internet. testsrv makes up file contents from a
seed, so any byte can be checked without storing big files.

You control testsrv with query parameters, for example:

```
/file/x.bin?size=64MiB&rate=1MB             64 MiB at 1 MB/s per connection
/file/x.bin?size=8MiB&drop_after=1MiB       cut each response off after 1 MiB
/file/x.bin?size=8MiB&max_conns=4           allow only 4 connections
/file/x.bin?size=8MiB&version_after=3       the file changes on the 3rd request
/file/x.bin?size=8MiB&version_every=2       the file changes on every 2nd request
/file/x.bin?size=8MiB&no_range=1            the server ignores range requests
```

`crates/testsrv/src/faults.rs` lists all of them.
