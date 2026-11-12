mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use rdm_testsrv::TestServer;
use rustls::pki_types::{CertificateDer, ServerName};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

fn connector(cert: &[u8], alpn: &[&[u8]]) -> TlsConnector {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from(cert.to_vec())).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    TlsConnector::from(Arc::new(cfg))
}

async fn tls_connect(
    srv: &TestServer,
    alpn: &[&[u8]],
) -> tokio_rustls::client::TlsStream<TcpStream> {
    let tcp = TcpStream::connect(srv.https_addr().unwrap()).await.unwrap();
    connector(srv.cert_der().unwrap(), alpn)
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap()
}

#[tokio::test]
async fn https_get_and_alpn() {
    let srv = TestServer::builder().tls(true).start().await.unwrap();

    let s = tls_connect(&srv, &[b"http/1.1"]).await;
    assert_eq!(s.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
    let mut c = common::connect_io(hyper_util::rt::TokioIo::new(s), "localhost".into()).await;
    let r = c.get("/file/t?size=50000&seed=2", &[]).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body, rdm_testsrv::content::bytes(2, 0, 0, 50_000));
    let st = srv.stats("t");
    assert!(st.log[0].tls);
    assert_eq!(st.log[0].http_version, "HTTP/1.1");

    // A client offering h2 gets h2: segmented clients must not offer it.
    let s = tls_connect(&srv, &[b"h2", b"http/1.1"]).await;
    assert_eq!(s.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
}

#[tokio::test]
async fn slow_handshake() {
    let srv = TestServer::builder()
        .tls(true)
        .tls_handshake_delay_ms(250)
        .start()
        .await
        .unwrap();
    let t = Instant::now();
    let _s = tls_connect(&srv, &[b"http/1.1"]).await;
    assert!(
        t.elapsed() >= Duration::from_millis(240),
        "{:?}",
        t.elapsed()
    );
    srv.set_tls_handshake_delay(0);
    let t = Instant::now();
    let _s = tls_connect(&srv, &[b"http/1.1"]).await;
    assert!(t.elapsed() < Duration::from_millis(240));
    // The server finishes its side of a TLS 1.3 handshake after the client does.
    for _ in 0..100 {
        if srv.global_stats().tls_handshakes_ok == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(srv.global_stats().tls_handshakes_ok, 2);
}
