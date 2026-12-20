//! HTTP(S) transport on hyper's low-level connection API.
//!
//! One [`HttpConn`] is exactly one TCP (+TLS) connection, owned by one worker. The
//! engine therefore controls reuse, draining or closing, endpoint (IP) choice and timing.
//! Segmented downloads offer only `http/1.1` in ALPN, so every worker really has its
//! own TCP connection.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Request, StatusCode, Version, header};
use http_body_util::{BodyExt, Empty};
use hyper::body::Incoming;
use hyper::client::conn::http1::{self, SendRequest};
use hyper_util::rt::TokioIo;
use rustls::ClientConfig;
use rustls::pki_types::{CertificateDer, ServerName};
use tokio::net::{TcpSocket, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use url::Url;

/// Transport failures. `Display` is user-facing.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    /// Not http or https.
    #[error("unsupported URL scheme {0:?}")]
    Scheme(String),
    /// The address has no host.
    #[error("URL has no host")]
    NoHost,
    /// The host name couldn't be resolved.
    #[error("cannot resolve {host}: {msg}")]
    Dns {
        /// The host name.
        host: String,
        /// What the resolver said.
        msg: String,
    },
    /// The TCP connection failed.
    #[error("connection to {addr} failed: {source}")]
    Connect {
        /// The server's address.
        addr: SocketAddr,
        /// What the system said.
        source: io::Error,
    },
    /// The TCP connection took too long.
    #[error("connection to {0} timed out")]
    ConnectTimeout(SocketAddr),
    /// The TLS handshake failed.
    #[error("TLS handshake with {addr} failed: {source}")]
    Tls {
        /// The server's address.
        addr: SocketAddr,
        /// Why it failed.
        source: io::Error,
    },
    /// TLS couldn't be set up (bad roots, for example).
    #[error("TLS configuration: {0}")]
    TlsConfig(String),
    /// The HTTP exchange failed.
    #[error("HTTP error: {0}")]
    Http(String),
    /// The server didn't answer in time.
    #[error("no response within {0:?}")]
    ResponseTimeout(Duration),
}

impl TransportError {
    /// Connection refused or reset at connect time: the server may be pushing back.
    pub fn is_refusal(&self) -> bool {
        matches!(self, TransportError::Connect { source, .. }
            if matches!(source.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::ConnectionReset))
    }
}

/// Which roots TLS trusts.
#[derive(Debug, Clone, Default)]
pub enum TlsRoots {
    /// The operating system's trust store (rustls-platform-verifier).
    #[default]
    Platform,
    /// Only these roots (tests, pinned private servers).
    Custom(Vec<CertificateDer<'static>>),
}

/// Transport configuration.
#[derive(Debug, Clone)]
pub struct HttpConfig {
    /// How long a TCP and TLS connect may take.
    pub connect_timeout: Duration,
    /// How long to wait for the response headers.
    pub first_byte_timeout: Duration,
    /// Which roots TLS trusts.
    pub tls_roots: TlsRoots,
    /// Resolver override: addresses for a `(host, port)` (tests, `--resolve`).
    pub resolve: HashMap<(String, u16), Vec<SocketAddr>>,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(15),
            first_byte_timeout: Duration::from_secs(30),
            tls_roots: TlsRoots::Platform,
            resolve: HashMap::new(),
        }
    }
}

/// Creates connections. Cheap to clone; TLS session resumption is shared because all
/// connections use the same `ClientConfig`.
#[derive(Clone)]
pub struct HttpTransport {
    cfg: HttpConfig,
    tls: Arc<ClientConfig>,
    /// The download's speed limit, read at each connect (see [`Self::with_limiter`]).
    limiter: Option<crate::limit::Limiter>,
}

impl std::fmt::Debug for HttpTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpTransport")
            .field("cfg", &self.cfg)
            .finish_non_exhaustive()
    }
}

impl HttpTransport {
    /// A transport with these settings.
    pub fn new(cfg: HttpConfig) -> Result<Self, TransportError> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| TransportError::TlsConfig(e.to_string()))?;
        let mut tls = match &cfg.tls_roots {
            TlsRoots::Platform => {
                use rustls_platform_verifier::BuilderVerifierExt;
                builder
                    .with_platform_verifier()
                    .map_err(|e| TransportError::TlsConfig(e.to_string()))?
                    .with_no_client_auth()
            }
            TlsRoots::Custom(certs) => {
                let mut roots = rustls::RootCertStore::empty();
                for c in certs {
                    roots
                        .add(c.clone())
                        .map_err(|e| TransportError::TlsConfig(e.to_string()))?;
                }
                builder.with_root_certificates(roots).with_no_client_auth()
            }
        };
        // Segmented mode: never let ALPN pick h2, so each worker gets its own TCP
        // connection.
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            cfg,
            tls: Arc::new(tls),
            limiter: None,
        })
    }

    /// Open connections to suit this speed limit (live: read at each connect).
    #[must_use]
    pub fn with_limiter(mut self, limiter: crate::limit::Limiter) -> Self {
        self.limiter = Some(limiter);
        self
    }

    /// The settings.
    pub fn config(&self) -> &HttpConfig {
        &self.cfg
    }

    /// All addresses for the URL's host (override first, then the system resolver).
    pub async fn resolve(&self, url: &Url) -> Result<Vec<SocketAddr>, TransportError> {
        let host = url
            .host_str()
            .ok_or(TransportError::NoHost)?
            .trim_matches(['[', ']'])
            .to_string();
        let port = url
            .port_or_known_default()
            .ok_or_else(|| TransportError::Scheme(url.scheme().into()))?;
        if let Some(a) = self.cfg.resolve.get(&(host.clone(), port)) {
            return Ok(a.clone());
        }
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|e| TransportError::Dns {
                host: host.clone(),
                msg: e.to_string(),
            })?
            .collect();
        if addrs.is_empty() {
            return Err(TransportError::Dns {
                host,
                msg: "no addresses".into(),
            });
        }
        Ok(order_happy_eyeballs(addrs))
    }

    /// Open a connection to `addr` for `url`'s origin (TCP, then TLS for https).
    pub async fn connect(&self, url: &Url, addr: SocketAddr) -> Result<HttpConn, TransportError> {
        let tls = match url.scheme() {
            "http" => false,
            "https" => true,
            s => return Err(TransportError::Scheme(s.into())),
        };
        let host = url
            .host_str()
            .ok_or(TransportError::NoHost)?
            .trim_matches(['[', ']'])
            .to_string();
        let started = Instant::now();
        let rate = self.limiter.as_ref().and_then(crate::limit::Limiter::rate);
        let tcp = match timeout(self.cfg.connect_timeout, tcp_connect(addr, rate)).await {
            Ok(Ok(s)) => s,
            Ok(Err(source)) => return Err(TransportError::Connect { addr, source }),
            Err(_) => return Err(TransportError::ConnectTimeout(addr)),
        };
        let _ = tcp.set_nodelay(true);
        let (sender, task) = if tls {
            let name = ServerName::try_from(host.clone())
                .map_err(|e| TransportError::TlsConfig(e.to_string()))?;
            let connector = tokio_rustls::TlsConnector::from(self.tls.clone());
            let stream = match timeout(self.cfg.connect_timeout, connector.connect(name, tcp)).await
            {
                Ok(Ok(s)) => s,
                Ok(Err(source)) => return Err(TransportError::Tls { addr, source }),
                Err(_) => return Err(TransportError::ConnectTimeout(addr)),
            };
            handshake(TokioIo::new(stream)).await?
        } else {
            handshake(TokioIo::new(tcp)).await?
        };
        Ok(HttpConn {
            sender,
            task,
            body: None,
            peer: addr,
            authority: authority(url),
            connect_time: started.elapsed(),
            requests: 0,
            broken: false,
            first_byte_timeout: self.cfg.first_byte_timeout,
        })
    }
}

async fn handshake<I>(io: I) -> Result<(SendRequest<Empty<Bytes>>, JoinHandle<()>), TransportError>
where
    I: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let (sender, conn) = http1::handshake::<_, Empty<Bytes>>(io)
        .await
        .map_err(|e| TransportError::Http(e.to_string()))?;
    let task = tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok((sender, task))
}

/// Interleave address families, IPv6 first (RFC 8305, section 4).
fn order_happy_eyeballs(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let (v6, v4): (Vec<_>, Vec<_>) = addrs.into_iter().partition(std::net::SocketAddr::is_ipv6);
    let mut out = Vec::with_capacity(v6.len() + v4.len());
    let (mut a, mut b) = (v6.into_iter(), v4.into_iter());
    loop {
        match (a.next(), b.next()) {
            (None, None) => break,
            (x, y) => out.extend(x.into_iter().chain(y)),
        }
    }
    out
}

fn authority(url: &Url) -> String {
    let host = url.host_str().unwrap_or("");
    match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    }
}

/// Response status line + headers.
#[derive(Debug, Clone)]
pub struct ResponseHead {
    /// The status code.
    pub status: StatusCode,
    /// The headers.
    pub headers: HeaderMap,
    /// The HTTP version.
    pub version: Version,
    /// Time from sending the request to receiving the headers.
    pub ttfb: Duration,
}

impl ResponseHead {
    /// A header as text, when present and valid.
    pub fn header(&self, name: header::HeaderName) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

/// One HTTP/1.1 connection.
pub struct HttpConn {
    sender: SendRequest<Empty<Bytes>>,
    task: JoinHandle<()>,
    body: Option<Incoming>,
    peer: SocketAddr,
    authority: String,
    /// TCP + TLS time of this connection.
    pub connect_time: Duration,
    requests: u32,
    broken: bool,
    first_byte_timeout: Duration,
}

impl std::fmt::Debug for HttpConn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpConn")
            .field("peer", &self.peer)
            .field("requests", &self.requests)
            .field("broken", &self.broken)
            .finish_non_exhaustive()
    }
}

impl HttpConn {
    /// The server's address.
    pub fn peer(&self) -> SocketAddr {
        self.peer
    }

    /// Requests sent on this connection so far.
    pub fn requests(&self) -> u32 {
        self.requests
    }

    /// Whether another request can be sent on this connection.
    pub fn is_reusable(&self) -> bool {
        !self.broken && self.body.is_none() && !self.sender.is_closed()
    }

    /// Send a GET for `url` (must share this connection's origin) with `headers`.
    pub async fn get(
        &mut self,
        url: &Url,
        headers: &HeaderMap,
    ) -> Result<ResponseHead, TransportError> {
        if self.body.is_some() {
            // An unread body makes the connection unusable for HTTP/1.1.
            self.abandon();
        }
        if self.broken {
            return Err(TransportError::Http("connection is closed".into()));
        }
        self.sender.ready().await.map_err(|e| {
            self.broken = true;
            TransportError::Http(e.to_string())
        })?;
        let pq = match url.query() {
            Some(q) => format!("{}?{q}", url.path()),
            None => url.path().to_string(),
        };
        let mut req = Request::get(pq)
            .body(Empty::new())
            .map_err(|e| TransportError::Http(e.to_string()))?;
        let h = req.headers_mut();
        if let Ok(v) = HeaderValue::from_str(&self.authority) {
            h.insert(header::HOST, v);
        }
        for (k, v) in headers {
            h.append(k, v.clone());
        }
        let sent = Instant::now();
        self.requests += 1;
        let resp = match timeout(self.first_byte_timeout, self.sender.send_request(req)).await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                self.broken = true;
                return Err(TransportError::Http(e.to_string()));
            }
            Err(_) => {
                self.broken = true;
                return Err(TransportError::ResponseTimeout(self.first_byte_timeout));
            }
        };
        let (parts, body) = resp.into_parts();
        if parts
            .headers
            .get(header::CONNECTION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("close"))
        {
            // hyper closes after this response; don't try to reuse.
            self.broken = true;
        }
        self.body = Some(body);
        Ok(ResponseHead {
            status: parts.status,
            headers: parts.headers,
            version: parts.version,
            ttfb: sent.elapsed(),
        })
    }

    /// Next body chunk; `Ok(None)` at the end of the response.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, TransportError> {
        let Some(body) = self.body.as_mut() else {
            return Ok(None);
        };
        loop {
            match body.frame().await {
                None => {
                    self.body = None;
                    return Ok(None);
                }
                Some(Err(e)) => {
                    self.body = None;
                    self.broken = true;
                    return Err(TransportError::Http(e.to_string()));
                }
                Some(Ok(frame)) => {
                    if let Ok(d) = frame.into_data()
                        && !d.is_empty()
                    {
                        return Ok(Some(d));
                    }
                }
            }
        }
    }

    /// Stop reading the current response. HTTP/1.1 can't skip a body, so the
    /// connection is closed.
    pub fn abandon(&mut self) {
        self.body = None;
        self.broken = true;
    }
}

impl Drop for HttpConn {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Open a TCP connection. Under a speed limit the receive buffer is kept small
/// (a quarter second of the limit, see [`limited_recv_buffer`]): otherwise Linux
/// grows it to several MiB, the server fills it at full speed while we wait out
/// the limit, and a single later read takes hundreds of KiB at once. Without a
/// limit the system default (autotuning) stays, so fast links keep full speed.
async fn tcp_connect(addr: SocketAddr, rate: Option<u64>) -> io::Result<TcpStream> {
    let Some(rate) = rate else {
        return TcpStream::connect(addr).await;
    };
    let s = if addr.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    // Best effort: if the system refuses, the limiter still paces reads.
    let _ = s.set_recv_buffer_size(limited_recv_buffer(rate));
    s.connect(addr).await
}

/// Receive buffer for a connection under a `rate` B/s limit: a quarter second of
/// it (the limiter's burst), at least 64 KiB so the window stays useful, at most
/// 4 MiB. A quarter second covers round trips up to about 250 ms at the full rate.
pub(crate) fn limited_recv_buffer(rate: u64) -> u32 {
    (rate / 4).clamp(64 << 10, 4 << 20) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limited_receive_buffer_is_a_quarter_second_within_bounds() {
        assert_eq!(limited_recv_buffer(500_000), 125_000);
        assert_eq!(limited_recv_buffer(1_000), 64 << 10, "never tiny");
        assert_eq!(limited_recv_buffer(100_000_000), 4 << 20, "never huge");
    }

    #[test]
    fn happy_eyeballs_interleaves() {
        let a: Vec<SocketAddr> = [
            "1.1.1.1:80",
            "[::1]:80",
            "2.2.2.2:80",
            "[::2]:80",
            "3.3.3.3:80",
        ]
        .iter()
        .map(|s| s.parse().unwrap())
        .collect();
        let o = order_happy_eyeballs(a);
        let fam: Vec<bool> = o.iter().map(std::net::SocketAddr::is_ipv6).collect();
        assert_eq!(fam, vec![true, false, true, false, false]);
    }
}
