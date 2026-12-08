//! The first request for a file: name, size and identity, and the quick check
//! of whether a finished file changed on the server.

use std::path::PathBuf;
use std::time::Instant;

use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use tracing::debug;
use url::Url;

use super::checksum::expected_digest;
use super::{DownloadError, DownloadRequest, Opened, Policy};
use crate::proto::{self, ExpectedDigest, Identity, IdentityDiff, parse_content_range};
use crate::transport::{HttpTransport, ResponseHead};

pub(super) fn base_headers(req: &DownloadRequest, policy: &Policy) -> HeaderMap {
    let mut h = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&policy.user_agent) {
        h.insert(header::USER_AGENT, v);
    }
    h.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
    // Ranges of a compressed response don't line up with the file's bytes, so
    // always ask for the file as it is.
    h.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    for (k, v) in &req.headers {
        if let (Ok(k), Ok(v)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            if k == header::ACCEPT_ENCODING || k == header::RANGE || k == header::HOST {
                continue;
            }
            h.insert(k, v);
        }
    }
    if let Some(auth) = basic_auth_from_url(&req.url) {
        h.insert(header::AUTHORIZATION, auth);
    }
    h
}

fn basic_auth_from_url(url: &Url) -> Option<HeaderValue> {
    if url.username().is_empty() {
        return None;
    }
    let user = String::from_utf8(proto::percent_decode_bytes(url.username())).ok()?;
    let pass = String::from_utf8(proto::percent_decode_bytes(url.password().unwrap_or(""))).ok()?;
    let token = base64_encode(format!("{user}:{pass}").as_bytes());
    HeaderValue::from_str(&format!("Basic {token}")).ok()
}

fn base64_encode(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in input.chunks(3) {
        let b = [
            c[0],
            c.get(1).copied().unwrap_or(0),
            c.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// GET with redirects. Credentials are dropped when a redirect goes to another site.
pub(super) async fn open(
    transport: &HttpTransport,
    url: &Url,
    headers: &HeaderMap,
    max_redirects: u32,
) -> Result<Opened, DownloadError> {
    let mut url = url.clone();
    let mut headers = headers.clone();
    let origin = url.origin();
    for _ in 0..=max_redirects {
        let addrs = transport.resolve(&url).await?;
        let t0 = Instant::now();
        let mut conn = None;
        let mut last = None;
        for a in &addrs {
            match transport.connect(&url, *a).await {
                Ok(c) => {
                    conn = Some(c);
                    break;
                }
                Err(e) => last = Some(e),
            }
        }
        let Some(mut conn) = conn else {
            return Err(last.map_or(
                DownloadError::Protocol("no address".into()),
                DownloadError::from,
            ));
        };
        let head = conn.get(&url, &headers).await?;
        let latency = t0.elapsed().as_secs_f64();
        if head.status.is_redirection()
            && let Some(loc) = head.header(header::LOCATION)
        {
            let next = url
                .join(loc)
                .map_err(|e| DownloadError::Protocol(format!("bad Location: {e}")))?;
            debug!(from = %url, to = %next, status = %head.status, "redirect");
            conn.abandon();
            if next.origin() != origin {
                headers.remove(header::AUTHORIZATION);
                headers.remove(header::COOKIE);
            }
            url = next;
            continue;
        }
        return Ok(Opened {
            conn,
            head,
            final_url: url,
            addrs,
            latency,
        });
    }
    Err(DownloadError::Redirects)
}

/// Total size and resumability from the probe response.
pub(super) fn classify_probe(
    head: &ResponseHead,
    identity: &Identity,
) -> Result<(Option<u64>, bool), DownloadError> {
    Ok(match head.status {
        StatusCode::PARTIAL_CONTENT => {
            let cr = head
                .header(header::CONTENT_RANGE)
                .and_then(parse_content_range)
                .ok_or_else(|| {
                    DownloadError::Protocol("206 without a valid Content-Range".into())
                })?;
            if cr.range.map(|r| r.0) != Some(0) {
                return Err(DownloadError::WrongRange(
                    "asked for the start of the file, got another part".into(),
                ));
            }
            (
                cr.total,
                cr.total.is_some() && identity.content_encoding.is_none(),
            )
        }
        StatusCode::OK => (identity.total, false),
        StatusCode::RANGE_NOT_SATISFIABLE
            if head
                .header(header::CONTENT_RANGE)
                .and_then(parse_content_range)
                .and_then(|c| c.total)
                == Some(0) =>
        {
            (Some(0), false)
        }
        s => return Err(status_error(s)),
    })
}

/// The server-suggested file name: Content-Disposition, then the URL path, then
/// "download". Always made safe to use as a file name.
pub(super) fn suggested_name(identity: &Identity, final_url: &Url) -> String {
    identity
        .cd_filename
        .clone()
        .or_else(|| proto::filename_from_url(final_url))
        .map_or_else(|| "download".into(), |n| proto::sanitize_filename(&n))
}

/// What a probe learned about a URL, without downloading (the File Info dialog).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeInfo {
    /// After redirects.
    pub final_url: Url,
    /// Suggested, sanitized file name.
    pub file_name: String,
    pub total: Option<u64>,
    pub resumable: bool,
    pub content_type: Option<String>,
    /// The checksum the server offers for the file (headers, or a checksum file
    /// when `Policy::checksum_files`).
    pub digest: Option<ExpectedDigest>,
}

/// Send the same probe a download starts with, read the headers and
/// drop the connection. No file is created and the journal isn't touched.
pub async fn probe(
    url: &Url,
    headers: &[(String, String)],
    policy: &Policy,
) -> Result<ProbeInfo, DownloadError> {
    let transport = HttpTransport::new(policy.http.clone())?.with_limiter(policy.limiter.clone());
    let req = DownloadRequest {
        key: String::new(),
        url: url.clone(),
        dest_dir: PathBuf::new(),
        file_name: None,
        headers: headers.to_vec(),
        expected_digest: None,
    };
    let mut h = base_headers(&req, policy);
    h.insert(header::RANGE, HeaderValue::from_static("bytes=0-"));
    proto::want_digest_headers(&mut h);
    let mut opened = open(&transport, url, &h, policy.max_redirects).await?;
    opened.conn.abandon();
    let identity = Identity::from_response(opened.head.status, &opened.head.headers);
    let (total, resumable) = classify_probe(&opened.head, &identity)?;
    let file_name = suggested_name(&identity, &opened.final_url);
    let server_name = proto::filename_from_url(&opened.final_url);
    let names: Vec<&str> = server_name
        .iter()
        .map(String::as_str)
        .chain([file_name.as_str()])
        .collect();
    let digest = expected_digest(&req, &opened, &names, &transport, policy).await;
    Ok(ProbeInfo {
        digest,
        file_name,
        final_url: opened.final_url,
        total,
        resumable,
        content_type: identity
            .content_type
            .as_deref()
            .and_then(|c| c.split(';').next())
            .map(|c| c.trim().to_ascii_lowercase())
            .filter(|c| !c.is_empty()),
    })
}

pub(super) fn status_error(status: StatusCode) -> DownloadError {
    match status.as_u16() {
        401 | 407 => DownloadError::Auth(status.as_u16()),
        403 | 404 | 410 => DownloadError::Gone(status.as_u16()),
        s => DownloadError::Http(s),
    }
}

/// Result of a synchronization check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteState {
    Unchanged,
    /// The resource differs from the recorded identity (reason for logs/UI).
    Changed(String),
}

/// Has the resource changed since `known` was recorded? One small conditional request
/// (`If-None-Match` / `If-Modified-Since`, `Range: bytes=0-0`): 304 means unchanged,
/// otherwise size and validators are compared (used by sync queues).
pub async fn check_remote(
    url: &Url,
    headers: &[(String, String)],
    known: &Identity,
    policy: &Policy,
) -> Result<RemoteState, DownloadError> {
    let transport = HttpTransport::new(policy.http.clone())?.with_limiter(policy.limiter.clone());
    let req = DownloadRequest {
        key: String::new(),
        url: url.clone(),
        dest_dir: PathBuf::new(),
        file_name: None,
        headers: headers.to_vec(),
        expected_digest: None,
    };
    let mut h = base_headers(&req, policy);
    h.insert(header::RANGE, HeaderValue::from_static("bytes=0-0"));
    if let Some(e) = known
        .etag
        .as_ref()
        .and_then(|e| HeaderValue::from_str(&e.header_value()).ok())
    {
        h.insert(header::IF_NONE_MATCH, e);
    }
    if let Some(lm) = known
        .last_modified
        .as_ref()
        .and_then(|v| HeaderValue::from_str(v).ok())
    {
        h.insert(header::IF_MODIFIED_SINCE, lm);
    }
    let mut opened = open(&transport, url, &h, policy.max_redirects).await?;
    opened.conn.abandon();
    let status = opened.head.status;
    if status == StatusCode::NOT_MODIFIED {
        return Ok(RemoteState::Unchanged);
    }
    if !status.is_success() {
        return Err(status_error(status));
    }
    let now = Identity::from_response(status, &opened.head.headers);
    Ok(match known.compare(&now, false) {
        IdentityDiff::SizeChanged => RemoteState::Changed("size changed".into()),
        IdentityDiff::ValidatorChanged => RemoteState::Changed("validators changed".into()),
        // Weak or missing validators and the same size: we can't tell cheaply. Treat as
        // changed only when the server gave us nothing to compare.
        IdentityDiff::NeedsSample if known.etag.is_none() && known.last_modified.is_none() => {
            RemoteState::Changed("no validators; size alone can't prove sameness".into())
        }
        IdentityDiff::Same | IdentityDiff::NeedsSample => RemoteState::Unchanged,
    })
}
