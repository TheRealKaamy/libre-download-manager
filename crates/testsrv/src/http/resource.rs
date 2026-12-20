//! Serving a file: the faults that refuse it, its identity headers,
//! conditional and range requests, and the body.

use std::fmt::Write as _;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, header};
use http_body_util::BodyExt;
use hyper::body::{Body, Frame, Incoming, SizeHint};
use tokio::sync::mpsc;
use tokio::time::sleep;

use crate::content;
use crate::faults::{DigestMode, EtagMode, Faults};
use crate::state::{ActiveGuard, AggBucket, EdgeConfig, ReqLog, State};
use crate::stream::{Sink, StreamPlan, pump, record_sent};

use super::{
    ConnCtx, RespBody, add_retry_after, empty, full, internal, last_modified_for, status, text,
};

pub(super) async fn serve(
    req: &Request<Incoming>,
    ctx: ConnCtx,
    st: &Arc<State>,
    name: String,
    query_faults: Faults,
) -> Response<RespBody> {
    let key = query_faults.id.clone().unwrap_or_else(|| name.clone());
    let edge = st.edge(ctx.edge);
    let hdr = |h: header::HeaderName| {
        req.headers()
            .get(h)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };

    let (n, f, version, idx) = {
        let mut g = st.lock();
        let ks = g.keys.entry(key.clone()).or_default();
        ks.requests += 1;
        let n = ks.requests;
        ks.conn_ids.insert(ctx.conn_id);
        let mut f = query_faults;
        ks.script.apply(n, &mut f);
        if f.version_after == Some(n)
            || f.version_every
                .is_some_and(|k| k > 0 && n.is_multiple_of(k))
        {
            ks.version += 1;
        }
        let version = ks.version + edge.version_offset;
        ks.log.push(ReqLog {
            n,
            conn_id: ctx.conn_id,
            edge: ctx.edge,
            tls: ctx.tls,
            http_version: format!("{:?}", req.version()),
            method: req.method().to_string(),
            range: hdr(header::RANGE),
            if_range: hdr(header::IF_RANGE),
            accept_encoding: hdr(header::ACCEPT_ENCODING),
            ..ReqLog::default()
        });
        (n, f, version, ks.log.len() - 1)
    };

    let resp = build(req, st, &key, n, &f, version, &edge, idx).await;

    let code = resp.status().as_u16();
    let mut g = st.lock();
    if let Some(ks) = g.keys.get_mut(&key) {
        *ks.statuses.entry(code).or_default() += 1;
        if let Some(l) = ks.log.get_mut(idx) {
            l.status = code;
        }
    }
    resp
}

#[allow(clippy::too_many_arguments)]
async fn build(
    req: &Request<Incoming>,
    st: &Arc<State>,
    key: &str,
    n: u64,
    f: &Faults,
    version: u64,
    edge: &EdgeConfig,
    idx: usize,
) -> Response<RespBody> {
    let headers = req.headers();
    if let Some(r) = refusal(headers, f, n) {
        return r;
    }
    let Some(guard) = take_slot(st, key, f) else {
        let mut r = text(status(f.cap_status.unwrap_or(503)), "too many connections");
        add_retry_after(&mut r, f.retry_after);
        return r;
    };
    let agg = shared_bucket(st, key, f);
    let latency = f.latency_ms.unwrap_or(0) + edge.extra_latency_ms;
    if latency > 0 {
        sleep(Duration::from_millis(latency)).await;
    }
    let id = Ident::new(f, version, edge);
    let mut b = file_headers(f, &id);
    b = file_digests(b, st, f, &id, headers);
    if not_modified(headers, &id) {
        return answer(b.status(StatusCode::NOT_MODIFIED), empty());
    }
    let chunked = f.chunked == Some(true);
    let ranges_ok = !(chunked || f.no_range == Some(true));
    if req.method() == Method::HEAD {
        if ranges_ok && f.head_no_ranges != Some(true) {
            b = b.header(header::ACCEPT_RANGES, "bytes");
        }
        if !chunked {
            b = b.header(header::CONTENT_LENGTH, f.head_size.unwrap_or(id.size));
        }
        return answer(b, empty());
    }
    if ranges_ok {
        b = b.header(header::ACCEPT_RANGES, "bytes");
    }
    let (code, from, len) = match pick_range(headers, ranges_ok, &id) {
        Some(RangeSpec::Unsatisfiable) => {
            let b = b
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{}", id.size));
            return answer(b, empty());
        }
        Some(RangeSpec::Satisfiable(start, end)) => {
            let from = (start + f.cr_shift.unwrap_or(0)).min(end);
            let total = f.cr_total.unwrap_or(id.size);
            b = b.header(header::CONTENT_RANGE, format!("bytes {from}-{end}/{total}"));
            (StatusCode::PARTIAL_CONTENT, from, end - from + 1)
        }
        Some(RangeSpec::Ignore) | None => (StatusCode::OK, 0, id.size),
    };
    if !chunked {
        b = b.header(header::CONTENT_LENGTH, len);
    }
    if len > 0 {
        let mut g = st.lock();
        if let Some(l) = g.keys.get_mut(key).and_then(|k| k.log.get_mut(idx)) {
            l.served = Some((from, from + len - 1));
        }
    }
    let plan = StreamPlan {
        seed: id.seed,
        version,
        from,
        len,
        rate: edge.rate_override.or(f.rate),
        agg,
        drop_after: f.drop_after,
        stall_after: f.stall_after,
        stall_ms: f.stall_ms,
    };
    let body = stream_body(st, key, idx, plan, guard, (!chunked).then_some(len));
    if code == StatusCode::OK {
        b = body_digests(b, st, f, &id);
    }
    answer(b.status(code), body.boxed())
}

fn answer(b: http::response::Builder, body: RespBody) -> Response<RespBody> {
    b.body(body).unwrap_or_else(|_| internal())
}

fn hdr(h: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    h.get(name).and_then(|v| v.to_str().ok())
}

/// The faults that answer without the file: forced failures, missing
/// credentials, cookie or referer, and an HTML "expired" page.
fn refusal(headers: &HeaderMap, f: &Faults, n: u64) -> Option<Response<RespBody>> {
    if f.fail_first.is_some_and(|k| n <= k) {
        let mut r = text(status(f.fail_status.unwrap_or(503)), "failing on purpose");
        add_retry_after(&mut r, f.retry_after);
        return Some(r);
    }
    if let Some(s) = f.status {
        let mut r = text(status(s), "forced status");
        add_retry_after(&mut r, f.retry_after);
        return Some(r);
    }
    if let Some(cred) = &f.auth {
        let want = format!("Basic {}", content::base64(cred.as_bytes()));
        if hdr(headers, header::AUTHORIZATION) != Some(want.as_str()) {
            let mut r = text(StatusCode::UNAUTHORIZED, "auth required");
            r.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Basic realm=\"testsrv\""),
            );
            return Some(r);
        }
    }
    if let Some(c) = &f.require_cookie {
        let ok = hdr(headers, header::COOKIE).is_some_and(|h| h.split(';').any(|p| p.trim() == c));
        if !ok {
            return Some(text(StatusCode::FORBIDDEN, "cookie required"));
        }
    }
    if let Some(r) = &f.require_referer
        && hdr(headers, header::REFERER) != Some(r.as_str())
    {
        return Some(text(StatusCode::FORBIDDEN, "referer required"));
    }
    if f.html == Some(true) {
        let mut r = Response::new(full(Bytes::from_static(
            b"<!doctype html><html><body><p>This link has expired.</p></body></html>",
        )));
        r.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        return Some(r);
    }
    None
}

/// Concurrency cap: counts in-flight responses for the key (`None`: over
/// `max_conns`). The guard gives the place back when the response ends.
fn take_slot(st: &Arc<State>, key: &str, f: &Faults) -> Option<ActiveGuard> {
    let mut g = st.lock();
    let ks = g.keys.entry(key.to_string()).or_default();
    if f.max_conns.is_some_and(|m| ks.active >= m) {
        return None;
    }
    ks.active += 1;
    ks.peak_active = ks.peak_active.max(ks.active);
    Some(ActiveGuard {
        state: st.clone(),
        key: key.to_string(),
    })
}

/// The rate shared by all of the key's responses (`agg_rate`).
fn shared_bucket(st: &State, key: &str, f: &Faults) -> Option<Arc<AggBucket>> {
    let rate = f.agg_rate?;
    let mut g = st.lock();
    let ks = g.keys.entry(key.to_string()).or_default();
    match &ks.agg {
        Some(a) if a.rate() == rate => Some(a.clone()),
        _ => {
            let a = Arc::new(AggBucket::new(rate));
            ks.agg = Some(a.clone());
            Some(a)
        }
    }
}

/// The file this request sees: its content and its validators.
struct Ident {
    size: u64,
    seed: u64,
    version: u64,
    etag: Option<String>,
    last_modified: Option<String>,
}

impl Ident {
    fn new(f: &Faults, version: u64, edge: &EdgeConfig) -> Self {
        let size = f.size.unwrap_or(1 << 20);
        let seed = f.seed.unwrap_or(0);
        let core = format!("\"{seed:x}-{size:x}-v{version}{}\"", edge.etag_salt);
        let etag = match f.etag.unwrap_or(EtagMode::Strong) {
            EtagMode::Strong => Some(core),
            EtagMode::Weak => Some(format!("W/{core}")),
            EtagMode::None => None,
        };
        Self {
            size,
            seed,
            version,
            etag,
            last_modified: (f.lm != Some(false)).then(|| last_modified_for(version)),
        }
    }
}

/// The headers every answer about the file carries.
fn file_headers(f: &Faults, id: &Ident) -> http::response::Builder {
    let mut b = Response::builder().header(
        header::CONTENT_TYPE,
        f.ctype.as_deref().unwrap_or("application/octet-stream"),
    );
    if let Some(e) = &id.etag {
        b = b.header(header::ETAG, e.as_str());
    }
    if let Some(lm) = &id.last_modified {
        b = b.header(header::LAST_MODIFIED, lm.as_str());
    }
    if let Some(cd) = disposition(f) {
        b = b.header(header::CONTENT_DISPOSITION, cd);
    }
    if let Some(ce) = &f.ce {
        b = b.header(header::CONTENT_ENCODING, ce.as_str());
    }
    if f.keepalive == Some(false) {
        b = b.header(header::CONNECTION, "close");
    }
    b
}

/// The file's checksum with `algo`: right with `digest=1`, zeros otherwise.
fn digest_of(st: &State, f: &Faults, id: &Ident, algo: &str) -> Vec<u8> {
    match f.digest {
        Some(DigestMode::Good) if algo == "sha-256" => {
            st.digest(id.size, id.seed, id.version).to_vec()
        }
        Some(DigestMode::Good) => content::digest_of(algo, id.size, id.seed, id.version),
        _ => vec![
            0u8;
            match algo {
                "md5" => 16,
                "sha-512" => 64,
                _ => 32,
            }
        ],
    }
}

/// The checksum headers that describe the whole file (see `digest_as`).
fn file_digests(
    mut b: http::response::Builder,
    st: &State,
    f: &Faults,
    id: &Ident,
    headers: &HeaderMap,
) -> http::response::Builder {
    if f.digest.is_none() {
        return b;
    }
    let b64 = |a: &str| content::base64(&digest_of(st, f, id, a));
    match f.digest_as.as_deref().unwrap_or("repr") {
        "repr" => b = b.header("repr-digest", format!("sha-256=:{}:", b64("sha-256"))),
        "repr512" => {
            b = b.header(
                "repr-digest",
                format!("sha-256=:{}:, sha-512=:{}:", b64("sha-256"), b64("sha-512")),
            );
        }
        "legacy" => {
            b = b.header(
                "digest",
                format!("SHA-256={},MD5={}", b64("sha-256"), b64("md5")),
            );
        }
        "want" if hdr(headers, header::HeaderName::from_static("want-digest")).is_some() => {
            b = b.header("digest", format!("SHA-256={}", b64("sha-256")));
        }
        "goog" => {
            b = b
                .header("x-goog-hash", "crc32c=AAAAAA==")
                .header("x-goog-hash", format!("md5={}", b64("md5")));
        }
        _ => {}
    }
    b
}

/// Body checksums: only for a full response.
fn body_digests(
    b: http::response::Builder,
    st: &State,
    f: &Faults,
    id: &Ident,
) -> http::response::Builder {
    if f.digest.is_none() {
        return b;
    }
    match f.digest_as.as_deref().unwrap_or("repr") {
        "content" => b.header(
            "content-digest",
            format!(
                "sha-256=:{}:",
                content::base64(&digest_of(st, f, id, "sha-256"))
            ),
        ),
        "md5" => b.header("content-md5", content::base64(&digest_of(st, f, id, "md5"))),
        _ => b,
    }
}

/// Conditional GET (RFC 9110, section 13): If-None-Match (weak comparison)
/// takes precedence over If-Modified-Since.
fn not_modified(headers: &HeaderMap, id: &Ident) -> bool {
    if let Some(inm) = hdr(headers, header::IF_NONE_MATCH) {
        let bare = |t: &str| t.trim().trim_start_matches("W/").to_string();
        return id.etag.as_deref().is_some_and(|e| {
            inm.split(',')
                .any(|c| c.trim() == "*" || bare(c) == bare(e))
        });
    }
    let (Some(ims), Some(lm)) = (hdr(headers, header::IF_MODIFIED_SINCE), &id.last_modified) else {
        return false;
    };
    match (
        httpdate::parse_http_date(ims),
        httpdate::parse_http_date(lm),
    ) {
        (Ok(a), Ok(b)) => b <= a,
        _ => false,
    }
}

/// The range asked for, dropped when If-Range doesn't match the file.
fn pick_range(headers: &HeaderMap, ranges_ok: bool, id: &Ident) -> Option<RangeSpec> {
    if !ranges_ok {
        return None;
    }
    let range = parse_range(hdr(headers, header::RANGE)?, id.size);
    if matches!(range, RangeSpec::Satisfiable(..))
        && let Some(ir) = hdr(headers, header::IF_RANGE)
    {
        let strong_match = id
            .etag
            .as_deref()
            .is_some_and(|e| !e.starts_with("W/") && e == ir);
        let date_match = id.last_modified.as_deref() == Some(ir);
        if !(strong_match || date_match) {
            return None;
        }
    }
    Some(range)
}

/// Send the body from its own task; the slot is held until it ends.
fn stream_body(
    st: &Arc<State>,
    key: &str,
    idx: usize,
    plan: StreamPlan,
    guard: ActiveGuard,
    len: Option<u64>,
) -> ChanBody {
    let (tx, rx) = mpsc::channel(4);
    let (st, key) = (st.clone(), key.to_string());
    tokio::spawn(async move {
        let _guard = guard;
        let mut sink = Sink::Http(tx);
        pump(&mut sink, &plan, |n| record_sent(&st, &key, idx, n)).await;
    });
    ChanBody { rx, len }
}

fn disposition(f: &Faults) -> Option<String> {
    match (&f.cd, &f.cd_star) {
        (None, None) => None,
        (cd, star) => {
            let mut s = String::from("attachment");
            if let Some(n) = cd {
                let _ = write!(s, "; filename=\"{}\"", n.replace('"', "\\\""));
            }
            if let Some(n) = star {
                let _ = write!(s, "; filename*=UTF-8''{}", rfc8187_encode(n));
            }
            Some(s)
        }
    }
}

/// Percent-encode everything outside RFC 8187 `attr-char`.
fn rfc8187_encode(s: &str) -> String {
    let mut out = String::new();
    for &c in s.as_bytes() {
        if c.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&c) {
            out.push(c as char);
        } else {
            let _ = write!(out, "%{c:02X}");
        }
    }
    out
}

#[derive(Debug, PartialEq)]
enum RangeSpec {
    /// Inclusive start and end.
    Satisfiable(u64, u64),
    /// Start beyond the end of the resource: 416.
    Unsatisfiable,
    /// Multi-range, other units, or malformed: ignored (200, RFC 9110, section 14.2).
    Ignore,
}

/// Parse a single `bytes=` range.
fn parse_range(h: &str, size: u64) -> RangeSpec {
    let Some(spec) = h.trim().strip_prefix("bytes=") else {
        return RangeSpec::Ignore;
    };
    if spec.contains(',') {
        return RangeSpec::Ignore;
    }
    let Some((a, b)) = spec.split_once('-') else {
        return RangeSpec::Ignore;
    };
    let (a, b) = (a.trim(), b.trim());
    match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(start), Ok(end)) if start <= end && start < size => {
            RangeSpec::Satisfiable(start, end.min(size - 1))
        }
        (Ok(start), Err(_)) if b.is_empty() && start < size => {
            RangeSpec::Satisfiable(start, size - 1)
        }
        (Err(_), Ok(suffix)) if a.is_empty() && suffix > 0 && size > 0 => {
            RangeSpec::Satisfiable(size.saturating_sub(suffix), size - 1)
        }
        (Ok(start), _) if start >= size => RangeSpec::Unsatisfiable,
        (Err(_), Ok(_)) if a.is_empty() => RangeSpec::Unsatisfiable,
        _ => RangeSpec::Ignore,
    }
}

struct ChanBody {
    rx: mpsc::Receiver<io::Result<Bytes>>,
    len: Option<u64>,
}

impl Body for ChanBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(Ok(b))) => Poll::Ready(Some(Ok(Frame::data(b)))),
            Poll::Ready(Some(Err(e))) => Poll::Ready(Some(Err(e))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }

    fn size_hint(&self) -> SizeHint {
        self.len
            .map_or_else(SizeHint::default, SizeHint::with_exact)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_parsing() {
        use RangeSpec::*;
        assert_eq!(parse_range("bytes=0-99", 1000), Satisfiable(0, 99));
        assert_eq!(parse_range("bytes=900-", 1000), Satisfiable(900, 999));
        assert_eq!(parse_range("bytes=-100", 1000), Satisfiable(900, 999));
        assert_eq!(parse_range("bytes=990-2000", 1000), Satisfiable(990, 999));
        assert_eq!(parse_range("bytes=1000-", 1000), Unsatisfiable);
        assert_eq!(parse_range("bytes=5-1", 1000), Ignore);
        assert_eq!(parse_range("bytes=0-1,5-6", 1000), Ignore);
        assert_eq!(parse_range("items=0-1", 1000), Ignore);
        assert_eq!(parse_range("bytes=0-", 0), Unsatisfiable);
    }
}
