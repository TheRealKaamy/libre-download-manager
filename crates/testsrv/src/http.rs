//! HTTP(S) service: resources, faults, redirects, signed URLs, admin API.

use std::convert::Infallible;
use std::fmt::Write as _;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, UNIX_EPOCH};

use bytes::Bytes;
use http::{HeaderValue, Method, Request, Response, StatusCode, header};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::{Body, Frame, Incoming, SizeHint};
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use rdm_model::num;
use serde::Serialize;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, sleep_until};

use crate::content;
use crate::faults::{DigestMode, EtagMode, Faults, Script, percent_decode};
use crate::state::{ActiveGuard, AggBucket, EdgeConfig, ReqLog, State, Token};

pub(crate) type RespBody = BoxBody<Bytes, io::Error>;

/// Base for synthetic `Last-Modified`: 2024-01-01T00:00:00Z, plus `version` hours.
const LM_BASE_SECS: u64 = 1_704_067_200;

#[derive(Debug, Clone, Copy)]
pub(crate) struct ConnCtx {
    pub conn_id: u64,
    pub edge: usize,
    pub tls: bool,
}

// ---------------------------------------------------------------------------
// listeners

pub(crate) async fn run_http(listener: TcpListener, edge: usize, st: Arc<State>) {
    let mut conns = JoinSet::new();
    loop {
        let Ok((stream, _peer)) = listener.accept().await else {
            continue;
        };
        {
            let mut g = st.lock();
            if let Some(c) = g.global.tcp_accepts_per_edge.get_mut(edge) {
                *c += 1;
            }
        }
        if st.edge(edge).down {
            drop(stream);
            continue;
        }
        let _ = stream.set_nodelay(true);
        let ctx = ConnCtx {
            conn_id: st.next_conn_id(),
            edge,
            tls: false,
        };
        conns.spawn(serve_conn(TokioIo::new(stream), ctx, st.clone()));
        while conns.try_join_next().is_some() {}
    }
}

pub(crate) async fn run_https(
    listener: TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
    st: Arc<State>,
) {
    let mut conns = JoinSet::new();
    loop {
        let Ok((stream, _peer)) = listener.accept().await else {
            continue;
        };
        st.lock().global.tls_accepts += 1;
        let _ = stream.set_nodelay(true);
        let acceptor = acceptor.clone();
        let st = st.clone();
        conns.spawn(async move {
            let delay = st.lock().tls_delay_ms;
            if delay > 0 {
                sleep(Duration::from_millis(delay)).await;
            }
            if let Ok(tls) = acceptor.accept(stream).await {
                st.lock().global.tls_handshakes_ok += 1;
                let ctx = ConnCtx {
                    conn_id: st.next_conn_id(),
                    edge: 0,
                    tls: true,
                };
                serve_conn(TokioIo::new(tls), ctx, st).await;
            }
        });
        while conns.try_join_next().is_some() {}
    }
}

async fn serve_conn<I>(io: I, ctx: ConnCtx, st: Arc<State>)
where
    I: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let svc = service_fn(move |req| {
        let st = st.clone();
        async move { Ok::<_, Infallible>(route(req, ctx, st).await) }
    });
    let _ = auto::Builder::new(TokioExecutor::new())
        .serve_connection(io, svc)
        .await;
}

// ---------------------------------------------------------------------------
// routing

async fn route(req: Request<Incoming>, ctx: ConnCtx, st: Arc<State>) -> Response<RespBody> {
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();

    if let Some(rest) = path.strip_prefix("/_admin/") {
        return admin(req, rest, &query, &st).await;
    }
    let faults = match Faults::from_query(&query) {
        Ok(f) => f,
        Err(e) => return text(StatusCode::BAD_REQUEST, &e),
    };
    if let Some(name) = path.strip_prefix("/file/") {
        let name = percent_decode(name);
        if let Some(r) = checksum_file(&st, &name, &faults) {
            return r;
        }
        return serve(&req, ctx, &st, name, faults).await;
    }
    if let Some(rest) = path.strip_prefix("/redirect/") {
        return redirect(&req, ctx, rest, &query, &faults);
    }
    if let Some(name) = path.strip_prefix("/sign/") {
        let token = {
            let mut g = st.lock();
            g.token_seq += 1;
            let token = format!("tk{}", g.token_seq);
            let expires = faults
                .ttl_ms
                .map(|ms| Instant::now() + Duration::from_millis(ms));
            g.tokens.insert(
                token.clone(),
                Token {
                    expires,
                    uses_left: faults.ttl_uses,
                },
            );
            token
        };
        let loc = with_query(&format!("/signed/{token}/{name}"), &query);
        return redirect_resp(StatusCode::FOUND, &loc);
    }
    if let Some(rest) = path.strip_prefix("/signed/") {
        let Some((token, name)) = rest.split_once('/') else {
            return text(StatusCode::NOT_FOUND, "bad signed path");
        };
        let valid = {
            let mut g = st.lock();
            match g.tokens.get_mut(token) {
                Some(t) if t.expires.is_some_and(|e| Instant::now() >= e) => false,
                Some(t) => match t.uses_left {
                    Some(0) => false,
                    Some(ref mut u) => {
                        *u -= 1;
                        true
                    }
                    None => true,
                },
                None => false,
            }
        };
        if !valid {
            let key = faults.id.clone().unwrap_or_else(|| percent_decode(name));
            st.lock().keys.entry(key).or_default().expired += 1;
            let code = status(faults.expired_status.unwrap_or(403));
            return text(code, "link expired");
        }
        return serve(&req, ctx, &st, percent_decode(name), faults).await;
    }
    text(StatusCode::NOT_FOUND, "not found")
}

fn redirect(
    req: &Request<Incoming>,
    ctx: ConnCtx,
    rest: &str,
    query: &str,
    f: &Faults,
) -> Response<RespBody> {
    let (hops, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let Ok(hops) = hops.parse::<u32>() else {
        return text(StatusCode::BAD_REQUEST, "bad hop count");
    };
    let next = if hops > 1 {
        format!("/redirect/{}/{tail}", hops - 1)
    } else {
        format!("/{tail}")
    };
    let mut loc = with_query(&next, query);
    if f.rabs == Some(true) {
        let host = req
            .headers()
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .unwrap_or("localhost");
        let scheme = if ctx.tls { "https" } else { "http" };
        loc = format!("{scheme}://{host}{loc}");
    }
    redirect_resp(status(f.rstatus.unwrap_or(302)), &loc)
}

// ---------------------------------------------------------------------------
// resource serving

async fn serve(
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
        if f.version_after == Some(n) {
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
#[expect(clippy::too_many_lines, reason = "split in pass 3 (testsrv routes)")]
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
    let size = f.size.unwrap_or(1 << 20);
    let seed = f.seed.unwrap_or(0);
    let headers = req.headers();
    let get = |h: header::HeaderName| headers.get(h).and_then(|v| v.to_str().ok());

    if f.fail_first.is_some_and(|k| n <= k) {
        let mut r = text(status(f.fail_status.unwrap_or(503)), "failing on purpose");
        add_retry_after(&mut r, f.retry_after);
        return r;
    }
    if let Some(s) = f.status {
        let mut r = text(status(s), "forced status");
        add_retry_after(&mut r, f.retry_after);
        return r;
    }
    if let Some(cred) = &f.auth {
        let want = format!("Basic {}", content::base64(cred.as_bytes()));
        if get(header::AUTHORIZATION) != Some(want.as_str()) {
            let mut r = text(StatusCode::UNAUTHORIZED, "auth required");
            r.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Basic realm=\"testsrv\""),
            );
            return r;
        }
    }
    if let Some(c) = &f.require_cookie {
        let ok = get(header::COOKIE).is_some_and(|h| h.split(';').any(|p| p.trim() == c));
        if !ok {
            return text(StatusCode::FORBIDDEN, "cookie required");
        }
    }
    if let Some(r) = &f.require_referer
        && get(header::REFERER) != Some(r.as_str())
    {
        return text(StatusCode::FORBIDDEN, "referer required");
    }
    if f.html == Some(true) {
        let mut r = Response::new(full(Bytes::from_static(
            b"<!doctype html><html><body><p>This link has expired.</p></body></html>",
        )));
        r.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        return r;
    }

    // Concurrency cap: counts in-flight responses for the key.
    let guard = {
        let mut g = st.lock();
        let ks = g.keys.entry(key.to_string()).or_default();
        if f.max_conns.is_some_and(|m| ks.active >= m) {
            drop(g);
            let mut r = text(status(f.cap_status.unwrap_or(503)), "too many connections");
            add_retry_after(&mut r, f.retry_after);
            return r;
        }
        ks.active += 1;
        ks.peak_active = ks.peak_active.max(ks.active);
        ActiveGuard {
            state: st.clone(),
            key: key.to_string(),
        }
    };
    let agg = f.agg_rate.map(|rate| {
        let mut g = st.lock();
        let ks = g.keys.entry(key.to_string()).or_default();
        match &ks.agg {
            Some(a) if a.rate() == rate => a.clone(),
            _ => {
                let a = Arc::new(AggBucket::new(rate));
                ks.agg = Some(a.clone());
                a
            }
        }
    });

    let latency = f.latency_ms.unwrap_or(0) + edge.extra_latency_ms;
    if latency > 0 {
        sleep(Duration::from_millis(latency)).await;
    }

    // Identity headers.
    let etag_core = format!("\"{seed:x}-{size:x}-v{version}{}\"", edge.etag_salt);
    let etag = match f.etag.unwrap_or(EtagMode::Strong) {
        EtagMode::Strong => Some(etag_core),
        EtagMode::Weak => Some(format!("W/{etag_core}")),
        EtagMode::None => None,
    };
    let last_modified = (f.lm != Some(false)).then(|| {
        httpdate::fmt_http_date(UNIX_EPOCH + Duration::from_secs(LM_BASE_SECS + version * 3600))
    });
    let chunked = f.chunked == Some(true);
    let ranges_ok = !(chunked || f.no_range == Some(true));

    let mut b = Response::builder().header(
        header::CONTENT_TYPE,
        f.ctype.as_deref().unwrap_or("application/octet-stream"),
    );
    if let Some(e) = &etag {
        b = b.header(header::ETAG, e.as_str());
    }
    if let Some(lm) = &last_modified {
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
    // The checksum headers that describe the whole file (see `digest_as`).
    let digest_as = f.digest_as.as_deref().unwrap_or("repr");
    let dig = |algo: &str| -> Vec<u8> {
        match f.digest {
            Some(DigestMode::Good) if algo == "sha-256" => st.digest(size, seed, version).to_vec(),
            Some(DigestMode::Good) => content::digest_of(algo, size, seed, version),
            _ => vec![
                0u8;
                if algo == "md5" {
                    16
                } else if algo == "sha-512" {
                    64
                } else {
                    32
                }
            ],
        }
    };
    if f.digest.is_some() {
        let b64 = |a: &str| content::base64(&dig(a));
        match digest_as {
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
            "want" if get(header::HeaderName::from_static("want-digest")).is_some() => {
                b = b.header("digest", format!("SHA-256={}", b64("sha-256")));
            }
            "goog" => {
                b = b
                    .header("x-goog-hash", "crc32c=AAAAAA==")
                    .header("x-goog-hash", format!("md5={}", b64("md5")));
            }
            _ => {}
        }
    }

    // Conditional GET (RFC 9110, section 13): If-None-Match (weak comparison) takes precedence
    // over If-Modified-Since.
    let not_modified = match get(header::IF_NONE_MATCH) {
        Some(inm) => etag.as_deref().is_some_and(|e| {
            let bare = |t: &str| t.trim().trim_start_matches("W/").to_string();
            inm.split(',')
                .any(|c| c.trim() == "*" || bare(c) == bare(e))
        }),
        None => match (get(header::IF_MODIFIED_SINCE), &last_modified) {
            (Some(ims), Some(lm)) => match (
                httpdate::parse_http_date(ims),
                httpdate::parse_http_date(lm),
            ) {
                (Ok(a), Ok(b)) => b <= a,
                _ => false,
            },
            _ => false,
        },
    };
    if not_modified {
        drop(guard);
        return b
            .status(StatusCode::NOT_MODIFIED)
            .body(empty())
            .unwrap_or_else(|_| internal());
    }
    if req.method() == Method::HEAD {
        if ranges_ok && f.head_no_ranges != Some(true) {
            b = b.header(header::ACCEPT_RANGES, "bytes");
        }
        if !chunked {
            b = b.header(header::CONTENT_LENGTH, f.head_size.unwrap_or(size));
        }
        drop(guard);
        return b.body(empty()).unwrap_or_else(|_| internal());
    }
    if ranges_ok {
        b = b.header(header::ACCEPT_RANGES, "bytes");
    }

    // Range selection.
    let mut range = if ranges_ok {
        get(header::RANGE).map(|r| parse_range(r, size))
    } else {
        None
    };
    if matches!(range, Some(RangeSpec::Satisfiable(..)))
        && let Some(ir) = get(header::IF_RANGE)
    {
        let strong_match = etag
            .as_deref()
            .is_some_and(|e| !e.starts_with("W/") && e == ir);
        let date_match = last_modified.as_deref() == Some(ir);
        if !(strong_match || date_match) {
            range = None;
        }
    }

    let (code, from, len) = match range {
        Some(RangeSpec::Unsatisfiable) => {
            drop(guard);
            return b
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                .body(empty())
                .unwrap_or_else(|_| internal());
        }
        Some(RangeSpec::Satisfiable(start, end)) => {
            let from = (start + f.cr_shift.unwrap_or(0)).min(end);
            let total = f.cr_total.unwrap_or(size);
            b = b.header(header::CONTENT_RANGE, format!("bytes {from}-{end}/{total}"));
            (StatusCode::PARTIAL_CONTENT, from, end - from + 1)
        }
        Some(RangeSpec::Ignore) | None => (StatusCode::OK, 0, size),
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

    let (tx, rx) = mpsc::channel(4);
    let plan = StreamPlan {
        seed,
        version,
        from,
        len,
        rate: edge.rate_override.or(f.rate),
        agg,
        drop_after: f.drop_after,
        stall_after: f.stall_after,
        stall_ms: f.stall_ms,
    };
    let st2 = st.clone();
    let key2 = key.to_string();
    tokio::spawn(async move {
        let _guard = guard;
        let mut sink = Sink::Http(tx);
        pump(&mut sink, &plan, |n| record_sent(&st2, &key2, idx, n)).await;
    });
    let body = ChanBody {
        rx,
        len: (!chunked).then_some(len),
    };
    // Body checksums: only for a full response.
    if f.digest.is_some() && code == StatusCode::OK {
        match digest_as {
            "content" => {
                b = b.header(
                    "content-digest",
                    format!("sha-256=:{}:", content::base64(&dig("sha-256"))),
                );
            }
            "md5" => b = b.header("content-md5", content::base64(&dig("md5"))),
            _ => {}
        }
    }
    b.status(code)
        .body(body.boxed())
        .unwrap_or_else(|_| internal())
}

/// A checksum file for a resource (`name.sha256`, `SHA256SUMS` and so on), when `name` is
/// one: the text if the resource's `sums` asks for it, else 404.
fn checksum_file(st: &State, name: &str, f: &Faults) -> Option<Response<RespBody>> {
    let (algo, base, own) = if let Some(b) = name.strip_suffix(".sha256") {
        ("sha-256", b, true)
    } else if let Some(b) = name.strip_suffix(".sha512") {
        ("sha-512", b, true)
    } else if let Some(b) = name.strip_suffix(".md5") {
        ("md5", b, true)
    } else if name == "SHA256SUMS" {
        ("sha-256", "", false)
    } else if name == "SHA512SUMS" {
        ("sha-512", "", false)
    } else {
        return None;
    };
    // Counted under "sums:<name>", so tests can see that nobody asked.
    st.lock()
        .keys
        .entry(format!("sums:{name}"))
        .or_default()
        .requests += 1;
    let wanted = match f.sums.as_deref() {
        Some("both") => true,
        Some("own") => own,
        Some("folder") => !own,
        _ => false,
    };
    if !wanted {
        return Some(text(StatusCode::NOT_FOUND, "no such checksum file"));
    }
    let listed = if own {
        base.to_string()
    } else {
        f.sums_name
            .clone()
            .or_else(|| f.id.clone())
            .unwrap_or_else(|| "download.bin".into())
    };
    let key = f.id.clone().unwrap_or_else(|| listed.clone());
    let (size, seed) = (f.size.unwrap_or(1 << 20), f.seed.unwrap_or(0));
    let hex = content::hex(&content::digest_of(algo, size, seed, st.version(&key)));
    // Another file's line first, so a reader must match by name.
    let decoy = content::hex(&content::digest_of(algo, 1000, seed + 1, 0));
    let tag = match algo {
        "sha-512" => "SHA512",
        "md5" => "MD5",
        _ => "SHA256",
    };
    let body = match f.sums_style.as_deref().unwrap_or("gnu") {
        "bsd" => format!("{tag} (other.bin) = {decoy}\n{tag} ({listed}) = {hex}\n"),
        "lone" => format!("{hex}\n"),
        "ps" => format!(
            "\u{feff}\r\nAlgorithm       Hash        Path\r\n---------       ----        ----\r\n\
             {tag}          {}  C:\\Users\\me\\Downloads\\other.bin\r\n\
             {tag}          {}  C:\\Users\\me\\My Downloads\\{listed}\r\n",
            decoy.to_uppercase(),
            hex.to_uppercase()
        ),
        "win" => format!(
            "\u{feff}{} *dist\\other.bin\r\n{} *dist\\{listed}\r\n",
            decoy.to_uppercase(),
            hex.to_uppercase()
        ),
        _ => format!("{decoy}  other.bin\n{hex}  {listed}\n"),
    };
    let body = if own && f.sums_style.as_deref() == Some("lone") {
        format!("{hex}\n")
    } else {
        body
    };
    Some(
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .header(header::CONTENT_LENGTH, body.len())
            .body(full(Bytes::from(body)))
            .unwrap_or_else(|_| internal()),
    )
}

pub(crate) fn record_sent(st: &State, key: &str, idx: usize, n: u64) {
    let mut g = st.lock();
    if let Some(ks) = g.keys.get_mut(key) {
        ks.bytes_sent += n;
        if let Some(l) = ks.log.get_mut(idx) {
            l.bytes_sent += n;
        }
    }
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

// ---------------------------------------------------------------------------
// body pumping (shared with FTP)

#[derive(Debug, Clone)]
pub(crate) struct StreamPlan {
    pub seed: u64,
    pub version: u64,
    pub from: u64,
    pub len: u64,
    pub rate: Option<u64>,
    pub agg: Option<Arc<AggBucket>>,
    pub drop_after: Option<u64>,
    pub stall_after: Option<u64>,
    pub stall_ms: Option<u64>,
}

pub(crate) enum Sink {
    Http(mpsc::Sender<io::Result<Bytes>>),
    Tcp(tokio::net::TcpStream),
}

impl Sink {
    async fn send(&mut self, b: Bytes) -> bool {
        match self {
            Sink::Http(tx) => tx.send(Ok(b)).await.is_ok(),
            Sink::Tcp(s) => tokio::io::AsyncWriteExt::write_all(s, &b).await.is_ok(),
        }
    }

    async fn closed(&self) {
        match self {
            Sink::Http(tx) => tx.closed().await,
            Sink::Tcp(_) => std::future::pending().await,
        }
    }

    async fn abort(&mut self) {
        if let Sink::Http(tx) = self {
            // hyper drops its write buffer when the body errors. Wait until it has taken
            // every queued chunk and had a chance to flush, so the client really receives
            // exactly `drop_after` bytes before the connection dies.
            for _ in 0..1000 {
                if tx.capacity() == tx.max_capacity() || tx.is_closed() {
                    break;
                }
                sleep(Duration::from_millis(1)).await;
            }
            sleep(Duration::from_millis(20)).await;
            let e = io::Error::new(io::ErrorKind::ConnectionAborted, "testsrv: drop_after");
            let _ = tx.send(Err(e)).await;
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PumpEnd {
    Complete,
    Dropped,
    Gone,
}

pub(crate) async fn pump(sink: &mut Sink, p: &StreamPlan, mut on_sent: impl FnMut(u64)) -> PumpEnd {
    let chunk_max: u64 = match p.rate {
        Some(r) => (r / 20).clamp(1024, 16 * 1024),
        None => 64 * 1024,
    };
    let start = Instant::now();
    let mut sent = 0u64;
    let mut stalled = false;
    while sent < p.len {
        let mut n = chunk_max.min(p.len - sent);
        if let Some(d) = p.drop_after {
            if sent >= d {
                sink.abort().await;
                return PumpEnd::Dropped;
            }
            n = n.min(d - sent);
        }
        if let Some(s) = p.stall_after {
            if !stalled && sent >= s {
                stalled = true;
                if let Some(ms) = p.stall_ms {
                    tokio::select! {
                        () = sleep(Duration::from_millis(ms)) => {}
                        () = sink.closed() => return PumpEnd::Gone,
                    }
                } else {
                    sink.closed().await;
                    return PumpEnd::Gone;
                }
            } else if !stalled {
                n = n.min(s - sent);
            }
        }
        if let Some(r) = p.rate {
            let due = start + Duration::from_secs_f64(sent as f64 / r.max(1) as f64);
            tokio::select! {
                () = sleep_until(due) => {}
                () = sink.closed() => return PumpEnd::Gone,
            }
        }
        if let Some(a) = &p.agg {
            let at = a.reserve(n);
            tokio::select! {
                () = sleep_until(at) => {}
                () = sink.closed() => return PumpEnd::Gone,
            }
        }
        let mut buf = vec![0u8; num::u64_to_usize(n)];
        content::fill(p.seed, p.version, p.from + sent, &mut buf);
        if !sink.send(Bytes::from(buf)).await {
            return PumpEnd::Gone;
        }
        sent += n;
        on_sent(n);
    }
    PumpEnd::Complete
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

// ---------------------------------------------------------------------------
// admin API

async fn admin(
    req: Request<Incoming>,
    rest: &str,
    query: &str,
    st: &Arc<State>,
) -> Response<RespBody> {
    let method = req.method().clone();
    let body = match req.into_body().collect().await {
        Ok(c) => c.to_bytes(),
        Err(_) => return text(StatusCode::BAD_REQUEST, "unreadable body"),
    };
    let arg = |prefix: &str| rest.strip_prefix(prefix).map(percent_decode);
    match method {
        Method::GET if rest == "stats" => {
            let key = query
                .split('&')
                .find_map(|p| p.strip_prefix("key="))
                .map(percent_decode);
            match key {
                Some(k) => json(&st.stats(&k)),
                None => json(&st.all_stats()),
            }
        }
        Method::GET if rest == "global" => json(&st.global_stats()),
        Method::POST => {
            if let Some(key) = arg("script/") {
                match serde_json::from_slice::<Script>(&body) {
                    Ok(s) => {
                        st.set_script(&key, s);
                        json(&serde_json::json!({"ok": true}))
                    }
                    Err(e) => text(StatusCode::BAD_REQUEST, &e.to_string()),
                }
            } else if let Some(key) = arg("bump/") {
                json(&serde_json::json!({"version": st.bump(&key)}))
            } else if let Some(i) = arg("edge/") {
                let Ok(i) = i.parse::<usize>() else {
                    return text(StatusCode::BAD_REQUEST, "bad edge index");
                };
                match serde_json::from_slice::<EdgeConfig>(&body) {
                    Ok(cfg) => {
                        if st.set_edge(i, cfg) {
                            json(&serde_json::json!({"ok": true}))
                        } else {
                            text(StatusCode::NOT_FOUND, "no such edge")
                        }
                    }
                    Err(e) => text(StatusCode::BAD_REQUEST, &e.to_string()),
                }
            } else if rest == "tls" {
                #[derive(serde::Deserialize)]
                struct Tls {
                    handshake_delay_ms: u64,
                }
                match serde_json::from_slice::<Tls>(&body) {
                    Ok(t) => {
                        st.set_tls_handshake_delay(t.handshake_delay_ms);
                        json(&serde_json::json!({"ok": true}))
                    }
                    Err(e) => text(StatusCode::BAD_REQUEST, &e.to_string()),
                }
            } else if rest == "expire-all" {
                st.expire_all_tokens();
                json(&serde_json::json!({"ok": true}))
            } else if rest == "reset" {
                st.reset();
                json(&serde_json::json!({"ok": true}))
            } else {
                text(StatusCode::NOT_FOUND, "unknown admin endpoint")
            }
        }
        _ => text(StatusCode::NOT_FOUND, "unknown admin endpoint"),
    }
}

// ---------------------------------------------------------------------------
// helpers

fn full(b: Bytes) -> RespBody {
    Full::new(b).map_err(|never| match never {}).boxed()
}

fn empty() -> RespBody {
    full(Bytes::new())
}

fn status(code: u16) -> StatusCode {
    StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

fn text(code: StatusCode, msg: &str) -> Response<RespBody> {
    let mut r = Response::new(full(Bytes::from(format!("{msg}\n"))));
    *r.status_mut() = code;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    r
}

fn json<T: Serialize>(v: &T) -> Response<RespBody> {
    match serde_json::to_vec_pretty(v) {
        Ok(b) => {
            let mut r = Response::new(full(Bytes::from(b)));
            r.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            r
        }
        Err(_) => internal(),
    }
}

fn internal() -> Response<RespBody> {
    let mut r = Response::new(empty());
    *r.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
    r
}

fn redirect_resp(code: StatusCode, loc: &str) -> Response<RespBody> {
    let mut r = text(code, "redirect");
    if let Ok(v) = HeaderValue::from_str(loc) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    r
}

fn add_retry_after(r: &mut Response<RespBody>, secs: Option<u64>) {
    if let Some(s) = secs {
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(s));
    }
}

fn with_query(path: &str, query: &str) -> String {
    if query.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{query}")
    }
}

/// Synthetic Last-Modified for a version, exposed for tests.
pub fn last_modified_for(version: u64) -> String {
    httpdate::fmt_http_date(UNIX_EPOCH + Duration::from_secs(LM_BASE_SECS + version * 3600))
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
