//! Cases that need more than one plain download: a slow disk,
//! many downloads at once, a destination the user can't write to. Loopback only
//! (testsrv); small files. nextest runs each test in its own process, so the
//! process-wide slow-disk knob can't leak into other tests.

use std::sync::Arc;
use std::time::Duration;

use ldm_core::journal::{Journal, MemJournal};
use ldm_testkit::TmpDir;
use ldm_testkit::download::{Fetch, Run};
use ldm_testkit::sha256_file;
use ldm_testsrv::{Faults, Script, TestServer, content};

fn tmpdir(tag: &str) -> TmpDir {
    TmpDir::new("ldm-sc-", tag)
}

fn assert_content(r: &Run, size: u64, seed: u64) {
    let c = r.completed();
    assert_eq!(c.bytes, size);
    assert_eq!(
        sha256_file(&c.path),
        content::sha256(size, seed, 0),
        "content mismatch"
    );
}

/// Slow disk (HDD, USB stick, NAS): writes block, so workers stop reading and TCP
/// pushes back on the server. Nothing piles up in memory: each connection holds one
/// buffer while it waits for the disk, so what was received but isn't on disk yet
/// stays a fixed amount (buffers + one commit's worth), not a share of the file.
#[tokio::test(flavor = "multi_thread")]
async fn slow_disk_pushes_back_without_piling_up() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("slowdisk");
    // 100 ms per 256 KiB write, at most 4 at once (io_gate): ~10-15 MB/s, far
    // below loopback, so the disk is the bottleneck for the whole 64 MiB.
    ldm_core::storage::slow_disk::set_write_delay(Duration::from_millis(100));
    let size = 64u64 << 20;
    let t = std::time::Instant::now();
    let r = Fetch::new(&srv.url("/file/hdd.bin?size=64MiB&seed=4"), &dir)
        .timeout(Duration::from_secs(90))
        .run()
        .await;
    let disk_rate = size as f64 / t.elapsed().as_secs_f64();
    ldm_core::storage::slow_disk::set_write_delay(Duration::ZERO);
    assert_content(&r, size, 4);
    assert!(r.view.attempt <= 1, "retried: attempt {}", r.view.attempt);
    // 8 connections x 256 KiB = 2 MiB of buffers, plus what the disk writes in
    // about a second before a commit makes it durable (interval + tick + fsync).
    // That depends on the disk's speed, never on the file's size.
    let bound = (2u64 << 20) + ldm_model::num::f64_to_u64(disk_rate);
    assert!(
        r.peak_ahead <= bound && r.peak_ahead < size / 3,
        "{} MiB received ahead of the disk (bound {} MiB, file {} MiB)",
        r.peak_ahead >> 20,
        bound >> 20,
        size >> 20
    );
    dir.remove();
}

/// A write that takes longer than the stall timeout (a USB stick flushing, a NAS
/// hiccup) is the disk being slow, not the connection: no retry, no failure.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_slower_than_the_stall_timeout_is_not_a_stall() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("slowwrite");
    // Each write takes 2.5 s; the stall timeout is 2 s.
    ldm_core::storage::slow_disk::set_write_delay(Duration::from_millis(2500));
    let r = Fetch::new(&srv.url("/file/usb.bin?size=1MiB&seed=5"), &dir)
        .timeout(Duration::from_secs(90))
        .run()
        .await;
    ldm_core::storage::slow_disk::set_write_delay(Duration::ZERO);
    assert_content(&r, 1 << 20, 5);
    assert!(r.view.attempt <= 1, "retried: attempt {}", r.view.attempt);
    dir.remove();
}

/// Many downloads at once, each with several connections and dropped responses:
/// the process-wide gates (writes, syncs, buffer budget) are shared without
/// deadlock or starvation, and every file is right.
#[tokio::test(flavor = "multi_thread")]
async fn many_downloads_at_once_all_finish_correctly() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("many");
    let journal: Arc<dyn Journal> = Arc::new(MemJournal::default());
    let mut set = tokio::task::JoinSet::new();
    for i in 0..8u64 {
        let name = format!("m{i}.bin");
        srv.set_script(
            &name,
            Script::new().every(
                4,
                Faults {
                    drop_after: Some(200_000),
                    ..Faults::default()
                },
            ),
        );
        let url = srv.url(&format!("/file/{name}?size=4MiB&seed={i}&rate=3MB"));
        let (dir, journal) = (dir.clone(), journal.clone());
        set.spawn(async move {
            (
                i,
                Fetch::new(&url, &dir)
                    .journal(journal)
                    .timeout(Duration::from_secs(90))
                    .run()
                    .await,
            )
        });
    }
    let mut done = 0;
    while let Some(res) = set.join_next().await {
        let (i, r) = res.unwrap();
        assert_content(&r, 4 << 20, i);
        done += 1;
    }
    assert_eq!(done, 8);
    dir.remove();
}

/// A folder the user can't write to: a clear error at once (no retries), no temp
/// file and no journal record left behind.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_folder_fails_at_once_with_a_clear_error() {
    use ldm_core::download::DownloadError;
    use std::os::unix::fs::PermissionsExt;
    use url::Url;
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("readonly");
    let ro = dir.join("ro");
    std::fs::create_dir(&ro).unwrap();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::File::create(ro.join("probe")).is_ok() {
        // Running as root: permissions don't apply, nothing to test.
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
        dir.remove();
        return;
    }
    let journal = Arc::new(MemJournal::default());
    // The folder itself, and a folder that would have to be created inside it.
    for dest in [ro.clone(), ro.join("sub")] {
        let t = std::time::Instant::now();
        let url = srv.url("/file/ro.bin?size=1MiB");
        let key = format!("{dest:?}|{}", Url::parse(&url).unwrap());
        let r = Fetch::new(&url, &dest)
            .journal(journal.clone())
            .timeout(Duration::from_secs(90))
            .run()
            .await;
        match &r.out {
            Err(DownloadError::NotWritable { dir }) => {
                assert!(dir.ends_with("ro") || dir.ends_with("sub"), "{dir}");
            }
            other => panic!("expected NotWritable, got {other:?}"),
        }
        assert!(t.elapsed() < Duration::from_secs(5), "it retried");
        assert!(
            r.out
                .as_ref()
                .unwrap_err()
                .to_string()
                .contains("choose another folder")
        );
        assert!(journal.load(&key).unwrap().is_none(), "record left behind");
    }
    assert_eq!(
        std::fs::read_dir(&ro).unwrap().count(),
        0,
        "file left behind"
    );
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
    dir.remove();
}
