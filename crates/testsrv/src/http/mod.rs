//! HTTP(S) service: listeners and routing. Files are served by `resource`,
//! checksum files by `sums`, the admin API by `admin`.

mod admin;
mod resource;
mod sums;

use std::convert::Infallible;
use std::io;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use bytes::Bytes;
use http::{HeaderValue, Request, Response, StatusCode, header};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use serde::Serialize;
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep};

use crate::faults::{Faults, percent_decode};
use crate::state::{State, Token};

use admin::admin;
use resource::serve;
use sums::checksum_file;

pub(crate) type RespBody = BoxBody<Bytes, io::Error>;

/// Base for synthetic `Last-Modified`: 2024-01-01T00:00:00Z, plus `version` hours.
const LM_BASE_SECS: u64 = 1_704_067_200;

#[derive(Debug, Clone, Copy)]
pub(crate) struct ConnCtx {
    pub conn_id: u64,
    pub edge: usize,
    pub tls: bool,
}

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
        return sign(&st, name, &query, &faults);
    }
    if let Some(rest) = path.strip_prefix("/signed/") {
        return signed(&req, ctx, &st, rest, faults).await;
    }
    if let Some(name) = path.strip_prefix("/blob/") {
        return match st.blob(&percent_decode(name)) {
            Some(b) => {
                let mut r = Response::new(full(Bytes::from(b)));
                r.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/octet-stream"),
                );
                r
            }
            None => text(StatusCode::NOT_FOUND, "not found"),
        };
    }
    text(StatusCode::NOT_FOUND, "not found")
}

/// `/sign/NAME`: a redirect to a fresh signed link, which expires after
/// `ttl_ms` or `ttl_uses`.
fn sign(st: &State, name: &str, query: &str, faults: &Faults) -> Response<RespBody> {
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
    let loc = with_query(&format!("/signed/{token}/{name}"), query);
    redirect_resp(StatusCode::FOUND, &loc)
}

/// `/signed/TOKEN/NAME`: the file while the token is good, else "expired".
async fn signed(
    req: &Request<Incoming>,
    ctx: ConnCtx,
    st: &Arc<State>,
    rest: &str,
    faults: Faults,
) -> Response<RespBody> {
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
    serve(req, ctx, st, percent_decode(name), faults).await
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
