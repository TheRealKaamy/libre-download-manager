//! Single instance and the local socket.
//!
//! One host per state folder: an exclusive lock on `host.lock` decides who it is
//! (two launches at once can't both win). The host listens on a local socket
//! (Unix socket in `$XDG_RUNTIME_DIR`, a named pipe on Windows) for length-prefixed
//! JSON-RPC 2.0 requests and answers them with [`Host::handle`]; a second `rdm`
//! forwards `ui.show` there and exits. Event streaming over the socket, and
//! `rdm-cli` as a client of it, are still to do.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use interprocess::local_socket::{GenericFilePath, GenericNamespaced, Name, ToFsName, ToNsName};
use rdm_ipc::api::{ApiError, ErrorCode, Reply, Request};
use rdm_ipc::{MAX_FRAME_BYTES, Response, RpcError, encode_frame};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::{debug, info, warn};

use crate::host::Host;

/// Holding this makes the process the host for its state folder.
#[derive(Debug)]
pub struct HostLock {
    _file: File,
}

/// Who gets to be the host.
#[derive(Debug)]
pub enum Claim {
    Host(HostLock),
    /// Another process holds the lock.
    Taken,
}

/// Try to become the host for `state_dir`.
pub fn claim(state_dir: &Path) -> io::Result<Claim> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state_dir.join("host.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Claim::Host(HostLock { _file: file })),
        Err(std::fs::TryLockError::WouldBlock) => Ok(Claim::Taken),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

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

fn name(state_dir: &Path) -> io::Result<Name<'static>> {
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

fn rpc(method_and_params: &Request, id: u64) -> io::Result<rdm_ipc::Request> {
    let v = serde_json::to_value(method_and_params).map_err(io::Error::other)?;
    let method = v
        .get("method")
        .and_then(|m| m.as_str())
        .unwrap_or_default()
        .to_string();
    Ok(rdm_ipc::Request {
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

/// JSON-RPC error codes: the standard ones, then ours from 1.
fn error_code(c: ErrorCode) -> i64 {
    match c {
        ErrorCode::InvalidRequest => 1,
        ErrorCode::NotFound => 2,
        ErrorCode::Conflict => 3,
        ErrorCode::Internal => 4,
        ErrorCode::Unsupported => 5,
        ErrorCode::Network => 6,
    }
}

/// Answer one JSON-RPC request.
async fn answer(host: &Arc<Host>, body: &[u8]) -> Response {
    let fail = |id, code, message: String| Response {
        jsonrpc: "2.0".into(),
        id,
        result: None,
        error: Some(RpcError { code, message }),
    };
    let rpc: rdm_ipc::Request = match serde_json::from_slice(body) {
        Ok(r) => r,
        Err(e) => return fail(None, -32700, format!("parse error: {e}")),
    };
    let mut v = serde_json::json!({ "method": rpc.method });
    if !rpc.params.is_null() {
        v["params"] = rpc.params;
    }
    let req: Request = match serde_json::from_value(v) {
        Ok(r) => r,
        Err(e) => return fail(rpc.id, -32601, format!("unknown method or bad params: {e}")),
    };
    match host.handle(req).await {
        Ok(reply) => match serde_json::to_value(&reply) {
            Ok(result) => Response {
                jsonrpc: "2.0".into(),
                id: rpc.id,
                result: Some(result),
                error: None,
            },
            Err(e) => fail(rpc.id, -32603, e.to_string()),
        },
        Err(ApiError { code, message }) => fail(rpc.id, error_code(code), message),
    }
}

async fn connection<S>(host: Arc<Host>, mut s: S)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    loop {
        let mut len = [0u8; 4];
        if s.read_exact(&mut len).await.is_err() {
            return;
        }
        let len = u32::from_be_bytes(len);
        if len > MAX_FRAME_BYTES {
            warn!(len, "local socket: frame too large; closing");
            return;
        }
        let mut body = vec![0u8; len as usize];
        if s.read_exact(&mut body).await.is_err() {
            return;
        }
        let resp = answer(&host, &body).await;
        let Ok(frame) = encode_frame(&resp) else {
            return;
        };
        if s.write_all(&frame).await.is_err() {
            return;
        }
    }
}

/// Listen on the socket until the process ends. Call only while holding the
/// [`HostLock`]: a stale socket left by a crash is replaced.
pub async fn serve(host: Arc<Host>, state_dir: PathBuf) -> io::Result<()> {
    use interprocess::local_socket::ListenerOptions;
    use interprocess::local_socket::tokio::prelude::*;
    let listener = ListenerOptions::new()
        .name(name(&state_dir)?)
        .try_overwrite(true)
        .max_spin_time(Duration::from_secs(2))
        .create_tokio()?;
    info!(socket = %socket_path(&state_dir).display(), "listening");
    loop {
        match listener.accept().await {
            Ok(s) => {
                debug!("local socket: client connected");
                tokio::spawn(connection(host.clone(), s));
            }
            Err(e) => {
                warn!(%e, "local socket: accept failed");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}
