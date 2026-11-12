//! Self-signed TLS for the HTTPS listener.

use std::sync::Arc;

use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::TlsAcceptor;

use crate::Error;

pub(crate) struct TlsMaterial {
    pub cert_der: Vec<u8>,
    pub acceptor: TlsAcceptor,
}

/// Generate a certificate for `localhost` and `127.0.0.1` and build an acceptor that
/// offers `h2` and `http/1.1` via ALPN (so clients can be checked for forcing 1.1).
pub(crate) fn make() -> Result<TlsMaterial, Error> {
    let ck = rcgen::generate_simple_self_signed(vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
    ])?;
    let cert_der = ck.cert.der().to_vec();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(ck.signing_key.serialize_der()));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert_der.clone())], key)?;
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(TlsMaterial {
        cert_der,
        acceptor: TlsAcceptor::from(Arc::new(cfg)),
    })
}
