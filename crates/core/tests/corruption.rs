//! Corruption hunt: the engine must never report a download as finished unless
//! every byte is right, must never panic, and must never hang, whatever the server
//! and the user do. Loopback only (testsrv); small files.
//!
//! `random_faults_never_complete_a_wrong_file` mixes, per case: odd file sizes,
//! connection counts, dropped and stalled responses, 503 caps, server errors, a
//! server that lies about the range it sends, no range support, chunked bodies,
//! weak or missing validators, wrong digests, the file changing on the server
//! (between runs and during a run), and the user stopping and resuming at random
//! times. `RDM_FUZZ_CASES` (default 12) sets how many cases; `RDM_FUZZ_SEED`
//! repeats a run; `RDM_FUZZ_DIR` picks the disk (default: the temp folder).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rdm_core::alloc::AllocConfig;
use rdm_core::download::{self, DownloadError, DownloadRequest, DownloadView, Outcome, Policy};
use rdm_core::journal::{Journal, MemJournal};
use rdm_core::storage::remove_tree_within;
use rdm_testsrv::{Faults, Script, TestServer, content};
use tokio::sync::watch;
use url::Url;

fn base_dir() -> PathBuf {
    std::env::var_os("RDM_FUZZ_DIR").map_or_else(std::env::temp_dir, PathBuf::from)
}

fn tmpdir(tag: &str) -> TmpDir {
    let base = base_dir();
    let d = base.join(format!("rdm-fz-{tag}-{}", std::process::id()));
    remove_tree_within(&d, &base, "rdm-fz-").unwrap();
    std::fs::create_dir_all(&d).unwrap();
    TmpDir {
        path: d,
        root: base,
        prefix: "rdm-fz-",
    }
}

/// A test's temp folder: removed when the test ends, also when it fails (a panic
/// unwinds through `Drop`), so test runs never pile up files in the temp folder.
struct TmpDir {
    path: PathBuf,
    root: PathBuf,
    prefix: &'static str,
}

impl std::ops::Deref for TmpDir {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.path
    }
}

// Prints as the path itself (tests build journal keys from `{dir:?}`).
impl std::fmt::Debug for TmpDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.path.fmt(f)
    }
}

impl AsRef<std::path::Path> for TmpDir {
    fn as_ref(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = rdm_core::storage::remove_tree_within(&self.path, &self.root, self.prefix);
    }
}

fn cleanup(d: &Path) {
    remove_tree_within(d, &base_dir(), "rdm-fz-").unwrap();
}

/// xorshift64*: small and reproducible.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
    fn pick<T: Copy>(&mut self, xs: &[T]) -> T {
        xs[usize::try_from(self.below(xs.len() as u64)).unwrap()]
    }
}

fn sha256_file(p: &Path) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(std::fs::read(p).unwrap()).into()
}

fn leftovers(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(std::result::Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".rdm-part") || n.ends_with(".rdm-tmp"))
        .collect()
}

/// One run of the engine in its own task (a panic shows up as an error here),
/// stopped after `stop_after` if given.
async fn run(
    url: &str,
    dir: &Path,
    pol: Policy,
    journal: Arc<dyn Journal>,
    stop_after: Option<Duration>,
) -> Result<Outcome, DownloadError> {
    let url = Url::parse(url).unwrap();
    let req = DownloadRequest {
        key: format!("{}|{url}", dir.display()),
        url,
        dest_dir: dir.to_path_buf(),
        file_name: None,
        headers: vec![],
        expected_digest: None,
    };
    let (ptx, _prx) = watch::channel(DownloadView::default());
    let (stx, srx) = watch::channel(false);
    if let Some(d) = stop_after {
        tokio::spawn(async move {
            tokio::time::sleep(d).await;
            let _ = stx.send(true);
        });
    } else {
        std::mem::forget(stx);
    }
    let task = tokio::spawn(download::run(req, pol, journal, ptx, srx));
    let joined = tokio::time::timeout(Duration::from_secs(90), task)
        .await
        .expect("download hung for 90 s");
    match joined {
        Err(e) if e.is_panic() => panic!("the engine panicked: {e}"),
        Err(e) => panic!("download task failed: {e}"),
        Ok(r) => r,
    }
}

fn policy(r: &mut Rng) -> Policy {
    Policy {
        max_connections: r.pick(&[1, 2, 4, 8, 16]),
        adaptive: r.chance(50),
        alloc: AllocConfig {
            min_segment: r.pick(&[64 << 10, 256 << 10, 1 << 20]),
            min_gain: 0.1,
            endgame_max_bytes: 4 << 20,
            endgame_min_t: 0.5,
            align: 4096,
        },
        commit_interval: Duration::from_millis(r.pick(&[50, 200, 700])),
        stall_timeout: Duration::from_secs(2),
        max_attempts: 8,
        buffer_size: r.pick(&[16 << 10, 64 << 10, 256 << 10]),
        ..Policy::default()
    }
}

/// A partial file cut short by something else (a sync tool, a copy, a disk
/// problem) must not end up as zeros in the finished file: the missing part is
/// downloaded again.
#[tokio::test(flavor = "multi_thread")]
async fn a_partial_file_cut_short_is_downloaded_again() {
    let srv = TestServer::start().await.unwrap();
    for (i, cut) in [0.5f64, 0.0, 0.999].into_iter().enumerate() {
        let dir = tmpdir(&format!("cut{i}"));
        let j: Arc<dyn Journal> = Arc::new(MemJournal::default());
        let size = 6u64 << 20;
        // 3 MB/s for all connections together: about 2 s for the file.
        let url = srv.url(&format!("/file/cut{i}.bin?size=6MiB&seed={i}&agg_rate=3MB"));
        let mut pol = Policy {
            max_connections: 4,
            commit_interval: Duration::from_millis(100),
            ..Policy::default()
        };
        pol.alloc.min_segment = 256 << 10;
        let out = run(
            &url,
            &dir,
            pol.clone(),
            j.clone(),
            Some(Duration::from_millis(1200)),
        )
        .await;
        let durable = match out {
            Ok(Outcome::Paused { durable, .. }) => durable,
            other => panic!("expected a pause, got {other:?}"),
        };
        assert!(durable > 0, "nothing was saved before the stop");
        let part = dir.join(format!("cut{i}.bin.rdm-part"));
        let f = std::fs::OpenOptions::new().write(true).open(&part).unwrap();
        f.set_len(rdm_model::num::f64_to_u64(size as f64 * cut))
            .unwrap();
        drop(f);
        match run(&url, &dir, pol, j, None).await {
            Ok(Outcome::Completed(c)) => {
                assert_eq!(c.bytes, size);
                assert_eq!(
                    sha256_file(&c.path),
                    content::sha256(size, i as u64, 0),
                    "cut at {cut}: the finished file is wrong"
                );
            }
            other => panic!("expected completion, got {other:?}"),
        }
        assert_eq!(leftovers(&dir), [] as [std::string::String; 0]);
        cleanup(&dir);
    }
}

/// A server that can't continue a download from the middle (it ignores ranges):
/// when the connection breaks, or the user pauses, the download starts over and
/// finishes, instead of failing with "the file has changed" (found by the fuzz
/// test below).
#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_ranges_starts_over_after_a_break_or_a_pause() {
    let srv = TestServer::start().await.unwrap();
    let size = 2u64 << 20;
    // A broken connection: the second request is the start-over.
    let dir = tmpdir("norange-drop");
    srv.set_script(
        "nr-drop.bin",
        Script::new().on_nth(
            1,
            Faults {
                drop_after: Some(700_000),
                ..Faults::default()
            },
        ),
    );
    let url = srv.url("/file/nr-drop.bin?size=2MiB&seed=3&no_range=1&rate=4MB");
    let j: Arc<dyn Journal> = Arc::new(MemJournal::default());
    match run(&url, &dir, Policy::default(), j, None).await {
        Ok(Outcome::Completed(c)) => {
            assert_eq!(sha256_file(&c.path), content::sha256(size, 3, 0));
        }
        other => panic!("expected completion, got {other:?}"),
    }
    // Such a server is never asked for the middle of the file: two requests, both
    // for the whole file, the second one complete.
    let log = srv.stats("nr-drop.bin").log;
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(
        log.iter()
            .all(|l| l.range.as_deref() == Some("bytes=0-") && l.if_range.is_none()),
        "{log:?}"
    );
    assert_eq!(log[1].bytes_sent, size, "{log:?}");
    assert_eq!(leftovers(&dir), [] as [std::string::String; 0]);
    cleanup(&dir);
    // Paused, then resumed: same thing.
    let dir = tmpdir("norange-pause");
    let url = srv.url("/file/nr-pause.bin?size=2MiB&seed=4&no_range=1&rate=1MB");
    let j: Arc<dyn Journal> = Arc::new(MemJournal::default());
    let first = run(
        &url,
        &dir,
        Policy::default(),
        j.clone(),
        Some(Duration::from_millis(600)),
    )
    .await;
    assert!(
        matches!(first, Ok(Outcome::Paused { durable, .. }) if durable > 0),
        "{first:?}"
    );
    match run(&url, &dir, Policy::default(), j, None).await {
        Ok(Outcome::Completed(c)) => {
            assert_eq!(sha256_file(&c.path), content::sha256(size, 4, 0));
        }
        other => panic!("expected completion, got {other:?}"),
    }
    assert_eq!(leftovers(&dir), [] as [std::string::String; 0]);
    cleanup(&dir);
}

/// A response with a different part of the file than asked for (a broken proxy or
/// cache): nothing from it is written. Once is asked again and the download
/// finishes; a server that always does it fails with a clear error, never with
/// "the file has changed" and never with wrong bytes.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_range_is_asked_again_and_a_lying_server_fails_clearly() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("wrongrange");
    let size = 4u64 << 20;
    srv.set_script(
        "wr-once.bin",
        Script::new().on_nth(
            3,
            Faults {
                cr_shift: Some(4096),
                ..Faults::default()
            },
        ),
    );
    let url = srv.url("/file/wr-once.bin?size=4MiB&seed=8&rate=4MB");
    let pol = Policy {
        max_connections: 4,
        ..Policy::default()
    };
    let j: Arc<dyn Journal> = Arc::new(MemJournal::default());
    match run(&url, &dir, pol.clone(), j, None).await {
        Ok(Outcome::Completed(c)) => {
            assert_eq!(sha256_file(&c.path), content::sha256(size, 8, 0));
        }
        other => panic!("expected completion, got {other:?}"),
    }
    let url = srv.url("/file/wr-always.bin?size=4MiB&seed=9&cr_shift=4096");
    let j: Arc<dyn Journal> = Arc::new(MemJournal::default());
    let out = run(
        &url,
        &dir,
        Policy {
            max_attempts: 2,
            ..pol
        },
        j,
        None,
    )
    .await;
    let e = out.expect_err("a server that always lies can't finish");
    assert!(e.to_string().contains("wrong part of the file"), "{e}");
    assert!(!dir.join("wr-always.bin").exists());
    cleanup(&dir);
}

/// The file changes on the server mid-download, and the server sends only
/// Last-Modified, or a weak `ETag` (no strong `ETag` for If-Range). Every response is
/// checked against the file's validators, so old and new bytes are never mixed:
/// without consent the download stops with "the file has changed"; with it, the
/// download starts over and finishes as the new version (found by the fuzz test:
/// only a strong `ETag` used to be checked).
#[tokio::test(flavor = "multi_thread")]
async fn a_file_changed_mid_download_is_never_mixed_whatever_its_validators() {
    let srv = Arc::new(TestServer::start().await.unwrap());
    let size = 6u64 << 20;
    for (i, validators) in ["etag=none", "etag=weak"].into_iter().enumerate() {
        for consent in [false, true] {
            let dir = tmpdir(&format!("mix{i}{consent}"));
            let name = format!("mix{i}{consent}.bin");
            let url = srv.url(&format!(
                "/file/{name}?size=6MiB&seed={i}&agg_rate=3MB&{validators}"
            ));
            // Responses break every 1 MB, so connections keep asking for new
            // ranges after the change.
            srv.set_script(
                &name,
                Script::new().from(
                    1,
                    Faults {
                        drop_after: Some(1_000_000),
                        ..Faults::default()
                    },
                ),
            );
            let (s2, n2) = (srv.clone(), name.clone());
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(600)).await;
                s2.bump(&n2);
            });
            let pol = Policy {
                max_connections: 4,
                restart_if_changed: consent,
                ..Policy::default()
            };
            let out = run(&url, &dir, pol, Arc::new(MemJournal::default()), None).await;
            match (consent, out) {
                (false, Err(DownloadError::FileChanged(_))) => {
                    assert!(
                        !dir.join(&name).exists(),
                        "{validators}: a file was finished"
                    );
                }
                (true, Ok(Outcome::Completed(c))) => {
                    assert_eq!(
                        sha256_file(&c.path),
                        content::sha256(size, i as u64, 1),
                        "{validators}: not the new version"
                    );
                    assert_eq!(leftovers(&dir), [] as [std::string::String; 0]);
                }
                (_, other) => panic!("{validators}, consent {consent}: {other:?}"),
            }
            cleanup(&dir);
        }
    }
}

/// What a case does to the download.
#[derive(Debug, Default)]
struct Case {
    seed: u64,
    size: u64,
    query: String,
    /// The server sends a wrong Repr-Digest: finishing would mean accepting bad data.
    bad_digest: bool,
    /// Stops before the last run.
    stops: Vec<Duration>,
    /// The file changes on the server before this run (index into the runs).
    bump_before: Option<usize>,
    /// The file changes on the server during the last run, after this delay.
    bump_during: Option<Duration>,
}

#[expect(
    clippy::same_functions_in_if_condition,
    reason = "each chance() call draws a new random number"
)]
fn make_case(r: &mut Rng, seed: u64) -> Case {
    let size = r.pick(&[
        1,
        4095,
        4096,
        65_537,
        (1 << 20) - 1,
        1 << 20,
        (3 << 20) + 17,
        6 << 20,
    ]);
    let mut q = vec![format!("size={size}"), format!("seed={seed}")];
    q.push(format!("rate={}", r.pick(&["1500kB", "4MB", "12MB"])));
    if r.chance(25) {
        q.push(format!("latency_ms={}", r.pick(&[20, 150])));
    }
    if r.chance(15) {
        q.push("etag=weak&lm=0".into());
    } else if r.chance(10) {
        q.push("etag=none".into());
    }
    if r.chance(8) {
        q.push("no_range=1".into());
    } else if r.chance(8) {
        q.push("chunked=1".into());
    }
    if r.chance(8) {
        q.push("keepalive=0".into());
    }
    if r.chance(10) {
        q.push(format!("head_size={}", size / 2 + 1));
    }
    let bad_digest = r.chance(8);
    if bad_digest {
        q.push("digest=bad".into());
    } else if r.chance(15) {
        q.push("digest=1".into());
    }
    if r.chance(15) {
        q.push("max_conns=2&cap_status=503".into());
    }
    let runs = usize::try_from(r.below(4)).unwrap(); // stops before the final run
    let stops = (0..runs)
        .map(|_| Duration::from_millis(100 + r.below(1500)))
        .collect();
    let bump_before =
        (runs > 0 && r.chance(20)).then(|| 1 + usize::try_from(r.below(runs as u64)).unwrap());
    let bump_during = r
        .chance(10)
        .then(|| Duration::from_millis(50 + r.below(1000)));
    Case {
        seed,
        size,
        query: q.join("&"),
        bad_digest,
        stops,
        bump_before,
        bump_during,
    }
}

fn script(r: &mut Rng) -> Script {
    let mut s = Script::new();
    for _ in 0..r.below(4) {
        let f = match r.below(6) {
            0 => Faults {
                drop_after: Some(r.below(300_000)),
                ..Faults::default()
            },
            1 => Faults {
                stall_after: Some(r.below(200_000)),
                stall_ms: Some(3000),
                ..Faults::default()
            },
            2 => Faults {
                status: Some(r.pick(&[500, 502, 503])),
                ..Faults::default()
            },
            3 => Faults {
                // The server says one range and sends another.
                cr_shift: Some(r.pick(&[1, 4096, 65_536])),
                ..Faults::default()
            },
            4 => Faults {
                drop_after: Some(0),
                ..Faults::default()
            },
            _ => Faults {
                latency_ms: Some(400),
                ..Faults::default()
            },
        };
        s = if r.chance(50) {
            s.every(2 + r.below(5), f)
        } else {
            s.on_nth(1 + r.below(6), f)
        };
    }
    s
}

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::too_many_lines,
    reason = "one long scenario that reads top to bottom"
)]
async fn random_faults_never_complete_a_wrong_file() {
    let cases: u64 = std::env::var("RDM_FUZZ_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(12);
    let seed: u64 = std::env::var("RDM_FUZZ_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(1, |d| d.as_secs() ^ u64::from(d.subsec_nanos()))
        })
        | 1;
    eprintln!("fuzz: {cases} cases, RDM_FUZZ_SEED={seed}");
    let srv = Arc::new(TestServer::start().await.unwrap());
    let dir = tmpdir("cases");
    let mut r = Rng(seed);
    let (mut finished, mut refused, mut failed) = (0, 0, Vec::new());
    for n in 0..cases {
        let case = make_case(&mut r, n + 1);
        let name = format!("fz{n}.bin");
        let sc = script(&mut r);
        eprintln!("case {n}: {sc:?}");
        srv.set_script(&name, sc);
        let url = srv.url(&format!("/file/{name}?{}", case.query));
        let journal: Arc<dyn Journal> = Arc::new(MemJournal::default());
        let mut pol = policy(&mut r);
        let mut last = None;
        // Stopped runs: the user pauses and resumes.
        for (i, stop) in case.stops.iter().enumerate() {
            if case.bump_before == Some(i) {
                srv.bump(&name);
            }
            last = Some(run(&url, &dir, pol.clone(), journal.clone(), Some(*stop)).await);
            if matches!(last, Some(Ok(Outcome::Completed(_)))) {
                break;
            }
        }
        // The final run, with consent to start over if the file changed.
        if !matches!(last, Some(Ok(Outcome::Completed(_)))) {
            if case.bump_before == Some(case.stops.len()) {
                srv.bump(&name);
            }
            if let Some(d) = case.bump_during {
                let (srv, name) = (srv.clone(), name.clone());
                tokio::spawn(async move {
                    tokio::time::sleep(d).await;
                    srv.bump(&name);
                });
            }
            pol.restart_if_changed = true;
            last = Some(run(&url, &dir, pol.clone(), journal.clone(), None).await);
        }
        let versions = srv.version(&name);
        match last.unwrap() {
            Ok(Outcome::Completed(c)) => {
                assert!(
                    !case.bad_digest,
                    "case {n} {case:?}: finished although the digest was wrong"
                );
                let len = std::fs::metadata(&c.path).unwrap().len();
                assert_eq!(len, case.size, "case {n} {case:?}: wrong size");
                let got = sha256_file(&c.path);
                assert!(
                    (0..=versions).any(|v| content::sha256(case.size, case.seed, v) == got),
                    "case {n} {case:?}: the finished file matches no version of the file"
                );
                assert!(
                    leftovers(&dir).is_empty(),
                    "case {n}: temp files left: {:?}",
                    leftovers(&dir)
                );
                remove_tree_within(&c.path, &dir, "fz").unwrap();
                finished += 1;
            }
            Ok(Outcome::Paused { .. }) => panic!("case {n}: paused without a stop"),
            Err(e) if case.bad_digest => {
                assert!(
                    matches!(e, DownloadError::Integrity { .. }),
                    "case {n}: a wrong digest gave {e:?}"
                );
                refused += 1;
            }
            Err(e) => {
                let log: Vec<String> = srv
                    .stats(&name)
                    .log
                    .iter()
                    .map(|l| {
                        format!(
                            "    #{} {:?} if-range {:?} -> {} sent {:?} ({} bytes)",
                            l.n,
                            l.range,
                            l.if_range.is_some(),
                            l.status,
                            l.served,
                            l.bytes_sent
                        )
                    })
                    .collect();
                failed.push(format!("case {n} {case:?}: {e}\n{}", log.join("\n")));
            }
        }
        srv.forget(&name);
        // A failed case may keep its temp file for a later resume: clear it.
        for f in leftovers(&dir) {
            remove_tree_within(&dir.join(f), &dir, "fz").unwrap();
        }
    }
    eprintln!(
        "fuzz: {finished} finished byte-exact, {refused} refused a wrong digest, {} failed",
        failed.len()
    );
    // Every fault here is one a download should get through.
    assert!(
        failed.is_empty(),
        "downloads that gave up:\n{}",
        failed.join("\n")
    );
    cleanup(&dir);
}
