# rdm

A cross-platform download accelerator written in Rust (working name). It runs on
Linux, Windows, and macOS, with an Android core later.

The focus is raw speed (dynamic segmentation, connection reuse, adaptive connection
count, multiple IPs and sources) and resume that never fails (crash-safe journal,
identity validation, URL swap with overlap verification, refresh-address from the
browser).

> Status: early work. The engine and `rdm-cli get` come first. The UI comes later.

## Layout

| Path | What |
|------|------|
| `crates/core` | Engine: probe, allocator, workers, writer, journal trait, limiter, transports |
| `crates/catalog` | SQLite catalog and journal |
| `crates/sched` | Queues, scheduler, quotas |
| `crates/platform` | OS integration |
| `crates/ipc` | Protocol between the host and its clients |
| `crates/gui` | egui UI |
| `crates/host` | `rdm` host binary |
| `crates/cli` | `rdm-cli` |
| `crates/nmh` | Native-messaging host for the browser extension |
| `crates/testsrv` | Fault-injecting HTTP/HTTPS/FTP test server |
| `extension/` | MV3 browser extension (later) |
| `xtask/` | Bench, crash harness, packaging helpers |

## Develop

```sh
cargo build --workspace
cargo nextest run --workspace          # cargo install cargo-nextest
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
cargo deny check                       # cargo install cargo-deny
cargo run -p rdm-testsrv -- --help
cargo run -p rdm-cli -- get <URL>
cargo xtask bench
```

## Clean room

This project is an independent implementation. Behavior parity is derived only from
public documentation and normal use. No vendor code, text, or assets are used.
