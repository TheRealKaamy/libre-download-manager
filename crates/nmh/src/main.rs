//! `ldm-nmh`: the browser's native-messaging host.
//!
//! The browser starts it for the LDM extension and talks over stdin/stdout: each
//! message is a 4-byte length in the machine's byte order, then UTF-8 JSON. It
//! relays the extension's requests to the LDM host over its local socket, starting
//! the host (in the tray) first if it isn't running, and answers:
//! - `{"type":"capture", url, referer, cookies, user_agent, file_name, size, mime,
//!   forced}`, answered with `{"taken": bool}`: LDM takes the download (the browser cancels
//!   its own) or leaves it to the browser;
//! - `{"type":"links", page, user_agent, links: [{url, text, cookies}]}`,
//!   answered with `{"taken": bool}`: several links chosen at once (a selection
//!   on a page);
//! - `{"type":"ping"}`, answered with `{"ok": true, "version": "..."}`.
//!
//! Any failure answers `{"error": "..."}`; the extension then lets the browser
//! download the file as usual.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use ldm_ipc::api::BrowserReq;
use ldm_ipc::api::{Capture, LinkBatch, Reply, Request};
use serde_json::{Value, json};

/// Browsers send at most 64 MiB to a host. A list of every link on a big page,
/// with cookies, stays well under this; anything larger is refused rather than
/// read into memory.
const MAX_IN: u32 = 16 << 20;

/// One message from the browser, `None` at the end of input.
fn read_msg(r: &mut impl Read) -> io::Result<Option<Value>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_ne_bytes(len);
    if len > MAX_IN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "message too large",
        ));
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn write_msg(w: &mut impl Write, v: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(v).map_err(io::Error::other)?;
    let len = u32::try_from(body.len()).map_err(io::Error::other)?;
    w.write_all(&len.to_ne_bytes())?;
    w.write_all(&body)?;
    w.flush()
}

/// The `libre-download-manager` program next to this one.
fn ldm_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let p = exe.parent()?.join(if cfg!(windows) {
        "libre-download-manager.exe"
    } else {
        "libre-download-manager"
    });
    p.is_file().then_some(p)
}

/// Start the host in the tray, detached: the browser ends this process (and on
/// Windows its job) when the message is answered.
fn start_host(exe: &Path) -> io::Result<()> {
    let mut c = Command::new(exe);
    c.arg("--minimized")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB.
        const FLAGS: u32 = 0x0000_0008 | 0x0000_0200 | 0x0100_0000;
        c.creation_flags(FLAGS);
        if c.spawn().is_ok() {
            return Ok(());
        }
        // The browser's job may not allow breaking away.
        c.creation_flags(0x0000_0008 | 0x0000_0200);
    }
    c.spawn().map(|_| ())
}

/// Send `req` to the host, starting it if needed.
fn call(state_dir: &Path, req: &Request) -> Result<Reply, String> {
    match ldm_ipc::local::call(state_dir, req, Duration::from_millis(300)) {
        Ok(r) => return r,
        Err(e) => eprintln!("ldm-nmh: host not reachable ({e}); starting it"),
    }
    let exe = ldm_exe().ok_or("LDM isn't installed next to ldm-nmh")?;
    start_host(&exe).map_err(|e| format!("couldn't start LDM: {e}"))?;
    ldm_ipc::local::call(state_dir, req, Duration::from_secs(20))
        .map_err(|e| format!("LDM didn't start: {e}"))?
}

/// The answer to one message.
fn answer(msg: &Value, call: &mut dyn FnMut(&Request) -> Result<Reply, String>) -> Value {
    match msg.get("type").and_then(Value::as_str) {
        Some("ping") => json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") }),
        Some("capture") => {
            let c: Capture = match serde_json::from_value(msg.clone()) {
                Ok(c) => c,
                Err(e) => return json!({ "error": format!("bad capture message: {e}") }),
            };
            match call(&Request::Browser(BrowserReq::Capture(c))) {
                Ok(Reply::Captured(taken)) => json!({ "taken": taken }),
                Ok(other) => json!({ "error": format!("unexpected reply: {other:?}") }),
                Err(e) => json!({ "error": e }),
            }
        }
        Some("links") => {
            let b: LinkBatch = match serde_json::from_value(msg.clone()) {
                Ok(b) => b,
                Err(e) => return json!({ "error": format!("bad links message: {e}") }),
            };
            match call(&Request::Browser(BrowserReq::CaptureLinks(b))) {
                Ok(Reply::Captured(taken)) => json!({ "taken": taken }),
                Ok(other) => json!({ "error": format!("unexpected reply: {other:?}") }),
                Err(e) => json!({ "error": e }),
            }
        }
        other => json!({ "error": format!("unknown message type {other:?}") }),
    }
}

fn main() {
    let state_dir = ldm_platform::paths::data_dir();
    let (stdin, stdout) = (io::stdin(), io::stdout());
    let (mut input, mut output) = (stdin.lock(), stdout.lock());
    let mut relay = |r: &Request| call(&state_dir, r);
    loop {
        let msg = match read_msg(&mut input) {
            Ok(Some(m)) => m,
            Ok(None) => return,
            Err(e) => {
                eprintln!("ldm-nmh: {e}");
                let _ = write_msg(&mut output, &json!({ "error": e.to_string() }));
                return;
            }
        };
        let reply = answer(&msg, &mut relay);
        if write_msg(&mut output, &reply).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(v: &Value) -> Vec<u8> {
        let mut out = Vec::new();
        write_msg(&mut out, v).unwrap();
        out
    }

    #[test]
    fn frames_round_trip_and_end_cleanly() {
        let mut buf = frame(&json!({"type": "ping"}));
        buf.extend(frame(&json!({"type": "capture", "url": "https://h/a.zip"})));
        let mut r = io::Cursor::new(buf);
        assert_eq!(read_msg(&mut r).unwrap().unwrap()["type"], "ping");
        assert_eq!(read_msg(&mut r).unwrap().unwrap()["url"], "https://h/a.zip");
        assert!(read_msg(&mut r).unwrap().is_none());
    }

    #[test]
    fn oversized_and_broken_messages_are_refused() {
        let mut big = (MAX_IN + 1).to_ne_bytes().to_vec();
        big.extend([0u8; 8]);
        assert!(read_msg(&mut io::Cursor::new(big)).is_err());
        let mut bad = 3u32.to_ne_bytes().to_vec();
        bad.extend(b"{x}");
        assert!(read_msg(&mut io::Cursor::new(bad)).is_err());
    }

    #[test]
    fn capture_is_relayed_with_the_browser_context() {
        let msg = json!({
            "type": "capture", "url": "https://h/a.zip", "referer": "https://h/page",
            "cookies": "s=1", "user_agent": "UA", "size": 5, "forced": true
        });
        let mut seen = None;
        let mut fake = |r: &Request| {
            seen = Some(r.clone());
            Ok(Reply::Captured(true))
        };
        assert_eq!(answer(&msg, &mut fake), json!({"taken": true}));
        match seen {
            Some(Request::Browser(BrowserReq::Capture(c))) => {
                assert_eq!(c.cookies.as_deref(), Some("s=1"));
                assert_eq!(c.referer.as_deref(), Some("https://h/page"));
                assert_eq!(c.size, Some(5));
                assert!(c.forced);
            }
            other => panic!("{other:?}"),
        }
        let mut down = |_: &Request| Err("LDM didn't start".to_string());
        assert_eq!(
            answer(&msg, &mut down),
            json!({"error": "LDM didn't start"})
        );
        assert_eq!(answer(&json!({"type": "ping"}), &mut down)["ok"], true);
        assert!(answer(&json!({"type": "nope"}), &mut down)["error"].is_string());
    }

    #[test]
    fn a_list_of_links_is_relayed_with_each_links_cookies() {
        let msg = json!({
            "type": "links", "page": "https://h/list", "user_agent": "UA",
            "links": [
                {"url": "https://h/a.zip", "text": "Part A", "cookies": "s=1"},
                {"url": "https://cdn.h/b.zip"}
            ]
        });
        let mut seen = None;
        let mut fake = |r: &Request| {
            seen = Some(r.clone());
            Ok(Reply::Captured(true))
        };
        assert_eq!(answer(&msg, &mut fake), json!({"taken": true}));
        match seen {
            Some(Request::Browser(BrowserReq::CaptureLinks(b))) => {
                assert_eq!(b.page.as_deref(), Some("https://h/list"));
                assert_eq!(b.links.len(), 2);
                assert_eq!(b.links[0].cookies.as_deref(), Some("s=1"));
                assert_eq!(b.links[0].text.as_deref(), Some("Part A"));
                assert_eq!(b.links[1].cookies, None);
            }
            other => panic!("{other:?}"),
        }
    }
}
