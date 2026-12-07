mod common;

use std::time::{Duration, Instant};

use common::{connect, get};
use rdm_testsrv::content::{self, base64};
use rdm_testsrv::{EdgeConfig, Faults, Script, TestServer, last_modified_for};

#[tokio::test]
async fn full_get_and_identity() {
    let srv = TestServer::start().await.unwrap();
    let r = get(srv.http_addr(0), "/file/a.bin?size=100000&seed=5", &[]).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-length"), Some("100000"));
    assert_eq!(r.header("accept-ranges"), Some("bytes"));
    assert_eq!(r.header("etag"), Some("\"5-186a0-v0\""));
    assert_eq!(
        r.header("last-modified"),
        Some(last_modified_for(0).as_str())
    );
    assert_eq!(r.body, content::bytes(5, 0, 0, 100_000));
}

#[tokio::test]
async fn range_requests() {
    let srv = TestServer::start().await.unwrap();
    let a = srv.http_addr(0);
    let full = content::bytes(1, 0, 0, 1000);
    let r = get(a, "/file/r?size=1000&seed=1", &[("range", "bytes=10-19")]).await;
    assert_eq!(r.status, 206);
    assert_eq!(r.header("content-range"), Some("bytes 10-19/1000"));
    assert_eq!(r.body, &full[10..20]);
    let r = get(a, "/file/r?size=1000&seed=1", &[("range", "bytes=990-")]).await;
    assert_eq!(r.body, &full[990..]);
    let r = get(a, "/file/r?size=1000&seed=1", &[("range", "bytes=-5")]).await;
    assert_eq!(r.header("content-range"), Some("bytes 995-999/1000"));
    let r = get(a, "/file/r?size=1000&seed=1", &[("range", "bytes=1000-")]).await;
    assert_eq!(r.status, 416);
    assert_eq!(r.header("content-range"), Some("bytes */1000"));
    let r = get(a, "/file/r?size=1000&seed=1", &[("range", "bytes=0-1,5-6")]).await;
    assert_eq!(r.status, 200, "multi-range is ignored");
}

#[tokio::test]
async fn keep_alive_reuse_and_request_log() {
    let srv = TestServer::start().await.unwrap();
    let mut c = connect(srv.http_addr(0)).await;
    for i in 0..3u64 {
        let range = format!("bytes={}-{}", i * 100, i * 100 + 99);
        let r = c
            .get(
                "/file/k?size=1000",
                &[("range", &range), ("accept-encoding", "identity")],
            )
            .await;
        assert_eq!(r.status, 206);
    }
    let st = srv.stats("k");
    assert_eq!(st.requests, 3);
    assert_eq!(st.connections, 1);
    assert_eq!(st.bytes_sent, 300);
    assert!(
        st.log
            .iter()
            .all(|l| l.accept_encoding.as_deref() == Some("identity"))
    );
    assert_eq!(st.log[1].served, Some((100, 199)));
    assert_eq!(st.log[0].http_version, "HTTP/1.1");
}

#[tokio::test]
async fn no_range_and_wrong_content_range() {
    let srv = TestServer::start().await.unwrap();
    let a = srv.http_addr(0);
    let r = get(
        a,
        "/file/n?size=1000&no_range=1",
        &[("range", "bytes=10-19")],
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body.len(), 1000);
    assert!(r.header("accept-ranges").is_none());

    let r = get(
        a,
        "/file/n?size=1000&cr_shift=5&cr_total=2000",
        &[("range", "bytes=10-19")],
    )
    .await;
    assert_eq!(r.status, 206);
    assert_eq!(r.header("content-range"), Some("bytes 15-19/2000"));
    assert_eq!(r.body, content::bytes(0, 0, 15, 5));
}

#[tokio::test]
async fn drop_after_aborts_mid_body() {
    let srv = TestServer::start().await.unwrap();
    let r = get(
        srv.http_addr(0),
        "/file/d?size=500000&drop_after=123456",
        &[],
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body.len(), 123_456);
    assert!(r.error.is_some(), "client must observe an aborted body");
}

#[tokio::test]
async fn stall_with_duration_then_completes() {
    let srv = TestServer::start().await.unwrap();
    let t = Instant::now();
    let r = get(
        srv.http_addr(0),
        "/file/s?size=100000&stall_after=1000&stall_ms=300",
        &[],
    )
    .await;
    assert!(t.elapsed() >= Duration::from_millis(280));
    assert_eq!(r.body.len(), 100_000);
}

#[tokio::test]
async fn stall_forever_releases_when_client_leaves() {
    let srv = TestServer::start().await.unwrap();
    let addr = srv.http_addr(0);
    let res = tokio::time::timeout(
        Duration::from_millis(300),
        get(addr, "/file/sf?size=100000&stall_after=5000", &[]),
    )
    .await;
    assert!(res.is_err(), "stalled response must not complete");
    for _ in 0..50 {
        if srv.stats("sf").active == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(srv.stats("sf").active, 0);
    assert!(srv.stats("sf").bytes_sent >= 5000);
}

#[tokio::test]
async fn per_connection_rate() {
    let srv = TestServer::start().await.unwrap();
    let t = Instant::now();
    let r = get(srv.http_addr(0), "/file/rate?size=200000&rate=1MB", &[]).await;
    assert_eq!(r.body.len(), 200_000);
    let el = t.elapsed();
    assert!(el >= Duration::from_millis(150), "too fast: {el:?}");
    assert!(el < Duration::from_millis(1500), "too slow: {el:?}");
}

#[tokio::test]
async fn aggregate_rate_is_shared() {
    let srv = TestServer::start().await.unwrap();
    let a = srv.http_addr(0);
    let t = Instant::now();
    let (r1, r2) = tokio::join!(
        get(a, "/file/agg?size=100000&agg_rate=1MB", &[]),
        get(a, "/file/agg?size=100000&agg_rate=1MB", &[])
    );
    assert_eq!(r1.body.len() + r2.body.len(), 200_000);
    assert!(
        t.elapsed() >= Duration::from_millis(150),
        "{:?}",
        t.elapsed()
    );
    assert_eq!(srv.stats("agg").peak_active, 2);
}

#[tokio::test]
async fn max_conns_cap_returns_status_and_retry_after() {
    let srv = TestServer::start().await.unwrap();
    let a = srv.http_addr(0);
    let q = "/file/cap?size=100000&max_conns=1&cap_status=429&retry_after=2&stall_after=10";
    let first = tokio::spawn(async move { get(a, q, &[]).await });
    for _ in 0..50 {
        if srv.stats("cap").active == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let r = get(a, q, &[]).await;
    assert_eq!(r.status, 429);
    assert_eq!(r.header("retry-after"), Some("2"));
    first.abort();
}

#[tokio::test]
async fn version_after_changes_identity_and_content() {
    let srv = TestServer::start().await.unwrap();
    let a = srv.http_addr(0);
    let r1 = get(a, "/file/v?size=64&version_after=2", &[]).await;
    let r2 = get(a, "/file/v?size=64&version_after=2", &[]).await;
    assert_ne!(r1.header("etag"), r2.header("etag"));
    assert_ne!(r1.header("last-modified"), r2.header("last-modified"));
    assert_ne!(r1.body, r2.body);
    assert_eq!(r2.body, content::bytes(0, 1, 0, 64));
    assert_eq!(srv.version("v"), 1);
    srv.bump("v");
    let r3 = get(a, "/file/v?size=64", &[]).await;
    assert_eq!(r3.body, content::bytes(0, 2, 0, 64));
}

#[tokio::test]
async fn if_range_honored() {
    let srv = TestServer::start().await.unwrap();
    let a = srv.http_addr(0);
    let etag = get(a, "/file/ir?size=100", &[])
        .await
        .header("etag")
        .unwrap()
        .to_string();
    let r = get(
        a,
        "/file/ir?size=100",
        &[("range", "bytes=0-9"), ("if-range", &etag)],
    )
    .await;
    assert_eq!(r.status, 206);
    let r = get(
        a,
        "/file/ir?size=100",
        &[("range", "bytes=0-9"), ("if-range", "\"other\"")],
    )
    .await;
    assert_eq!(r.status, 200);
    let lm = last_modified_for(0);
    let r = get(
        a,
        "/file/ir?size=100&etag=none",
        &[("range", "bytes=0-9"), ("if-range", &lm)],
    )
    .await;
    assert_eq!(r.status, 206);
    let r = get(
        a,
        "/file/ir?size=100&etag=weak",
        &[("range", "bytes=0-9"), ("if-range", "W/\"0-64-v0\"")],
    )
    .await;
    assert_eq!(r.status, 200, "weak validators never match If-Range");
}

#[tokio::test]
async fn chunked_without_length() {
    let srv = TestServer::start().await.unwrap();
    let r = get(
        srv.http_addr(0),
        "/file/c?size=70000&chunked=1",
        &[("range", "bytes=0-9")],
    )
    .await;
    assert_eq!(r.status, 200);
    assert!(r.header("content-length").is_none());
    assert_eq!(r.header("transfer-encoding"), Some("chunked"));
    assert_eq!(r.body, content::bytes(0, 0, 0, 70_000));
}

#[tokio::test]
async fn redirect_chain() {
    let srv = TestServer::start().await.unwrap();
    let a = srv.http_addr(0);
    let r = get(a, "/redirect/3/file/x?size=10", &[]).await;
    assert_eq!(r.status, 302);
    assert_eq!(r.header("location"), Some("/redirect/2/file/x?size=10"));
    let r = get(a, "/redirect/1/file/x?size=10&rstatus=307", &[]).await;
    assert_eq!(r.status, 307);
    assert_eq!(r.header("location"), Some("/file/x?size=10&rstatus=307"));
    let r = get(a, "/redirect/1/file/x?rabs=1", &[]).await;
    assert_eq!(
        r.header("location"),
        Some(format!("http://{a}/file/x?rabs=1").as_str())
    );
}

#[tokio::test]
async fn signed_urls_expire_and_reissue() {
    let srv = TestServer::start().await.unwrap();
    let a = srv.http_addr(0);
    let loc = get(a, "/sign/s.bin?size=10&ttl_uses=2", &[])
        .await
        .header("location")
        .unwrap()
        .to_string();
    assert!(loc.starts_with("/signed/"));
    assert_eq!(get(a, &loc, &[]).await.status, 200);
    assert_eq!(get(a, &loc, &[]).await.status, 200);
    assert_eq!(get(a, &loc, &[]).await.status, 403);
    let loc2 = get(a, "/sign/s.bin?size=10&ttl_uses=2", &[])
        .await
        .header("location")
        .unwrap()
        .to_string();
    assert_ne!(loc, loc2);
    assert_eq!(get(a, &loc2, &[]).await.status, 200);
    srv.expire_all_tokens();
    assert_eq!(get(a, &loc2, &[]).await.status, 403);

    let loc3 = get(a, "/sign/s.bin?size=10&ttl_ms=50&expired_status=410", &[])
        .await
        .header("location")
        .unwrap()
        .to_string();
    assert_eq!(get(a, &loc3, &[]).await.status, 200);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(get(a, &loc3, &[]).await.status, 410);
    assert_eq!(
        srv.stats("s.bin").requests,
        4,
        "signed and /file share the key"
    );
    assert_eq!(srv.stats("s.bin").expired, 3);
}

#[tokio::test]
async fn scripts_via_api_and_http_admin() {
    let srv = TestServer::start().await.unwrap();
    let a = srv.http_addr(0);
    srv.set_script(
        "sc",
        Script::new().on_nth(
            2,
            Faults {
                status: Some(500),
                ..Faults::default()
            },
        ),
    );
    assert_eq!(get(a, "/file/sc?size=10", &[]).await.status, 200);
    assert_eq!(get(a, "/file/sc?size=10", &[]).await.status, 500);
    assert_eq!(get(a, "/file/sc?size=10", &[]).await.status, 200);

    // Same thing over the HTTP admin API (POST with a JSON body).
    let body = r#"[{"from":2,"faults":{"drop_after":5}}]"#;
    let s = tokio::net::TcpStream::connect(a).await.unwrap();
    let mut io = s;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let req = format!(
        "POST /_admin/script/sc2 HTTP/1.1\r\nhost: x\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    io.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    io.read_to_string(&mut out).await.unwrap();
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    assert!(get(a, "/file/sc2?size=100", &[]).await.error.is_none());
    let r = get(a, "/file/sc2?size=100", &[]).await;
    assert_eq!(r.body.len(), 5);

    let r = get(
        a,
        "/file/ff?size=10&fail_first=2&fail_status=503&retry_after=1",
        &[],
    )
    .await;
    assert_eq!((r.status, r.header("retry-after")), (503, Some("1")));
    assert_eq!(
        get(a, "/file/ff?size=10&fail_first=2", &[]).await.status,
        503
    );
    assert_eq!(
        get(a, "/file/ff?size=10&fail_first=2", &[]).await.status,
        200
    );

    let st = get(a, "/_admin/stats?key=sc", &[]).await;
    let v: serde_json::Value = serde_json::from_slice(&st.body).unwrap();
    assert_eq!(v["requests"], 3);
    assert_eq!(v["statuses"]["500"], 1);
}

#[tokio::test]
async fn auth_cookie_referer() {
    let srv = TestServer::start().await.unwrap();
    let a = srv.http_addr(0);
    let r = get(a, "/file/au?size=10&auth=u:p", &[]).await;
    assert_eq!(r.status, 401);
    assert!(r.header("www-authenticate").unwrap().starts_with("Basic"));
    let basic = format!("Basic {}", base64(b"u:p"));
    assert_eq!(
        get(a, "/file/au?size=10&auth=u:p", &[("authorization", &basic)])
            .await
            .status,
        200
    );
    assert_eq!(
        get(a, "/file/co?size=10&require_cookie=s%3D1", &[])
            .await
            .status,
        403
    );
    assert_eq!(
        get(
            a,
            "/file/co?size=10&require_cookie=s%3D1",
            &[("cookie", "a=b; s=1")]
        )
        .await
        .status,
        200
    );
    assert_eq!(
        get(
            a,
            "/file/re?size=10&require_referer=http://p/",
            &[("referer", "http://p/")]
        )
        .await
        .status,
        200
    );
}

#[tokio::test]
async fn head_can_lie() {
    let srv = TestServer::start().await.unwrap();
    let a = srv.http_addr(0);
    let r = connect(a)
        .await
        .req(
            "HEAD",
            "/file/h?size=1000&head_size=5&head_no_ranges=1",
            &[],
        )
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-length"), Some("5"));
    assert!(r.header("accept-ranges").is_none());
    assert_eq!(r.body, [] as [u8; 0]);
}

#[tokio::test]
async fn digest_and_metadata_headers() {
    let srv = TestServer::start().await.unwrap();
    let a = srv.http_addr(0);
    let r = get(a, "/file/dg?size=5000&seed=3&digest=1&ce=gzip&cd=a%20b.bin&cd_star=%E2%82%AC.bin&ctype=video/mp4", &[]).await;
    let want = format!("sha-256=:{}:", base64(&content::sha256(5000, 3, 0)));
    assert_eq!(r.header("repr-digest"), Some(want.as_str()));
    assert_eq!(r.header("content-encoding"), Some("gzip"));
    assert_eq!(r.header("content-type"), Some("video/mp4"));
    assert_eq!(
        r.header("content-disposition"),
        Some("attachment; filename=\"a b.bin\"; filename*=UTF-8''%E2%82%AC.bin")
    );
    assert!(
        r.header("content-disposition")
            .unwrap()
            .contains("filename=\"a b.bin\"")
    );
    let bad = get(a, "/file/dg?size=5000&digest=bad", &[]).await;
    assert_ne!(bad.header("repr-digest"), Some(want.as_str()));
}

#[tokio::test]
async fn bad_parameter_is_400_and_latency_applies() {
    let srv = TestServer::start().await.unwrap();
    let a = srv.http_addr(0);
    assert_eq!(get(a, "/file/x?sise=1", &[]).await.status, 400);
    let t = Instant::now();
    get(a, "/file/x?size=1&latency_ms=150", &[]).await;
    assert!(t.elapsed() >= Duration::from_millis(140));
}

#[tokio::test]
async fn edges_have_independent_identity() {
    let srv = TestServer::builder().edges(3).start().await.unwrap();
    srv.set_edge(
        1,
        EdgeConfig {
            etag_salt: "-e1".into(),
            ..EdgeConfig::default()
        },
    );
    srv.set_edge(
        2,
        EdgeConfig {
            version_offset: 1,
            ..EdgeConfig::default()
        },
    );
    let r0 = get(srv.http_addr(0), "/file/e?size=64", &[]).await;
    let r1 = get(srv.http_addr(1), "/file/e?size=64", &[]).await;
    let r2 = get(srv.http_addr(2), "/file/e?size=64", &[]).await;
    assert_ne!(r0.header("etag"), r1.header("etag"));
    assert_eq!(
        r0.body, r1.body,
        "salt changes the validator, not the bytes"
    );
    assert_ne!(r0.body, r2.body, "version offset = stale/different content");
    let st = srv.stats("e");
    assert_eq!(
        st.log.iter().map(|l| l.edge).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );

    srv.set_edge(
        1,
        EdgeConfig {
            down: true,
            ..EdgeConfig::default()
        },
    );
    let s = tokio::net::TcpStream::connect(srv.http_addr(1))
        .await
        .unwrap();
    let res = hyper::client::conn::http1::handshake::<_, http_body_util::Empty<bytes::Bytes>>(
        hyper_util::rt::TokioIo::new(s),
    )
    .await;
    if let Ok((mut sr, conn)) = res {
        tokio::spawn(conn);
        let req = http::Request::get("/file/e")
            .body(http_body_util::Empty::new())
            .unwrap();
        assert!(
            sr.send_request(req).await.is_err(),
            "down edge must not answer"
        );
    }
    assert_eq!(srv.global_stats().tcp_accepts_per_edge[1], 2);
}

#[tokio::test]
async fn admin_bump_and_reset() {
    let srv = TestServer::start().await.unwrap();
    let a = srv.http_addr(0);
    get(a, "/file/z?size=10", &[]).await;
    let r = connect(a).await.req("POST", "/_admin/bump/z", &[]).await;
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(v["version"], 1);
    connect(a).await.req("POST", "/_admin/reset", &[]).await;
    assert_eq!(srv.stats("z").requests, 0);
    assert_eq!(srv.version("z"), 0);
}

#[tokio::test]
async fn conditional_requests() {
    let srv = TestServer::start().await.unwrap();
    let a = srv.http_addr(0);
    let r = get(a, "/file/cg?size=100", &[]).await;
    let (etag, lm) = (
        r.header("etag").unwrap().to_string(),
        r.header("last-modified").unwrap().to_string(),
    );
    assert_eq!(
        get(a, "/file/cg?size=100", &[("if-none-match", &etag)])
            .await
            .status,
        304
    );
    assert_eq!(
        get(a, "/file/cg?size=100", &[("if-modified-since", &lm)])
            .await
            .status,
        304
    );
    srv.bump("cg");
    assert_eq!(
        get(a, "/file/cg?size=100", &[("if-none-match", &etag)])
            .await
            .status,
        200
    );
    assert_eq!(
        get(a, "/file/cg?size=100", &[("if-modified-since", &lm)])
            .await
            .status,
        200
    );
}
