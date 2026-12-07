//! The client side of the local socket: where a host for a state folder listens,
//! and one request/reply round trip (blocking). Used by a second `rdm` launch,
//! `rdm-nmh` and (later) `rdm-cli`; the host's server is in `rdm-host`.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use interprocess::local_socket::{GenericFilePath, GenericNamespaced, Name, ToFsName, ToNsName};

use crate::api::{Reply, Request};
use crate::{MAX_FRAME_BYTES, Response, encode_frame};

/// FNV-1a of the state folder, so different state folders get different sockets.
fn tag(state_dir: &Path) -> String {
    let p = state_dir
        .canonicalize()
        .unwrap_or_else(|_| state_dir.to_path_buf());
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in p.to_string_lossy().bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Where the socket lives (a path on Unix, a pipe name on Windows).
pub fn socket_path(state_dir: &Path) -> PathBuf {
    let file = format!("rdm-{}.sock", tag(state_dir));
    if cfg!(windows) {
        return PathBuf::from(file);
    }
    // Per-user, mode 0700, cleared at logout; the state folder otherwise.
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|d| d.is_absolute() && d.is_dir())
        .unwrap_or_else(|| state_dir.to_path_buf())
        .join(file)
}

pub fn name(state_dir: &Path) -> io::Result<Name<'static>> {
    let p = socket_path(state_dir);
    if cfg!(windows) {
        p.to_string_lossy()
            .into_owned()
            .to_ns_name::<GenericNamespaced>()
    } else {
        p.to_fs_name::<GenericFilePath>()
            .map(|n: Name<'_>| n.into_owned())
    }
}

fn rpc(method_and_params: &Request, id: u64) -> io::Result<crate::Request> {
    let v = serde_json::to_value(method_and_params).map_err(io::Error::other)?;
    let method = v
        .get("method")
        .and_then(|m| m.as_str())
        .unwrap_or_default()
        .to_string();
    Ok(crate::Request {
        jsonrpc: "2.0".into(),
        id: Some(id),
        method,
        params: v.get("params").cloned().unwrap_or(serde_json::Value::Null),
    })
}

/// Send one request to the running host (blocking; retries for up to `wait`
/// while it starts up).
pub fn call(state_dir: &Path, req: &Request, wait: Duration) -> io::Result<Result<Reply, String>> {
    use interprocess::local_socket::Stream;
    use interprocess::local_socket::traits::Stream as _;
    let deadline = std::time::Instant::now() + wait;
    let mut s = loop {
        match Stream::connect(name(state_dir)?) {
            Ok(s) => break s,
            Err(e) if std::time::Instant::now() >= deadline => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    let frame = encode_frame(&rpc(req, 1)?).map_err(io::Error::other)?;
    s.write_all(&frame)?;
    let mut len = [0u8; 4];
    s.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len);
    if len > MAX_FRAME_BYTES {
        return Err(io::Error::other("reply too large"));
    }
    let mut body = vec![0u8; len as usize];
    s.read_exact(&mut body)?;
    let resp: Response = serde_json::from_slice(&body).map_err(io::Error::other)?;
    Ok(match (resp.result, resp.error) {
        (_, Some(e)) => Err(e.message),
        (Some(v), None) => serde_json::from_value(v).map_err(|e| e.to_string()),
        (None, None) => Err("empty reply".into()),
    })
}
