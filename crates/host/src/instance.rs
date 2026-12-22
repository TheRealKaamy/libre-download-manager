//! Single instance and the local socket.
//!
//! One host per state folder: an exclusive lock on `host.lock` decides who it is
//! (two launches at once can't both win). The host listens on a local socket
//! (Unix socket in `$XDG_RUNTIME_DIR`, a named pipe on Windows) for length-prefixed
//! JSON-RPC 2.0 requests and answers them with [`Host::handle`]; a second `libre-download-manager`
//! forwards `app.show_ui` there and exits. A connection that sends
//! `app.subscribe` also gets every event (`ldm-cli` follows downloads this way).
//! A host started by `ldm-cli` quits by itself when idle ([`quit_when_idle`]).

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ldm_ipc::api::{ApiError, AppReq, Event, EventMsg, Request};
use ldm_ipc::local::read_frame;
use ldm_ipc::{EVENT_METHOD, Response, RpcError, encode_frame};
use tokio::io::AsyncWriteExt;
use tokio::sync::{broadcast, mpsc};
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

pub use ldm_ipc::local::{call, name, socket_path};

/// Ask the LDM running for `state_dir` to quit (it pauses its downloads
/// first), and wait until it has let go of the folder. False when none ran.
/// The installer uses this before it replaces or removes LDM's files.
pub fn stop_running(state_dir: &Path, wait: Duration) -> io::Result<bool> {
    if matches!(claim(state_dir)?, Claim::Host(_)) {
        return Ok(false);
    }
    let step = Duration::from_millis(200);
    let mut waited = Duration::ZERO;
    let mut since_ask: Option<Duration> = None;
    while waited < wait {
        if matches!(claim(state_dir)?, Claim::Host(_)) {
            return Ok(true);
        }
        // Ask until a request gets through (a host still starting has no
        // socket yet), and again every second after that: a host that is
        // still starting can answer before it listens for the quit, and then
        // misses it. The answer itself may not come: a quitting host can
        // close the socket first, and asking twice does no harm.
        if since_ask.is_none_or(|t| t >= Duration::from_secs(1)) {
            let asked = call(state_dir, &AppReq::Quit.into(), step).is_ok_and(|r| r.is_ok());
            since_ask = asked.then_some(Duration::ZERO);
        }
        std::thread::sleep(step);
        waited += step;
        since_ask = since_ask.map(|t| t + step);
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "the running LDM didn't quit in time",
    ))
}

/// The socket's clients, and whether the host still takes new ones. One lock
/// decides between a client joining and the host deciding to quit: a client
/// either counts before that decision or is turned away after it, so it never
/// gets answers from a host that is already on its way out.
#[derive(Debug, Clone, Default)]
pub struct Clients(Arc<Mutex<Gate>>);

#[derive(Debug, Default)]
struct Gate {
    count: usize,
    closed: bool,
}

impl Clients {
    fn gate(&self) -> std::sync::MutexGuard<'_, Gate> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many clients are connected now.
    pub fn count(&self) -> usize {
        self.gate().count
    }

    /// Counts one client until the guard is dropped; `None` once closed.
    fn join(&self) -> Option<ClientGuard> {
        let mut g = self.gate();
        if g.closed {
            return None;
        }
        g.count += 1;
        Some(ClientGuard(self.0.clone()))
    }

    /// Take no new clients (the host is quitting). Connected ones stay.
    pub fn close(&self) {
        self.gate().closed = true;
    }

    /// Close if no client is connected and `idle` says there is nothing to
    /// do, in one step; true when it closed.
    pub fn close_if_idle(&self, idle: impl FnOnce() -> bool) -> bool {
        let mut g = self.gate();
        if g.count == 0 && !g.closed && idle() {
            g.closed = true;
            return true;
        }
        false
    }
}

struct ClientGuard(Arc<Mutex<Gate>>);

impl Drop for ClientGuard {
    fn drop(&mut self) {
        let mut g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        g.count = g.count.saturating_sub(1);
    }
}

fn response(id: Option<u64>, result: Result<serde_json::Value, RpcError>) -> Response {
    let (result, error) = match result {
        Ok(v) => (Some(v), None),
        Err(e) => (None, Some(e)),
    };
    Response {
        jsonrpc: "2.0".into(),
        id,
        result,
        error,
    }
}

fn rpc_error(code: i64, message: String) -> RpcError {
    RpcError { code, message }
}

/// The typed request in a JSON-RPC frame, with its id, or the error answer.
fn parse(body: &[u8]) -> Result<(Option<u64>, Request), Response> {
    let rpc: ldm_ipc::Request = serde_json::from_slice(body)
        .map_err(|e| response(None, Err(rpc_error(-32700, format!("parse error: {e}")))))?;
    let mut v = serde_json::json!({ "method": rpc.method });
    if !rpc.params.is_null() {
        v["params"] = rpc.params;
    }
    match serde_json::from_value(v) {
        Ok(r) => Ok((rpc.id, r)),
        Err(e) => Err(response(
            rpc.id,
            Err(rpc_error(
                -32601,
                format!("unknown method or bad params: {e}"),
            )),
        )),
    }
}

/// Answer one request.
async fn answer(host: &Arc<Host>, id: Option<u64>, req: Request) -> Response {
    match host.handle(req).await {
        Ok(reply) => response(
            id,
            serde_json::to_value(&reply).map_err(|e| rpc_error(-32603, e.to_string())),
        ),
        Err(ApiError { code, message }) => response(id, Err(rpc_error(code.rpc_code(), message))),
    }
}

/// An event as a JSON-RPC notification.
fn notification(msg: &EventMsg) -> Option<Vec<u8>> {
    let n = ldm_ipc::Request {
        jsonrpc: "2.0".into(),
        id: None,
        method: EVENT_METHOD.into(),
        params: serde_json::to_value(msg).ok()?,
    };
    encode_frame(&n).ok()
}

/// The next event for a subscribed connection; never resolves before
/// `app.subscribe`. A connection that fell behind gets [`Event::Resync`].
async fn next_event(rx: &mut Option<broadcast::Receiver<EventMsg>>) -> Option<EventMsg> {
    let Some(r) = rx else {
        return std::future::pending().await;
    };
    match r.recv().await {
        Ok(m) => Some(m),
        Err(broadcast::error::RecvError::Lagged(_)) => Some(EventMsg {
            seq: 0,
            event: Event::Resync,
        }),
        Err(broadcast::error::RecvError::Closed) => None,
    }
}

/// One client: requests are answered in order; after `app.subscribe`,
/// events go out in between.
async fn connection<S>(host: Arc<Host>, s: S, _guard: ClientGuard)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static,
{
    let (mut rd, mut wr) = tokio::io::split(s);
    // Reading runs on its own so that waiting for a frame never loses half of
    // one when an event goes out.
    let (tx, mut bodies) = mpsc::channel::<Vec<u8>>(4);
    let reader = tokio::spawn(async move {
        loop {
            match read_frame(&mut rd).await {
                Ok(Some(b)) => {
                    if tx.send(b).await.is_err() {
                        return;
                    }
                }
                Ok(None) => return,
                Err(e) => {
                    debug!(%e, "local socket: client gone");
                    return;
                }
            }
        }
    });
    let mut events = None;
    loop {
        let frame = tokio::select! {
            b = bodies.recv() => {
                let Some(b) = b else { break };
                let resp = match parse(&b) {
                    Ok((id, Request::App(AppReq::Subscribe))) => {
                        events.get_or_insert_with(|| host.subscribe());
                        answer(&host, id, AppReq::Subscribe.into()).await
                    }
                    Ok((id, req)) => answer(&host, id, req).await,
                    Err(resp) => resp,
                };
                match encode_frame(&resp) {
                    Ok(f) => f,
                    Err(e) => encode_frame(&response(resp.id, Err(rpc_error(-32603, e.to_string()))))
                        .unwrap_or_default(),
                }
            }
            m = next_event(&mut events) => {
                let Some(m) = m else { break };
                // An event too large for one frame: the client reads the
                // snapshot again instead.
                match notification(&m) {
                    Some(f) => f,
                    None => notification(&EventMsg { seq: m.seq, event: Event::Resync })
                        .unwrap_or_default(),
                }
            }
        };
        if wr.write_all(&frame).await.is_err() {
            break;
        }
    }
    reader.abort();
}

/// Listen on the socket until the process ends. Call only while holding the
/// [`HostLock`]: a stale socket left by a crash is replaced. `clients` counts
/// the connections; once it is closed, a new connection is closed at once,
/// before anything is answered (the client then starts a new host).
pub async fn serve(host: Arc<Host>, state_dir: PathBuf, clients: Clients) -> io::Result<()> {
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
                if let Some(guard) = clients.join() {
                    debug!("local socket: client connected");
                    tokio::spawn(connection(host.clone(), s, guard));
                } else {
                    debug!("local socket: quitting, a new client is turned away");
                    drop(s);
                }
            }
            Err(e) => {
                warn!(%e, "local socket: accept failed");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

/// For a host that `ldm-cli` started: ask it to quit once nothing has run and
/// no client has been connected for `grace`. Checks once a second.
pub async fn quit_when_idle(host: Arc<Host>, clients: Clients, grace: Duration) {
    let step = Duration::from_secs(1).min(grace);
    let mut idle = Duration::ZERO;
    loop {
        tokio::time::sleep(step).await;
        if clients.count() == 0 && host.is_idle() {
            idle += step;
        } else {
            idle = Duration::ZERO;
        }
        // Checked again under the clients' lock: a client that connected
        // since keeps the host running.
        if idle >= grace && clients.close_if_idle(|| host.is_idle()) {
            info!("idle with no clients: quitting");
            host.request_quit();
            return;
        }
    }
}
