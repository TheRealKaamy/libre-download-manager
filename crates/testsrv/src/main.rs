//! `ldm-testsrv`: run the fault-injecting test server standalone.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

use std::net::IpAddr;
use std::path::PathBuf;

use clap::Parser;
use ldm_testsrv::{FtpOptions, TestServer};

/// Fault-injecting HTTP/HTTPS/FTP test server for LDM. Faults are selected per
/// request with query parameters (see faults.rs).
#[derive(Debug, Parser)]
#[command(name = "ldm-testsrv", version)]
struct Args {
    /// Address to bind.
    #[arg(long, default_value = "127.0.0.1")]
    bind: IpAddr,
    /// Port of HTTP edge 0 (edge i uses port + i). 0 = ephemeral.
    #[arg(long, default_value_t = 8080)]
    http_port: u16,
    /// Number of HTTP edges.
    #[arg(long, default_value_t = 1)]
    edges: usize,
    /// Enable HTTPS (self-signed certificate).
    #[arg(long)]
    tls: bool,
    #[arg(long, default_value_t = 8443)]
    tls_port: u16,
    /// Delay before each TLS handshake, in ms.
    #[arg(long, default_value_t = 0)]
    tls_handshake_delay_ms: u64,
    /// Write the certificate (DER) here so clients can trust it.
    #[arg(long)]
    cert_out: Option<PathBuf>,
    /// Enable FTP.
    #[arg(long)]
    ftp: bool,
    #[arg(long, default_value_t = 2121)]
    ftp_port: u16,
    /// FTP: reply 421 when this many control connections are open.
    #[arg(long)]
    ftp_max_conns: Option<u32>,
    /// FTP: reply 502 to REST.
    #[arg(long)]
    ftp_no_rest: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let a = Args::parse();
    let mut b = TestServer::builder()
        .bind(a.bind)
        .edges(a.edges)
        .http_port(a.http_port)
        .tls(a.tls)
        .tls_port(a.tls_port)
        .tls_handshake_delay_ms(a.tls_handshake_delay_ms);
    if a.ftp {
        b = b.ftp_options(FtpOptions {
            max_conns: a.ftp_max_conns,
            no_rest: a.ftp_no_rest,
            credentials: None,
        });
        b = b.ftp_port(a.ftp_port);
    }
    let srv = b.start().await?;
    for (i, addr) in srv.http_addrs().iter().enumerate() {
        println!("http  edge {i}: http://{addr}/file/example.bin?size=64MiB&rate=1MB");
    }
    if let Some(u) = srv.https_url("/file/example.bin") {
        println!("https:        {u}");
    }
    if let (Some(path), Some(der)) = (&a.cert_out, srv.cert_der()) {
        std::fs::write(path, der)?;
        println!("cert (DER):   {}", path.display());
    }
    if let Some(u) = srv.ftp_url("/size=64MiB,seed=1/example.bin") {
        println!("ftp:          {u}");
    }
    println!("admin:        http://{}/_admin/stats", srv.http_addr(0));
    tokio::signal::ctrl_c().await?;
    Ok(())
}
