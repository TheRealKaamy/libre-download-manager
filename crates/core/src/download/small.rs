//! Small files over HTTP, read whole into memory: update information and
//! such. Downloads of real files go through [`super::run`].

use http::{HeaderMap, StatusCode};
use url::Url;

use super::probe::open;
use super::{DownloadError, Policy};
use crate::transport::HttpTransport;

/// GET `url` with the policy's connection settings and redirects, and
/// return its body. Only status 200 counts, and a body over `max` bytes is
/// refused (a [`DownloadError::Protocol`]).
pub async fn fetch_small(policy: &Policy, url: &Url, max: usize) -> Result<Vec<u8>, DownloadError> {
    let transport = HttpTransport::new(policy.http.clone())?.with_limiter(policy.limiter.clone());
    let mut opened = open(&transport, url, &HeaderMap::new(), policy.max_redirects).await?;
    let status = opened.head.status;
    if status != StatusCode::OK {
        opened.conn.abandon();
        return Err(DownloadError::Http(status.as_u16()));
    }
    let too_big = || DownloadError::Protocol(format!("{url} is larger than {max} bytes"));
    let declared = opened
        .head
        .header(http::header::CONTENT_LENGTH)
        .and_then(|v| v.trim().parse::<usize>().ok());
    if declared.is_some_and(|n| n > max) {
        opened.conn.abandon();
        return Err(too_big());
    }
    let mut body = Vec::new();
    while let Some(chunk) = opened.conn.chunk().await? {
        body.extend_from_slice(&chunk);
        if body.len() > max {
            opened.conn.abandon();
            return Err(too_big());
        }
    }
    Ok(body)
}
