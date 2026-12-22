//! Fault-injecting HTTP/HTTPS/FTP test server.
//!
//! Everything in the engine is verified against this server. Faults are selected per
//! request (query parameters or per-key scripts), so engine tests are deterministic.
//! Every query parameter is listed in `faults.rs`.
//!
//! The server has its own hex, base64 and percent coding (`content::hex`,
//! `content::base64`, `faults::percent_decode`) on purpose, apart from the
//! ones in `ldm-core`: a bug in core's code must not show up on both sides of
//! a test, where it would cancel itself out.
//!
//! Code map: `http/` (listeners and routing in `mod.rs`, files in
//! `resource.rs`, checksum files in `sums.rs`, the admin API in
//! `admin.rs`), `ftp.rs`, `stream.rs` (bodies at a set rate, with drops and
//! stalls, for both), `faults.rs`, `state.rs`, `content.rs`.
//!
//! ```no_run
//! # async fn demo() -> Result<(), ldm_testsrv::Error> {
//! use ldm_testsrv::{Faults, Script, TestServer};
//! let srv = TestServer::builder().edges(2).tls(true).start().await?;
//! let url = srv.url("/file/a.bin?size=8MiB&rate=1MB");
//! srv.set_script("a.bin", Script::new().on_nth(3, Faults { drop_after: Some(100_000), ..Faults::default() }));
//! let stats = srv.stats("a.bin");
//! # let _ = (url, stats); Ok(()) }
//! ```
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod content;
pub mod faults;
mod ftp;
mod http;
mod state;
mod stream;
mod tls;

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::task::JoinHandle;

pub use faults::{DigestMode, EtagMode, Faults, Rule, Script};
pub use http::last_modified_for;
pub use state::{EdgeConfig, FtpOptions, GlobalStats, KeyStats, ReqLog, State};

/// Errors starting the server.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("tls: {0}")]
    Tls(#[from] rustls::Error),
    #[error("certificate: {0}")]
    Cert(#[from] rcgen::Error),
}

/// Server configuration.
#[derive(Debug, Clone)]
pub struct Builder {
    bind: IpAddr,
    edges: usize,
    http_port: u16,
    tls: bool,
    tls_port: u16,
    tls_delay_ms: u64,
    ftp: Option<FtpOptions>,
    ftp_port: u16,
}

impl Default for Builder {
    fn default() -> Self {
        Self {
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            edges: 1,
            http_port: 0,
            tls: false,
            tls_port: 0,
            tls_delay_ms: 0,
            ftp: None,
            ftp_port: 0,
        }
    }
}

impl Builder {
    /// Address to bind (default 127.0.0.1).
    #[must_use]
    pub fn bind(mut self, ip: IpAddr) -> Self {
        self.bind = ip;
        self
    }

    /// Number of HTTP listeners ("edges") sharing one resource registry.
    #[must_use]
    pub fn edges(mut self, n: usize) -> Self {
        self.edges = n.max(1);
        self
    }

    /// Port of edge 0 (0 = ephemeral). Edge i uses `port + i` when non-zero.
    #[must_use]
    pub fn http_port(mut self, port: u16) -> Self {
        self.http_port = port;
        self
    }

    /// Enable the HTTPS listener (self-signed certificate, ALPN h2 + http/1.1).
    #[must_use]
    pub fn tls(mut self, on: bool) -> Self {
        self.tls = on;
        self
    }

    #[must_use]
    pub fn tls_port(mut self, port: u16) -> Self {
        self.tls_port = port;
        self
    }

    /// Delay before each TLS handshake (also settable at runtime).
    #[must_use]
    pub fn tls_handshake_delay_ms(mut self, ms: u64) -> Self {
        self.tls_delay_ms = ms;
        self
    }

    /// Enable the FTP listener with default options.
    #[must_use]
    pub fn ftp(mut self, on: bool) -> Self {
        self.ftp = on.then(FtpOptions::default);
        self
    }

    /// Enable the FTP listener with the given options.
    #[must_use]
    pub fn ftp_options(mut self, opts: FtpOptions) -> Self {
        self.ftp = Some(opts);
        self
    }

    #[must_use]
    pub fn ftp_port(mut self, port: u16) -> Self {
        self.ftp_port = port;
        self
    }

    /// Bind all listeners and start serving on the current tokio runtime.
    pub async fn start(self) -> Result<TestServer, Error> {
        let state = State::new(self.edges, self.ftp.clone().unwrap_or_default());
        state.set_tls_handshake_delay(self.tls_delay_ms);
        let mut tasks = Vec::new();
        let mut http = Vec::new();
        for edge in 0..self.edges {
            let port = if self.http_port == 0 {
                0
            } else {
                self.http_port
                    .saturating_add(u16::try_from(edge).unwrap_or(u16::MAX))
            };
            let l = TcpListener::bind((self.bind, port)).await?;
            http.push(l.local_addr()?);
            tasks.push(tokio::spawn(http::run_http(l, edge, state.clone())));
        }
        let (mut https, mut cert_der) = (None, None);
        if self.tls {
            let mat = tls::make()?;
            let l = TcpListener::bind((self.bind, self.tls_port)).await?;
            https = Some(l.local_addr()?);
            cert_der = Some(mat.cert_der);
            tasks.push(tokio::spawn(http::run_https(
                l,
                mat.acceptor,
                state.clone(),
            )));
        }
        let mut ftp = None;
        if self.ftp.is_some() {
            let l = TcpListener::bind((self.bind, self.ftp_port)).await?;
            ftp = Some(l.local_addr()?);
            tasks.push(tokio::spawn(ftp::run_ftp(l, state.clone())));
        }
        Ok(TestServer {
            state,
            http,
            https,
            ftp,
            cert_der,
            tasks,
        })
    }
}

/// A running server. Dropping it stops all listeners and connections.
#[derive(Debug)]
pub struct TestServer {
    state: Arc<State>,
    http: Vec<SocketAddr>,
    https: Option<SocketAddr>,
    ftp: Option<SocketAddr>,
    cert_der: Option<Vec<u8>>,
    tasks: Vec<JoinHandle<()>>,
}

impl TestServer {
    pub fn builder() -> Builder {
        Builder::default()
    }

    /// Start with defaults (one HTTP edge, ephemeral port).
    pub async fn start() -> Result<Self, Error> {
        Builder::default().start().await
    }

    pub fn state(&self) -> &Arc<State> {
        &self.state
    }

    /// Socket address of an HTTP edge. Panics if the edge doesn't exist (test helper).
    pub fn http_addr(&self, edge: usize) -> SocketAddr {
        self.http[edge]
    }

    pub fn http_addrs(&self) -> &[SocketAddr] {
        &self.http
    }

    /// `http://<edge 0>/<path_and_query>`.
    pub fn url(&self, path_and_query: &str) -> String {
        self.edge_url(0, path_and_query)
    }

    pub fn edge_url(&self, edge: usize, path_and_query: &str) -> String {
        format!("http://{}{}", self.http[edge], path_and_query)
    }

    pub fn https_addr(&self) -> Option<SocketAddr> {
        self.https
    }

    /// `https://localhost:<port>/<path_and_query>`.
    pub fn https_url(&self, path_and_query: &str) -> Option<String> {
        self.https
            .map(|a| format!("https://localhost:{}{}", a.port(), path_and_query))
    }

    pub fn ftp_addr(&self) -> Option<SocketAddr> {
        self.ftp
    }

    /// `ftp://<addr>/<path>`.
    pub fn ftp_url(&self, path: &str) -> Option<String> {
        self.ftp.map(|a| format!("ftp://{a}{path}"))
    }

    /// DER of the self-signed certificate (trust it in TLS clients).
    pub fn cert_der(&self) -> Option<&[u8]> {
        self.cert_der.as_deref()
    }

    pub fn stats(&self, key: &str) -> KeyStats {
        self.state.stats(key)
    }

    pub fn global_stats(&self) -> GlobalStats {
        self.state.global_stats()
    }

    pub fn set_script(&self, key: &str, script: Script) {
        self.state.set_script(key, script);
    }

    /// Drop a key's stats, request log, script and version (long runs, like the
    /// soak test, forget files they are done with).
    pub fn forget(&self, key: &str) {
        self.state.forget(key);
    }

    /// Serve fixed bytes at `/blob/NAME` (always 200, no faults), for small
    /// files a test controls: update information and its signature.
    pub fn put(&self, name: &str, bytes: impl Into<Vec<u8>>) {
        self.state.set_blob(name, Some(bytes.into()));
    }

    /// Stop serving `/blob/NAME` (404 from now on).
    pub fn unput(&self, name: &str) {
        self.state.set_blob(name, None);
    }

    /// Bump a key's content version (changes `ETag`, Last-Modified and bytes).
    pub fn bump(&self, key: &str) -> u64 {
        self.state.bump(key)
    }

    pub fn version(&self, key: &str) -> u64 {
        self.state.version(key)
    }

    pub fn set_edge(&self, edge: usize, cfg: EdgeConfig) -> bool {
        self.state.set_edge(edge, cfg)
    }

    pub fn set_tls_handshake_delay(&self, ms: u64) {
        self.state.set_tls_handshake_delay(ms);
    }

    pub fn expire_all_tokens(&self) {
        self.state.expire_all_tokens();
    }

    pub fn reset(&self) {
        self.state.reset();
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}
