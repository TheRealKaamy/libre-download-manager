# The LDM protocol (version 3)

The app (`libre-download-manager`, the host) runs every download. The window,
`ldm-cli` and the browser helper `ldm-nmh` are clients: they ask the host to do
things and listen to what changes. This page describes how a client talks to
the host over the local socket. The Rust types in `crates/ipc/src/api.rs` are
the exact definition; this page explains them.

Version 3 is frozen: it changes only in the ways listed under
[Compatibility](#compatibility). The browser add-on doesn't speak it:
`ldm-nmh` translates between the browser's native messaging and this protocol.

## Transport

One host runs per state folder. It listens on a local socket:

- Linux and other Unix systems: a Unix socket at
  `$XDG_RUNTIME_DIR/ldm-<tag>.sock` (the state folder when `XDG_RUNTIME_DIR`
  isn't set).
- Windows: the named pipe `ldm-<tag>.sock`.

`<tag>` is the 64-bit FNV-1a hash of the state folder's full path, in 16 hex
digits, so two state folders never share a socket. On Linux the runtime
folder belongs to the user alone, so other users can't reach the socket.

Each message is a frame: the body's length as 4 bytes, big-endian, then the body,
UTF-8 JSON. A frame is at most 64 MiB. (The browser's own limit of 1 MiB
applies only between `ldm-nmh` and the browser.)

## Messages

Bodies are JSON-RPC 2.0. A request:

```json
{"jsonrpc": "2.0", "id": 1, "method": "items.start", "params": {"ids": [3]}}
```

Methods without parameters leave `params` out (`null` is accepted too). The
first word of a method names the part of the host that answers it: `app`,
`items`, `queues`, `browser`, `settings`.

The answer has the same `id` and either a `result` or an `error`:

```json
{"jsonrpc": "2.0", "id": 1, "result": "ok"}
{"jsonrpc": "2.0", "id": 2, "result": {"added": {"added": 7}}}
{"jsonrpc": "2.0", "id": 3, "error": {"code": 2, "message": "No download with id 9."}}
```

A result is one value of `Reply`: the string `"ok"`, or an object with one key
that names the kind of answer (`hello`, `snapshot`, `added`, `probed`, ...).
Answers come in the order the requests were sent on that connection.

## Starting a connection

1. Send `app.hello` with your protocol version. The answer carries the host's
   version, its protocol version and its default download folder. When the
   protocol versions differ, stop: tell the user to restart LDM.
2. To follow changes, send `app.subscribe`. From then on the host sends every
   event to this connection as a JSON-RPC notification (no `id`):
   `{"jsonrpc": "2.0", "method": "app.event", "params": {"seq": 41, "event": {...}}}`.
3. Send `app.snapshot`. It holds everything a client shows (downloads, queues,
   categories, live progress, a running countdown, whether LDM is online, the
   speed limit in force) and a `seq`. Drop events whose `seq` isn't above it;
   apply the rest in order.

A client that needs only some downloads or the queues asks for those instead:
`items.get` and `queues.list` carry a `seq` the same way, and they stay small
when the list is long.

If the host sends the event `resync`, this connection fell behind and missed
events: read the snapshot (or what you asked for) again. The connection closes
when the host quits (it sends `quitting` first).

A host that has started to quit closes every new connection at once, before it
answers anything. A client whose connection closes before the answer to
`app.hello` can connect again once that LDM has exited, or start LDM itself
(`ldm-cli` does).

The host reads the live progress before the list, in `app.snapshot` and in
`items.get`. A run's final status is saved before the run ends, so a download
with no live progress in an answer shows its final status there.

## Methods

Parameters in brackets are optional. Ids are numbers. "Item" means a download in
the list.

### app

| Method | Parameters | Answer |
|---|---|---|
| `app.hello` | `protocol` | `hello`: `version`, `protocol`, `default_dir`, `updates` (the host looks for new versions) |
| `app.snapshot` | | `snapshot` |
| `app.subscribe` | | `ok`, then events |
| `app.diagnostics` | | `diagnostics`: version, OS, memory, threads, folders |
| `app.set_when_done` | `id`, `action` (`null` clears) | `ok` |
| `app.set_group_action` | `ids`, `action` | `ok` |
| `app.cancel_countdown` | | `ok` |
| `app.run_countdown_now` | | `ok` |
| `app.show_ui` | [`add_url`], [`batch`], [`quit`] | `ok`; refused (`unsupported`) when the host has no window |
| `app.focused` | | `ok`; the user opened LDM or came back to it, so the host looks for links they copied (event `links_copied`) |
| `app.quit` | | `ok`; the host pauses its downloads and quits |
| `app.check_updates` | | `update`: the newer version or `null`; refused (`unsupported`) when the host doesn't look for updates, `network` when it couldn't |
| `app.skip_update` | `version` | `ok`; that version isn't offered again (`app.check_updates` still finds it) |
| `app.install_update` | [`when_idle`] | `ok` at once; the host downloads the newer version, installs it, and closes and opens again as that version. With `when_idle` it installs it only once no download runs. Sent again while this goes on, it only changes `when_idle`. Refused when this copy can't update itself (`unsupported`) or no newer version was found (`conflict`) |
| `app.cancel_update` | | `ok`; refused (`conflict`) once the new version is being installed |

A newer version is:

- `version`, `summary` (a few lines of what's new) and `notes` (the release
  page),
- `can_install`: this copy of LDM can install it, and `size`: the bytes to
  download then,
- `step`: `offered`, `downloading`, `waiting` (for downloads to finish),
  `installing` or `failed`,
- `received`: the bytes downloaded so far, and `error`: why it failed, for the
  user.

The host offers it in the event `update_available` and in the snapshot's
`update`. While it is installed, the event `update_changed` tells how it goes.

### items

| Method | Parameters | Answer |
|---|---|---|
| `items.probe` | `url`, [`referer`], [`cookies`], [`user_agent`] | `probed`: final address, file name, size, whether it can resume, folder, checksum |
| `items.add` | an add request (below) | `added`: `added` (the new id), `duplicate` or `existing` |
| `items.start` | `ids` | `ok` |
| `items.pause` | `ids` | `ok` |
| `items.pause_all` | | `ok` |
| `items.remove` | `ids`, [`delete_files`] | `ok` |
| `items.remove_completed` | | `ok` |
| `items.update` | `id`, `patch` (`url`, `description`, `referer`, `category`, `checksum`) | `ok` |
| `items.set_speed_limit` | `id`, `limit` (bytes per second, `null` for none) | `ok` |
| `items.watch_detail` | `id` (`null` stops) | `ok`; `detail` events follow for that item |
| `items.get` | `ids` | `items`: `seq`, `items` (the ones in the list, in the order asked), `progress` (of those that run) |

An add request has `url` and, all optional: `dest_dir`, `file_name`,
`description`, `referer`, `category`, `queue`, `start`, `on_duplicate`
(`rename`, `overwrite` or `show_existing`), `checksum`, `cookies`,
`user_agent`, `headers` (a list of `[name, value]` pairs). When the answer is
`duplicate`, ask the user and send the request again with `on_duplicate`.

### queues

| Method | Parameters | Answer |
|---|---|---|
| `queues.create` | `name`, `kind` (`download` or `sync`) | `queue_created`: the new id |
| `queues.update` | `id`, `patch` (`name`, `max_parallel`, `retry_cap`, `schedule`, `actions`) | `ok` |
| `queues.delete` | `id` | `ok` |
| `queues.start` | `id` | `ok` |
| `queues.stop` | `id` | `ok` |
| `queues.set_order` | `id`, `ids` | `ok` |
| `queues.move_items` | `ids`, `to` (`null`: out of any queue) | `ok` |
| `queues.set_category` | `name`, `extensions`, [`folder`] | `ok` |
| `queues.list` | | `queues`: `seq`, `queues` |

In a patch, a field left out stays as it is. For `retry_cap` and `schedule`,
`null` clears the value.

### browser

| Method | Parameters | Answer |
|---|---|---|
| `browser.capture` | `url` and what the browser knows (`referer`, `cookies`, `user_agent`, `file_name`, `size`, `mime`, `forced`) | `captured`: `true` when LDM takes it |
| `browser.take` | | `captures`: the downloads LDM took, oldest first |
| `browser.capture_links` | `links` (each `url`, [`text`], [`cookies`]), [`page`], [`user_agent`] | `ok` |
| `browser.take_links` | | `link_batches` |
| `browser.list` | | `browsers` |
| `browser.setup` | `id` (`chrome`, `edge`, `brave`, `vivaldi`, `chromium`, `firefox`, `librewolf`) | `browser_setup` |

### settings

| Method | Parameters | Answer |
|---|---|---|
| `settings.get` | | `settings`: every setting |
| `settings.update` | the settings to change | `ok`, or an error when one is out of range (then nothing changes) |
| `settings.autostart` | | `autostart`: `supported`, `on` |
| `settings.set_autostart` | `on` | `ok` |
| `settings.free_space` | `dir` | `free_space`: bytes, or `null` when unknown |

Setting names are those of `Settings` in `crates/model/src/settings.rs`.

## Events

An event is `{"type": ..., "data": ...}` inside `params.event`, with its
`seq` next to it.

| Type | Data | Meaning |
|---|---|---|
| `item_added` | an item | A download was added. |
| `item_changed` | an item | Its status, name, folder, queue or another field changed. |
| `item_removed` | id | It was removed. |
| `progress` | list of live progress | Running downloads, at most 5 times a second while something changes. |
| `idle` | id | It stopped running: drop its live progress. |
| `detail` | detail | Connections and the full part map of the watched item. |
| `queue_changed` | a queue | A queue was created or changed, started or stopped. |
| `queue_removed` | id | A queue was deleted. |
| `categories_changed` | list of categories | |
| `settings_changed` | every setting | After a change. |
| `countdown` | action, reason, deadline | A "when done" action runs at the deadline unless cancelled. |
| `countdown_cancelled` | | The countdown ended: cancelled, or its action started. |
| `network` | `online` | The network went away (downloads paused) or came back. |
| `global_limit` | bytes per second or `null` | The speed limit in force changed. |
| `show_ui` | `add_url`, `batch`, `quit` | Someone asked for the window. |
| `links_copied` | a list of addresses | The user copied these download links. The window offers to add them. |
| `captured` | | LDM took a download from the browser (`browser.take` fetches it). |
| `finished` | `id`, `by_queue` | A download finished. |
| `notice` | `level`, `text`, [`item`] | A message for the user. |
| `update_available` | a newer version | The host found a newer version of LDM. |
| `update_changed` | a newer version | Installing it went on, failed or was cancelled. |
| `resync` | | This connection missed events: read the snapshot again. |
| `quitting` | | The host is shutting down. |

## Errors

| Code | Name | Meaning |
|---|---|---|
| 1 | invalid request | The request was wrong. |
| 2 | not found | No such download, queue or browser. |
| 3 | conflict | It can't be done in this state (a name that is taken, for example). |
| 4 | internal | Something failed inside LDM (also JSON-RPC's -32603). |
| 5 | unsupported | Not possible here (a window from a host without one, for example). |
| 6 | network | The server couldn't be reached or answered with an error. |

A request the host can't read at all gets a standard JSON-RPC code instead:
-32700 (not JSON) or -32601 (unknown method, or parameters of the wrong
shape). Treat these as "invalid request". The `message` is written for the
user and can be shown as it is.

## Compatibility

Within version 3, only these changes are made:

- New optional fields in parameters, answers, views and events. A peer that
  doesn't know a field ignores it; one that misses a field uses its default.
- New methods. An older host refuses them as an invalid request.
- New events and new kinds of answer. A client skips an event it can't read.

Everything else raises the version: renaming or removing a method, field or
event, changing a field's type or meaning, making a field required, and adding a
value to a list of words that appears in views or events (a new download status,
for example), because an older client would fail to read the whole event.

## History

- Version 3, later additions (LDM 0.15.0): `app.focused` and the event
  `links_copied`; `app.install_update`, `app.cancel_update`, the event
  `update_changed`, and `size`, `step`, `received` and `error` of a newer
  version.
- Version 3, later additions (LDM 0.14.0): `app.check_updates`,
  `app.skip_update`, the event `update_available`, `update` in the snapshot,
  `updates` in `hello`.
- Version 3 (LDM 0.14.0): `items.get` and `queues.list`, frames up to
  64 MiB, and new connections closed while the host quits. It also marks the
  changes that went in after the first builds that said version 2 (between
  LDM 0.9.0 and 0.10.0): settings are read and changed as a whole
  (`settings.get`, `settings.update`, the event `settings_changed`), and in a
  queue patch `null` clears `retry_cap` or `schedule` while a field left out
  stays as it is. Those builds and later ones said the same version but didn't
  understand each other; now they don't connect.
- Version 2: requests grouped by service (`app.*`, `items.*` and so on).
- Version 1: the first protocol.
