//! Engine tests against testsrv.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ldm_core::alloc::AllocConfig;
use ldm_core::download::{self, DownloadError, Outcome, Policy};
use ldm_core::journal::{Journal, MemJournal};
use ldm_testkit::TmpDir;
use ldm_testkit::download::{Fetch, policy};
use ldm_testkit::sha256_file;
use ldm_testsrv::{EdgeConfig, Faults, Script, TestServer, content};
use url::Url;

fn tmpdir(tag: &str) -> TmpDir {
    TmpDir::new("ldm-dl-", tag)
}

fn assert_content(c: &download::Completed, size: u64, seed: u64, version: u64) {
    assert_eq!(c.bytes, size);
    assert_eq!(std::fs::metadata(&c.path).unwrap().len(), size);
    assert_eq!(
        sha256_file(&c.path),
        content::sha256(size, seed, version),
        "content mismatch"
    );
    let part = format!("{}.ldm-part", c.path.display());
    assert!(
        !std::path::Path::new(&part).exists(),
        "part file left behind"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn segmented_download_with_reuse() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("seg");
    let r = Fetch::new(&srv.url("/file/seg.bin?size=16MiB&seed=3&rate=4MB"), &dir)
        .run()
        .await;
    let c = r.completed();
    assert_content(c, 16 << 20, 3, 0);
    assert_eq!(c.path, dir.join("seg.bin"));
    let st = srv.stats("seg.bin");
    assert!(
        st.peak_active >= 4,
        "expected parallel connections, peak {}",
        st.peak_active
    );
    assert!(
        st.log
            .iter()
            .all(|l| l.accept_encoding.as_deref() == Some("identity"))
    );
    assert!(st.log.iter().all(|l| l.http_version == "HTTP/1.1"));
    assert!(
        st.log
            .iter()
            .skip(1)
            .all(|l| l.range.as_deref().is_some_and(|r| !r.ends_with('-'))),
        "bounded ranges"
    );
    // Bytes fetched twice stay small: at most DRAIN_MAX drained per range, plus the
    // probe's open range.
    assert!(
        st.bytes_sent < (16 << 20) + (8 << 20),
        "over-fetched {} bytes",
        st.bytes_sent
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn keep_alive_connections_are_reused() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("reuse");
    // One slow connection makes the fast ones finish early and take splits of its
    // range: those follow-up ranges must go over the existing keep-alive connections.
    srv.set_script(
        "reuse.bin",
        Script::new().on_nth(
            2,
            Faults {
                rate: Some(300_000),
                ..Faults::default()
            },
        ),
    );
    let pol = Policy {
        max_connections: 4,
        alloc: AllocConfig {
            min_segment: 64 << 10,
            align: 4096,
            ..policy().alloc
        },
        ..policy()
    };
    let r = Fetch::new(&srv.url("/file/reuse.bin?size=8MiB&rate=2MB"), &dir)
        .policy(pol)
        .run()
        .await;
    assert_content(r.completed(), 8 << 20, 0, 0);
    let st = srv.stats("reuse.bin");
    assert!(
        st.requests > st.connections,
        "no reuse: {} requests on {} connections",
        st.requests,
        st.connections
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn adaptive_ramp_on_per_connection_throttle() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("ramp");
    let pol = Policy {
        adaptive: true,
        max_connections: 8,
        ..policy()
    };
    let t = Instant::now();
    let r = Fetch::new(&srv.url("/file/ramp.bin?size=24MiB&rate=1MB"), &dir)
        .policy(pol)
        .run()
        .await;
    assert_content(r.completed(), 24 << 20, 0, 0);
    assert!(
        srv.stats("ramp.bin").peak_active >= 6,
        "ramp did not reach the cap"
    );
    assert!(
        t.elapsed() < Duration::from_secs(12),
        "too slow: {:?}",
        t.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn survives_drops_and_stalls() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("faults");
    srv.set_script(
        "f.bin",
        Script::new()
            .every(
                3,
                Faults {
                    drop_after: Some(300_000),
                    ..Faults::default()
                },
            )
            .on_nth(
                4,
                Faults {
                    stall_after: Some(50_000),
                    ..Faults::default()
                },
            ),
    );
    let r = Fetch::new(&srv.url("/file/f.bin?size=12MiB&seed=9&rate=3MB"), &dir)
        .run()
        .await;
    assert_content(r.completed(), 12 << 20, 9, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn not_resumable_and_chunked_use_one_connection() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("single");
    let r = Fetch::new(&srv.url("/file/nr.bin?size=3MiB&no_range=1"), &dir)
        .run()
        .await;
    assert_content(r.completed(), 3 << 20, 0, 0);
    assert!(!r.view.resumable);
    assert_eq!(srv.stats("nr.bin").requests, 1);
    let r = Fetch::new(&srv.url("/file/ch.bin?size=3MiB&chunked=1&seed=2"), &dir)
        .run()
        .await;
    assert_content(r.completed(), 3 << 20, 2, 0);
    let r = Fetch::new(&srv.url("/file/empty.bin?size=0"), &dir)
        .run()
        .await;
    assert_eq!(r.completed().bytes, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn redirect_chain_and_disposition_name() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("redir");
    let url = srv.url("/redirect/4/file/r.bin?size=2MiB&cd_star=..%2F..%2Fevil%20name.iso");
    let r = Fetch::new(&url, &dir).run().await;
    let c = r.completed();
    assert_content(c, 2 << 20, 0, 0);
    assert_eq!(
        c.path,
        dir.join("evil name.iso"),
        "traversal stripped, RFC 8187 decoded"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn file_changed_mid_download_is_never_completed() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("changed");
    let r = Fetch::new(
        &srv.url("/file/chg.bin?size=16MiB&rate=2MB&version_after=4"),
        &dir,
    )
    .run()
    .await;
    assert!(
        matches!(r.out, Err(DownloadError::FileChanged(_))),
        "{:?}",
        r.out
    );
    assert!(!dir.join("chg.bin").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_then_resume_completes_without_refetching() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("resume");
    let j: Arc<dyn Journal> = Arc::new(MemJournal::default());
    let url = srv.url("/file/pr.bin?size=16MiB&seed=5&rate=500kB");
    let r = Fetch::new(&url, &dir)
        .journal(j.clone())
        .stop_after(Duration::from_millis(1200))
        .run()
        .await;
    let Ok(Outcome::Paused { durable, .. }) = r.out else {
        panic!("expected pause, got {:?}", r.out)
    };
    assert!(durable > 0, "nothing durable after 1.5 s");
    assert!(dir.join("pr.bin.ldm-part").exists());
    let sent_before = srv.stats("pr.bin").bytes_sent;
    let r = Fetch::new(&url, &dir).journal(j).run().await;
    let c = r.completed();
    assert!(c.resumed);
    assert_content(c, 16 << 20, 5, 0);
    let refetched = srv.stats("pr.bin").bytes_sent - sent_before;
    assert!(
        refetched < (16 << 20) - durable + (2 << 20),
        "resume re-downloaded too much: {refetched}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_detects_changed_file_and_restarts_only_with_consent() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("chg-resume");
    let j: Arc<dyn Journal> = Arc::new(MemJournal::default());
    let url = srv.url("/file/cr.bin?size=8MiB&rate=400kB");
    let r = Fetch::new(&url, &dir)
        .journal(j.clone())
        .stop_after(Duration::from_millis(800))
        .run()
        .await;
    assert!(matches!(r.out, Ok(Outcome::Paused { .. })));
    srv.bump("cr.bin");
    let r = Fetch::new(&url, &dir).journal(j.clone()).run().await;
    assert!(
        matches!(r.out, Err(DownloadError::FileChanged(_))),
        "{:?}",
        r.out
    );
    assert!(
        dir.join("cr.bin.ldm-part").exists(),
        "partial data must be kept"
    );
    let r = Fetch::new(&url, &dir)
        .policy(Policy {
            restart_if_changed: true,
            ..policy()
        })
        .journal(j)
        .run()
        .await;
    assert_content(r.completed(), 8 << 20, 0, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn weak_validators_resume_via_overlap_sample() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("weak");
    let j: Arc<dyn Journal> = Arc::new(MemJournal::default());
    let url = srv.url("/file/w.bin?size=8MiB&rate=400kB&etag=weak&lm=0");
    let r = Fetch::new(&url, &dir)
        .journal(j.clone())
        .stop_after(Duration::from_millis(800))
        .run()
        .await;
    assert!(matches!(r.out, Ok(Outcome::Paused { .. })));
    let r = Fetch::new(&url, &dir).journal(j).run().await;
    assert_content(r.completed(), 8 << 20, 0, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_signed_url_is_re_resolved() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("signed");
    // The signed target expires after 1.2 s; the download needs ~2.6 s, and periodic
    // drops force new requests after the expiry.
    srv.set_script(
        "s.bin",
        Script::new().every(
            3,
            Faults {
                drop_after: Some(400_000),
                ..Faults::default()
            },
        ),
    );
    let url = srv.url("/sign/s.bin?size=8MiB&rate=400kB&ttl_ms=1200");
    let r = Fetch::new(&url, &dir).run().await;
    assert_content(r.completed(), 8 << 20, 0, 0);
    assert!(
        srv.stats("s.bin").expired > 0,
        "the link never expired; test is vacuous"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn digests_verify_or_fail() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("digest");
    let r = Fetch::new(&srv.url("/file/d1.bin?size=4MiB&digest=1"), &dir)
        .run()
        .await;
    assert!(r.completed().verified);
    let r = Fetch::new(&srv.url("/file/d2.bin?size=4MiB&digest=bad"), &dir)
        .run()
        .await;
    assert!(
        matches!(r.out, Err(DownloadError::Integrity { .. })),
        "{:?}",
        r.out
    );
    let good = content::sha256(1 << 20, 0, 0).to_vec();
    let r = Fetch::new(&srv.url("/file/d3.bin?size=1MiB"), &dir)
        .digest(good)
        .run()
        .await;
    assert!(r.completed().verified);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pasted_md5_or_sha1_is_checked_before_the_file_gets_its_name() {
    use ldm_core::proto::{DigestAlgo, Hasher};
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("md5");
    let size = 3usize << 20;
    let data = content::bytes(0, 0, 0, size);
    let digest = |a| {
        let mut h = Hasher::new(a);
        h.update(&data);
        h.finalize()
    };
    for (i, algo) in [DigestAlgo::Md5, DigestAlgo::Sha1, DigestAlgo::Sha512]
        .into_iter()
        .enumerate()
    {
        let r = Fetch::new(
            &srv.url(&format!("/file/ok{i}.bin?size=3MiB&rate=8MB")),
            &dir,
        )
        .digest(digest(algo))
        .run()
        .await;
        let c = r.completed();
        assert!(c.verified, "{algo:?}");
        assert!(
            c.sha256.is_none(),
            "SHA-256 is only kept when it was the one checked"
        );
    }
    let mut wrong = digest(DigestAlgo::Md5);
    wrong[0] ^= 1;
    let r = Fetch::new(&srv.url("/file/bad.bin?size=3MiB"), &dir)
        .digest(wrong)
        .run()
        .await;
    match &r.out {
        Err(e @ DownloadError::Integrity { algo, .. }) => {
            assert_eq!(*algo, "md5");
            assert!(e.to_string().contains("doesn't match the checksum"));
        }
        other => panic!("{other:?}"),
    }
    assert!(
        !dir.join("bad.bin").exists(),
        "a bad file keeps its temporary name"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn connections_spread_over_edges_and_bad_edge_is_quarantined() {
    let srv = TestServer::builder().edges(3).start().await.unwrap();
    srv.set_edge(
        2,
        EdgeConfig {
            etag_salt: "-stale".into(),
            ..EdgeConfig::default()
        },
    );
    let dir = tmpdir("edges");
    let mut pol = policy();
    pol.http
        .resolve
        .insert(("cdn.test".into(), 80), srv.http_addrs().to_vec());
    let r = Fetch::new(
        "http://cdn.test/file/e.bin?size=16MiB&rate=2MB&seed=4",
        &dir,
    )
    .policy(pol)
    .run()
    .await;
    assert_content(r.completed(), 16 << 20, 4, 0);
    let st = srv.stats("e.bin");
    let served = |e| {
        st.log
            .iter()
            .filter(|l| l.edge == e && l.status == 206)
            .count()
    };
    assert!(
        served(0) > 0 && served(1) > 0,
        "connections not spread: {:?}",
        (served(0), served(1))
    );
    assert!(
        st.log
            .iter()
            .filter(|l| l.edge == 2)
            .all(|l| l.status != 206),
        "inconsistent edge used"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn connection_cap_503_lowers_target() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("cap");
    let r = Fetch::new(
        &srv.url("/file/cap.bin?size=8MiB&rate=2MB&max_conns=3&retry_after=0"),
        &dir,
    )
    .run()
    .await;
    assert_content(r.completed(), 8 << 20, 0, 0);
    assert!(srv.stats("cap.bin").peak_active <= 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn slow_tail_connection_does_not_hold_the_download() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("tail");
    // Request #2 (the first split) is 40x slower than the rest.
    srv.set_script(
        "t.bin",
        Script::new().on_nth(
            2,
            Faults {
                rate: Some(50_000),
                ..Faults::default()
            },
        ),
    );
    let pol = Policy {
        max_connections: 4,
        ..policy()
    };
    let t = Instant::now();
    let r = Fetch::new(&srv.url("/file/t.bin?size=8MiB&rate=2MB"), &dir)
        .policy(pol)
        .run()
        .await;
    assert_content(r.completed(), 8 << 20, 0, 0);
    // Alone, the slow connection would need ~40 s for its half.
    assert!(
        t.elapsed() < Duration::from_secs(15),
        "tail dragged: {:?}",
        t.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn gone_and_numbered_names() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("gone");
    let r = Fetch::new(&srv.url("/file/x.bin?status=404"), &dir)
        .run()
        .await;
    assert!(
        matches!(r.out, Err(DownloadError::Gone(404))),
        "{:?}",
        r.out
    );
    std::fs::write(dir.join("n.bin"), b"keep me").unwrap();
    let r = Fetch::new(&srv.url("/file/n.bin?size=100000"), &dir)
        .run()
        .await;
    assert_eq!(r.completed().path, dir.join("n (1).bin"));
    assert_eq!(std::fs::read(dir.join("n.bin")).unwrap(), b"keep me");
}

#[tokio::test(flavor = "multi_thread")]
async fn dead_address_in_dns_does_not_throttle() {
    // "localhost" commonly resolves to ::1 and 127.0.0.1 while a server listens on one.
    let srv = TestServer::start().await.unwrap();
    let dead = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap(); // closed on drop
    let dir = tmpdir("dead");
    let mut pol = policy();
    pol.http
        .resolve
        .insert(("dual.test".into(), 80), vec![dead, srv.http_addr(0)]);
    let r = Fetch::new("http://dual.test/file/dd.bin?size=16MiB&rate=2MB", &dir)
        .policy(pol)
        .run()
        .await;
    assert_content(r.completed(), 16 << 20, 0, 0);
    assert!(
        srv.stats("dd.bin").peak_active >= 4,
        "a dead address collapsed the connection count"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn learned_host_cap_is_used_next_time() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("learn");
    let j: Arc<dyn Journal> = Arc::new(MemJournal::default());
    let pol = Policy {
        adaptive: true,
        ..policy()
    };
    let r = Fetch::new(
        &srv.url("/file/l1.bin?size=8MiB&rate=2MB&max_conns=3&retry_after=0"),
        &dir,
    )
    .policy(pol.clone())
    .journal(j.clone())
    .run()
    .await;
    assert_content(r.completed(), 8 << 20, 0, 0);
    assert!(
        srv.stats("l1.bin").statuses.contains_key(&503),
        "first download should hit the cap"
    );
    let cap = j
        .host_cap(&format!("127.0.0.1:{}", srv.http_addr(0).port()))
        .unwrap();
    assert!(cap.is_some_and(|c| c <= 3), "learned cap {cap:?}");
    // Second download from the same host starts at the learned cap. One 503 is
    // still fine: a connection that ends early is closed and replaced, and the
    // server can see the new one before it sees the old one close.
    let r = Fetch::new(
        &srv.url("/file/l2.bin?size=8MiB&rate=2MB&max_conns=3&retry_after=0"),
        &dir,
    )
    .policy(pol)
    .journal(j)
    .run()
    .await;
    assert_content(r.completed(), 8 << 20, 0, 0);
    let stats = srv.stats("l2.bin");
    let refused = stats.statuses.get(&503).copied().unwrap_or(0);
    assert!(
        refused <= 1,
        "second download still probed past the cap: {refused} refused"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn check_remote_detects_changes() {
    use ldm_core::download::{RemoteState, check_remote};
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("check");
    let j: Arc<dyn Journal> = Arc::new(MemJournal::default());
    let url = srv.url("/file/sy.bin?size=1MiB");
    let r = Fetch::new(&url, &dir).journal(j.clone()).run().await;
    r.completed();
    let key = format!("{}|{url}", dir.display());
    let known = j.load(&key).unwrap().unwrap().identity;
    let u = Url::parse(&url).unwrap();
    assert_eq!(
        check_remote(&u, &[], &known, &policy()).await.unwrap(),
        RemoteState::Unchanged
    );
    srv.bump("sy.bin");
    assert!(matches!(
        check_remote(&u, &[], &known, &policy()).await.unwrap(),
        RemoteState::Changed(_)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn probe_reports_name_size_and_resumability_without_downloading() {
    use ldm_core::download::probe;
    let srv = TestServer::start().await.unwrap();
    let u = Url::parse(&srv.url(
        "/redirect/2/file/p.bin?size=3MiB&id=pr&cd_star=..%2Freport%20q3.pdf&ctype=application/pdf",
    ))
    .unwrap();
    let p = probe(&u, &[], &policy()).await.unwrap();
    assert_eq!(p.file_name, "report q3.pdf");
    assert_eq!(p.total, Some(3 << 20));
    assert!(p.resumable);
    assert_eq!(p.content_type.as_deref(), Some("application/pdf"));
    assert!(p.final_url.path().ends_with("/file/p.bin"));
    // The connection was dropped after the headers: nowhere near the whole body.
    assert!(srv.stats("pr").bytes_sent < 1 << 20);

    let u = Url::parse(&srv.url("/file/n.bin?size=1MiB&no_range=1")).unwrap();
    let p = probe(&u, &[], &policy()).await.unwrap();
    assert_eq!(p.total, Some(1 << 20));
    assert!(!p.resumable);

    let u = Url::parse(&srv.url("/file/g.bin?status=404")).unwrap();
    assert!(probe(&u, &[], &policy()).await.is_err());
}

/// The record a fresh download commits before creating its part file.
fn early_record(
    key: &str,
    url: &str,
    dir: &std::path::Path,
    name: &str,
    size: u64,
) -> ldm_core::journal::JournalRecord {
    use ldm_core::journal::{JournalRecord, RecordState, SourceRecord};
    let dest = dir.join(name);
    JournalRecord {
        key: key.into(),
        state: RecordState::Downloading,
        sources: vec![SourceRecord {
            original_url: url.into(),
            final_url: Some(url.into()),
            headers: vec![],
        }],
        part_path: ldm_core::storage::part_path_for(&dest),
        dest_path: dest,
        resumable: true,
        identity: ldm_core::proto::Identity {
            total: Some(size),
            ..Default::default()
        },
        expected_digest: None,
        actual_sha256: None,
        segments: vec![ldm_core::alloc::SegSnap {
            start: 0,
            end: size,
            mark: 0,
        }],
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn crash_after_journal_before_part_file_starts_clean() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("crash-early");
    let j: Arc<dyn Journal> = Arc::new(MemJournal::default());
    let url = srv.url("/file/ce.bin?size=1MiB&seed=9");
    // Killed between the commit and the file's creation: record, no file.
    j.commit(&early_record(
        &format!("{}|{url}", dir.display()),
        &url,
        &dir,
        "ce.bin",
        1 << 20,
    ))
    .unwrap();
    let r = Fetch::new(&url, &dir).journal(j).run().await;
    let c = r.completed();
    assert_eq!(c.path, dir.join("ce.bin"), "same name, not a numbered one");
    assert_content(c, 1 << 20, 9, 0);
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        1,
        "nothing left over"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn crash_right_after_part_file_creation_resumes_into_it() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("crash-created");
    let j: Arc<dyn Journal> = Arc::new(MemJournal::default());
    let url = srv.url("/file/cc.bin?size=1MiB&seed=10");
    let rec = early_record(
        &format!("{}|{url}", dir.display()),
        &url,
        &dir,
        "cc.bin",
        1 << 20,
    );
    drop(ldm_core::storage::PartFile::create(&rec.part_path, Some(1 << 20)).unwrap());
    j.commit(&rec).unwrap();
    let r = Fetch::new(&url, &dir).journal(j).run().await;
    let c = r.completed();
    assert_eq!(c.path, dir.join("cc.bin"));
    assert_content(c, 1 << 20, 10, 0);
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        1,
        "nothing left over"
    );
}

/// Killed after the last byte was saved but before the rename, on a server that
/// can't resume: the file is finished from disk, without asking the server.
#[tokio::test(flavor = "multi_thread")]
async fn a_fully_saved_download_finishes_even_if_the_server_cant_resume() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("crash-full-norange");
    let j: Arc<dyn Journal> = Arc::new(MemJournal::default());
    let url = srv.url("/file/fn.bin?size=1MiB&seed=12&no_range=1");
    let size = 1u64 << 20;
    let mut rec = early_record(
        &format!("{}|{url}", dir.display()),
        &url,
        &dir,
        "fn.bin",
        size,
    );
    rec.resumable = false;
    rec.segments[0].mark = size;
    let part = ldm_core::storage::PartFile::create(&rec.part_path, Some(size)).unwrap();
    part.write_at(0, &content::bytes(12, 0, 0, usize::try_from(size).unwrap()))
        .unwrap();
    drop(part);
    j.commit(&rec).unwrap();
    let r = Fetch::new(&url, &dir).journal(j).run().await;
    assert_content(r.completed(), size, 12, 0);
    assert_eq!(
        srv.stats("fn.bin").requests,
        0,
        "nothing asked from the server"
    );
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        1,
        "nothing left over"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn speed_limit_holds_and_can_change_while_running() {
    use ldm_core::limit::Limiter;
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("limit");
    // 2 MiB at 1 MB/s over one connection. The limiter lets one burst through at
    // once (a quarter second: 250 kB) and charges each chunk after it arrives, so
    // the last chunk is never waited for (at most one hyper read: 8 KiB + 400 KiB,
    // hyper's default maximum). Everything else waits: at least
    // (2 MiB - 250 kB - 408 KiB) / 1 MB/s, about 1.43 s.
    let url = srv.url("/file/lim.bin?size=2MiB&seed=3");
    let pol = Policy {
        limiter: Limiter::new(Some(1_000_000)),
        max_connections: 1,
        ..policy()
    };
    let t = std::time::Instant::now();
    let r = Fetch::new(&url, &dir).policy(pol).run().await;
    let took = t.elapsed();
    assert_content(r.completed(), 2 << 20, 3, 0);
    let free = 250_000.0 + 417_792.0;
    let least = Duration::from_secs_f64(((2u64 << 20) as f64 - free) / 1_000_000.0);
    assert!(
        took >= least && took < Duration::from_secs(5),
        "limited to 1 MB/s: took {took:?}, at least {least:?}"
    );

    // 4 MiB at 100 kB/s would take 40 s; lifting the limit after 0.5 s finishes it.
    let url = srv.url("/file/lim2.bin?size=4MiB&seed=4");
    let lim = Limiter::new(Some(100_000));
    let pol = Policy {
        limiter: lim.clone(),
        ..policy()
    };
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        lim.set_rate(None);
    });
    let t = std::time::Instant::now();
    let r = Fetch::new(&url, &dir).policy(pol).run().await;
    assert_content(r.completed(), 4 << 20, 4, 0);
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
}

/// A run with a fixed journal key, so the address can change between runs
/// (the host keys by download id).
fn keyed(key: &str, url: &str, dir: &std::path::Path) -> Fetch {
    Fetch::new(url, dir).key(key).file_name("big.bin")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_address_for_the_same_file_resumes_where_it_stopped() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("swap");
    let j: Arc<dyn Journal> = Arc::new(MemJournal::default());
    // 72 MiB so the second sample near the end is taken too.
    let old = srv.url("/file/old.bin?size=72MiB&seed=9&rate=1MB&etag=strong");
    let r = keyed("k", &old, &dir)
        .journal(j.clone())
        .stop_once_saved(4 << 20)
        .run()
        .await;
    let Ok(Outcome::Paused { durable, .. }) = r.out else {
        panic!("expected pause, got {:?}", r.out)
    };
    assert!(durable > 4 << 20, "too little downloaded: {durable}");
    // What was saved, exactly: the spans the new address must not be asked for.
    let saved: Vec<(u64, u64)> = j
        .load("k")
        .unwrap()
        .unwrap()
        .segments
        .iter()
        .filter(|s| s.mark > s.start)
        .map(|s| (s.start, s.mark))
        .collect();

    // A different file at the new address (other bytes, same size): refused, data kept.
    let wrong = srv.url("/file/wrong.bin?size=72MiB&seed=10");
    let r = keyed("k", &wrong, &dir).journal(j.clone()).run().await;
    assert!(
        matches!(&r.out, Err(DownloadError::FileChanged(m)) if m.contains("different file")),
        "{:?}",
        r.out
    );
    // A different size: refused too.
    let short = srv.url("/file/short.bin?size=71MiB&seed=9");
    let r = keyed("k", &short, &dir).journal(j.clone()).run().await;
    assert!(
        matches!(r.out, Err(DownloadError::FileChanged(_))),
        "{:?}",
        r.out
    );
    assert!(
        dir.join("big.bin.ldm-part").exists(),
        "partial data must be kept"
    );

    // The same file at a new address (another validator form too): it continues.
    let new = srv.url("/file/new.bin?size=72MiB&seed=9&etag=weak");
    let r = keyed("k", &new, &dir).journal(j.clone()).run().await;
    let c = r.completed();
    assert!(c.resumed);
    assert_content(c, 72 << 20, 9, 0);
    // Apart from the small check samples, no request asks for a saved byte. (The
    // server's own byte count isn't used: it includes what it pushed into the
    // socket before a connection LDM no longer needed was closed.)
    for l in &srv.stats("new.bin").log {
        let Some((a, b)) = l.range.as_deref().and_then(|r| {
            let (a, b) = r.strip_prefix("bytes=")?.split_once('-')?;
            Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()? + 1))
        }) else {
            continue;
        };
        if b - a <= 64 << 10 {
            continue; // a check sample
        }
        assert!(
            saved.iter().all(|&(s, e)| b <= s || a >= e),
            "the new address was asked for saved bytes: {a}-{b} (saved {saved:?})"
        );
    }
    // Two small samples (start and end) were checked before going on.
    let samples = srv
        .stats("new.bin")
        .log
        .iter()
        .filter_map(|l| {
            l.range
                .as_deref()?
                .strip_prefix("bytes=")
                .map(str::to_owned)
        })
        .filter(|r| {
            let (a, b) = r.split_once('-').unwrap();
            let (a, b): (u64, u64) = (a.parse().unwrap(), b.parse().unwrap_or(u64::MAX));
            b - a < 64 << 10
        })
        .count();
    assert!(
        samples >= 2,
        "expected start and end samples, saw {samples}"
    );
}

/// Failed attempts that still got further than before don't count toward
/// giving up: here every attempt fails, each a little later in the file,
/// with only 2 attempts allowed in a row without progress.
#[tokio::test(flavor = "multi_thread")]
async fn attempts_that_get_further_do_not_use_up_retries() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("further");
    let drop_at = |n: u64| Faults {
        drop_after: Some(n * 300_000),
        ..Faults::default()
    };
    srv.set_script(
        "g.bin",
        Script::new()
            .on_nth(1, drop_at(1))
            .on_nth(2, drop_at(2))
            .on_nth(3, drop_at(3))
            .on_nth(4, drop_at(4)),
    );
    let r = Fetch::new(&srv.url("/file/g.bin?size=2MiB&seed=4&no_range=1"), &dir)
        .policy(Policy {
            max_attempts: 2,
            retry_delay: Duration::from_millis(50),
            ..policy()
        })
        .run()
        .await;
    assert_content(r.completed(), 2 << 20, 4, 0);
    assert_eq!(srv.stats("g.bin").requests, 5);
}

/// The waits between failed attempts stay short: three failures in a row
/// cost about 1 + 2 + 4 s with the default first wait, not minutes.
#[tokio::test(flavor = "multi_thread")]
async fn waits_between_attempts_stay_short() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("short");
    let t = std::time::Instant::now();
    let r = Fetch::new(
        &srv.url("/file/w.bin?size=64KiB&seed=5&fail_first=3&fail_status=503"),
        &dir,
    )
    .policy(Policy {
        max_attempts: 8,
        retry_delay: Policy::default().retry_delay,
        ..policy()
    })
    .run()
    .await;
    assert_content(r.completed(), 64 << 10, 5, 0);
    let took = t.elapsed();
    assert!(
        took > Duration::from_secs(5) && took < Duration::from_secs(9),
        "took {took:?}"
    );
}

/// After a start from zero because the file changed, the old file's bytes
/// don't count. Here the new file comes from a server that can't resume:
/// each try starts over and gets further than the last, but never as far as
/// the old file had come. That is progress, and the download completes.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_change_progress_counts_from_zero() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("change-best");
    let j: Arc<dyn Journal> = Arc::new(MemJournal::default());
    let one = Policy {
        max_connections: 1,
        retry_delay: Duration::from_millis(50),
        ..policy()
    };
    // Most of the old file, then a pause. The server goes quiet after 3 MiB, so
    // the file can't be complete before the stop.
    let old = srv.url("/file/z.bin?size=4MiB&seed=7&stall_after=3MiB");
    let r = Fetch::new(&old, &dir)
        .key("z")
        .policy(one.clone())
        .journal(j.clone())
        .stop_once_saved(2 << 20)
        .run()
        .await;
    let Ok(Outcome::Paused { durable, .. }) = r.out else {
        panic!("{:?}", r.out)
    };
    assert!(durable > 2 << 20, "{durable}");
    // The file changes, and its server can't resume any more: each response
    // breaks off a little later than the one before.
    srv.bump("z.bin");
    let n0 = srv.stats("z.bin").requests;
    let mut script = Script::new();
    for k in 1..=6 {
        script = script.on_nth(
            n0 + k,
            Faults {
                drop_after: Some(k * 300_000),
                ..Faults::default()
            },
        );
    }
    srv.set_script("z.bin", script);
    let r = Fetch::new(&srv.url("/file/z.bin?size=4MiB&seed=7&no_range=1"), &dir)
        .key("z")
        .policy(Policy {
            max_attempts: 2,
            restart_if_changed: true,
            ..one
        })
        .journal(j)
        .run()
        .await;
    assert_content(r.completed(), 4 << 20, 7, 1);
}

/// A file that changes on every request can't be downloaded: after a few
/// starts from zero the download stops with "changed", whatever the try
/// count allows.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_keeps_changing_stops() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("keeps-changing");
    let r = Fetch::new(
        &srv.url("/file/k.bin?size=8MiB&seed=8&rate=2MB&version_every=1"),
        &dir,
    )
    .policy(Policy {
        max_attempts: 50,
        restart_if_changed: true,
        retry_delay: Duration::from_millis(50),
        ..policy()
    })
    .run()
    .await;
    assert!(
        matches!(r.out, Err(DownloadError::FileChanged(_))),
        "{:?}",
        r.out
    );
    // About 35 with the cap; without it, all 50 tries (over 400 requests).
    let n = srv.stats("k.bin").requests;
    assert!(n < 100, "{n} requests");
}

/// Small files are read whole, through redirects; a larger body than
/// allowed and a status other than 200 are refused.
#[tokio::test(flavor = "multi_thread")]
async fn small_files_are_read_whole_and_capped() {
    let srv = TestServer::start().await.unwrap();
    srv.put("u.json", b"{\"v\":1}".to_vec());
    let at = |p: &str| Url::parse(&srv.url(p)).unwrap();
    let body = download::fetch_small(&policy(), &at("/redirect/2/blob/u.json"), 100).await;
    assert_eq!(body.unwrap(), b"{\"v\":1}");
    let r = download::fetch_small(&policy(), &at("/blob/u.json"), 3).await;
    assert!(matches!(r, Err(DownloadError::Protocol(_))), "{r:?}");
    srv.unput("u.json");
    let r = download::fetch_small(&policy(), &at("/blob/u.json"), 100).await;
    assert!(matches!(r, Err(DownloadError::Http(404))), "{r:?}");
}
