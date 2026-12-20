# The rdm protocol (version 2)

The app (`rdm`, the host) runs every download. The window, `rdm-cli` and the
browser helper `rdm-nmh` are clients: they ask the host to do things and listen
to what changes. This page describes how a client talks to the host over the
local socket. The Rust types in `crates/ipc/src/api.rs` are the exact
definition; this page explains them.

Version 2 is frozen: it changes only in the ways listed under
[Compatibility](#compatibility). The browser add-on doesn't speak it:
`rdm-nmh` translates between the browser's native messaging and this protocol.

## Transport

One host runs per state folder. It listens on a local socket:

- Linux and other Unix systems: a Unix socket at
  `$XDG_RUNTIME_DIR/rdm-<tag>.sock` (the state folder when `XDG_RUNTIME_DIR`
  isn't set).
- Windows: the named pipe `rdm-<tag>.sock`.

`<tag>` is the 64-bit FNV-1a hash of the state folder's full path, in 16 hex
digits, so two state folders never share a socket. On Linux the runtime
folder belongs to the user alone, so other users can't reach the socket.

Each message is a frame: the body's length as 4 bytes, big-endian, then the body,
UTF-8 JSON. A frame is at most 1 MiB.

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
   protocol versions differ, stop: tell the user to restart rdm.
2. To follow changes, send `app.subscribe`. From then on the host sends every
   event to this connection as a JSON-RPC notification (no `id`):
   `{"jsonrpc": "2.0", "method": "app.event", "params": {"seq": 41, "event": {...}}}`.
3. Send `app.snapshot`. It holds everything a client shows (downloads, queues,
   categories, live progress, a running countdown, whether rdm is online, the
   speed limit in force) and a `seq`. Drop events whose `seq` isn't above it;
   apply the rest in order.

If the host sends the event `resync`, this connection fell behind and missed
events: read the snapshot again. The connection closes when the host quits (it
sends `quitting` first).

## Methods

Parameters in brackets are optional. Ids are numbers. "Item" means a download in
the list.

### app

| Method | Parameters | Answer |
|---|---|---|
| `app.hello` | `protocol` | `hello`: `version`, `protocol`, `default_dir` |
| `app.snapshot` | | `snapshot` |
| `app.subscribe` | | `ok`, then events |
| `app.diagnostics` | | `diagnostics`: version, OS, memory, threads, folders |
| `app.set_when_done` | `id`, `action` (`null` clears) | `ok` |
| `app.set_group_action` | `ids`, `action` | `ok` |
| `app.cancel_countdown` | | `ok` |
| `app.run_countdown_now` | | `ok` |
| `app.show_ui` | [`add_url`], [`batch`], [`quit`] | `ok`; refused (`unsupported`) when the host has no window |
| `app.quit` | | `ok`; the host pauses its downloads and quits |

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

In a patch, a field left out stays as it is. For `retry_cap` and `schedule`,
`null` clears the value.

### browser

| Method | Parameters | Answer |
|---|---|---|
| `browser.capture` | `url` and what the browser knows (`referer`, `cookies`, `user_agent`, `file_name`, `size`, `mime`, `forced`) | `captured`: `true` when rdm takes it |
| `browser.take` | | `captures`: the downloads rdm took, oldest first |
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
| `captured` | | rdm took a download from the browser (`browser.take` fetches it). |
| `finished` | `id`, `by_queue` | A download finished. |
| `notice` | `level`, `text`, [`item`] | A message for the user. |
| `resync` | | This connection missed events: read the snapshot again. |
| `quitting` | | The host is shutting down. |

## Errors

| Code | Name | Meaning |
|---|---|---|
| 1 | invalid request | The request was wrong. |
| 2 | not found | No such download, queue or browser. |
| 3 | conflict | It can't be done in this state (a name that is taken, for example). |
| 4 | internal | Something failed inside rdm (also JSON-RPC's -32603). |
| 5 | unsupported | Not possible here (a window from a host without one, for example). |
| 6 | network | The server couldn't be reached or answered with an error. |

A request the host can't read at all gets a standard JSON-RPC code instead:
-32700 (not JSON) or -32601 (unknown method, or parameters of the wrong
shape). Treat these as "invalid request". The `message` is written for the
user and can be shown as it is.

## Compatibility

Within version 2, only these changes are made:

- New optional fields in parameters, answers, views and events. A peer that
  doesn't know a field ignores it; one that misses a field uses its default.
- New methods. An older host refuses them as an invalid request.
- New events and new kinds of answer. A client skips an event it can't read.

Everything else raises the version: renaming or removing a method, field or
event, changing a field's type or meaning, making a field required, and adding a
value to a list of words that appears in views or events (a new download status,
for example), because an older client would fail to read the whole event.
