//! The client side of the local socket: where a host for a state folder
//! listens, one blocking request/reply round trip (a second `libre-download-manager` launch,
//! `ldm-nmh`), and [`Conn`], an async connection that also receives events
//! (`ldm-cli`). The host's server is in `ldm-host`.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use interprocess::local_socket::{GenericFilePath, GenericNamespaced, Name, ToFsName, ToNsName};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, WriteHalf};
use tokio::sync::mpsc;

use crate::api::{ApiError, AppReq, ErrorCode, EventMsg, Reply, Request};
use crate::{EVENT_METHOD, MAX_FRAME_BYTES, Response, encode_frame};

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
    let file = format!("ldm-{}.sock", tag(state_dir));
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

/// The socket's name for the host of `state_dir`, as the socket library wants it.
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

/// A typed request as a JSON-RPC request with this `id`.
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

/// The typed answer in a JSON-RPC response.
fn reply_of(resp: Response) -> Result<Reply, ApiError> {
    match (resp.result, resp.error) {
        (_, Some(e)) => Err(ApiError::new(ErrorCode::from_rpc_code(e.code), e.message)),
        (Some(v), None) => serde_json::from_value(v)
            .map_err(|e| ApiError::new(ErrorCode::Internal, format!("bad reply: {e}"))),
        (None, None) => Err(ApiError::new(ErrorCode::Internal, "empty reply")),
    }
}

/// Read one frame: `None` when the other side closed the connection between
/// frames.
pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(len);
    if len > MAX_FRAME_BYTES {
        return Err(io::Error::other("frame too large"));
    }
    // Grows with what arrives, so a broken length doesn't reserve the cap.
    let mut body = Vec::new();
    r.take(u64::from(len)).read_to_end(&mut body).await?;
    if body.len() != usize::try_from(len).map_err(io::Error::other)? {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(body))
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
    let mut body = Vec::new();
    (&mut s).take(u64::from(len)).read_to_end(&mut body)?;
    if body.len() != usize::try_from(len).map_err(io::Error::other)? {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let resp: Response = serde_json::from_slice(&body).map_err(io::Error::other)?;
    Ok(reply_of(resp).map_err(|e| e.message))
}

/// Why a [`Conn`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum ConnError {
    /// The host answered with an error.
    #[error(transparent)]
    Api(#[from] ApiError),
    /// The host closed the connection (it quit or crashed).
    #[error("LDM closed the connection")]
    Closed,
    /// The socket failed.
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl ConnError {
    /// The host closed the connection, whichever side noticed first: the
    /// reply never came, or sending the request failed. A host that has
    /// started to quit closes new connections like this.
    pub fn is_closed(&self) -> bool {
        match self {
            Self::Closed => true,
            Self::Io(e) => matches!(
                e.kind(),
                io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::UnexpectedEof
            ),
            Self::Api(_) => false,
        }
    }
}

/// What the reader task hands over.
enum Frame {
    Reply(Response),
    Event(Box<EventMsg>),
}

type Stream = interprocess::local_socket::tokio::Stream;

/// An async connection to the host: requests one at a time, and after
/// [`Conn::subscribe`] the events in between.
pub struct Conn {
    writer: WriteHalf<Stream>,
    replies: mpsc::UnboundedReceiver<Frame>,
    events: std::collections::VecDeque<Box<EventMsg>>,
    next_id: u64,
    /// Holds the read half; stopped on drop so the socket closes.
    reader: tokio::task::JoinHandle<()>,
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl std::fmt::Debug for Conn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Conn")
            .field("next_id", &self.next_id)
            .field("events", &self.events.len())
            .finish_non_exhaustive()
    }
}

impl Conn {
    /// Connect to the host for `state_dir`, once.
    pub async fn connect(state_dir: &Path) -> io::Result<Self> {
        use interprocess::local_socket::tokio::prelude::*;
        let s = Stream::connect(name(state_dir)?).await?;
        let (mut rd, writer) = tokio::io::split(s);
        let (tx, replies) = mpsc::unbounded_channel();
        let reader = tokio::spawn(async move {
            while let Ok(Some(body)) = read_frame(&mut rd).await {
                let Some(f) = parse_frame(&body) else {
                    continue;
                };
                if tx.send(f).is_err() {
                    return;
                }
            }
        });
        Ok(Self {
            writer,
            replies,
            events: std::collections::VecDeque::new(),
            next_id: 1,
            reader,
        })
    }

    /// Send a request and wait for its answer. Events that arrive meanwhile
    /// are kept for [`Conn::next_event`].
    pub async fn call(&mut self, req: impl Into<Request>) -> Result<Reply, ConnError> {
        let id = self.next_id;
        self.next_id += 1;
        let frame = encode_frame(&rpc(&req.into(), id)?).map_err(io::Error::other)?;
        self.writer.write_all(&frame).await?;
        loop {
            match self.replies.recv().await.ok_or(ConnError::Closed)? {
                Frame::Event(e) => self.events.push_back(e),
                Frame::Reply(r) if r.id == Some(id) => return Ok(reply_of(r)?),
                Frame::Reply(_) => {}
            }
        }
    }

    /// Ask for events (see [`AppReq::Subscribe`]).
    pub async fn subscribe(&mut self) -> Result<(), ConnError> {
        self.call(AppReq::Subscribe).await.map(|_| ())
    }

    /// The next event; `None` once the host closed the connection.
    pub async fn next_event(&mut self) -> Option<EventMsg> {
        if let Some(e) = self.events.pop_front() {
            return Some(*e);
        }
        loop {
            match self.replies.recv().await? {
                Frame::Event(e) => return Some(*e),
                Frame::Reply(_) => {}
            }
        }
    }
}

/// A reply or an event; `None` for anything else.
fn parse_frame(body: &[u8]) -> Option<Frame> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    if v.get("method").and_then(|m| m.as_str()) == Some(EVENT_METHOD) {
        let n: crate::Request = serde_json::from_value(v).ok()?;
        return serde_json::from_value(n.params)
            .ok()
            .map(|e| Frame::Event(Box::new(e)));
    }
    serde_json::from_value(v).ok().map(Frame::Reply)
}
