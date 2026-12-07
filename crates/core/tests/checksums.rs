//! Checksums the server offers: every header form servers use, and
//! checksum files next to the download (only when switched on). Loopback only.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rdm_core::download::{self, DownloadError, DownloadRequest, DownloadView, Outcome, Policy};
use rdm_core::journal::MemJournal;
use rdm_core::proto::DigestOrigin;
use rdm_core::storage::remove_tree_within;
use rdm_testsrv::{TestServer, content};
use tokio::sync::watch;
use url::Url;

fn tmpdir(tag: &str) -> TmpDir {
    let d = std::env::temp_dir().join(format!("rdm-ck-{tag}-{}", std::process::id()));
    remove_tree_within(&d, &std::env::temp_dir(), "rdm-ck-").unwrap();
    std::fs::create_dir_all(&d).unwrap();
    TmpDir {
        path: d,
        root: std::env::temp_dir(),
        prefix: "rdm-ck-",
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
    remove_tree_within(d, &std::env::temp_dir(), "rdm-ck-").unwrap();
}

async fn get(url: &str, dir: &Path, pol: Policy) -> Result<Outcome, DownloadError> {
    let url = Url::parse(url).unwrap();
    let req = DownloadRequest {
        key: format!("{dir:?}|{url}"),
        url,
        dest_dir: dir.to_path_buf(),
        file_name: None,
        headers: vec![],
        expected_digest: None,
    };
    let (ptx, _prx) = watch::channel(DownloadView::default());
    let (_stx, srx) = watch::channel(false);
    tokio::time::timeout(
        Duration::from_secs(60),
        download::run(req, pol, Arc::new(MemJournal::default()), ptx, srx),
    )
    .await
    .expect("download hung")
}

fn origin(o: &Result<Outcome, DownloadError>) -> Option<DigestOrigin> {
    match o {
        Ok(Outcome::Completed(c)) => c.digest.as_ref().map(|d| d.origin),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_header_form_is_checked_and_a_wrong_one_refused() {
    let srv = TestServer::start().await.unwrap();
    // (digest_as, extra params, origin). Content-Digest and Content-MD5 describe a
    // response body, so they count only when the server sends the whole file.
    let forms = [
        ("repr", "", DigestOrigin::ReprDigest),
        ("repr512", "", DigestOrigin::ReprDigest),
        ("legacy", "", DigestOrigin::Digest),
        // Sent only because rdm asks for it (Want-Digest).
        ("want", "", DigestOrigin::Digest),
        ("goog", "", DigestOrigin::GoogHash),
        ("content", "&no_range=1", DigestOrigin::ContentDigest),
        ("md5", "&no_range=1", DigestOrigin::ContentMd5),
    ];
    for (i, (form, extra, want)) in forms.into_iter().enumerate() {
        let dir = tmpdir(&format!("hdr{i}"));
        let size = 3u64 << 20;
        let good = srv.url(&format!(
            "/file/g{i}.bin?size=3MiB&seed={i}&digest=1&digest_as={form}{extra}"
        ));
        let out = get(&good, &dir, Policy::default()).await;
        assert_eq!(origin(&out), Some(want), "{form}: {out:?}");
        match &out {
            Ok(Outcome::Completed(c)) => {
                assert!(c.verified, "{form}");
                let data = std::fs::read(&c.path).unwrap();
                use sha2::Digest;
                let got: [u8; 32] = sha2::Sha256::digest(&data).into();
                assert_eq!(got, content::sha256(size, i as u64, 0));
            }
            other => panic!("{form}: {other:?}"),
        }
        let bad = srv.url(&format!(
            "/file/b{i}.bin?size=3MiB&seed={i}&digest=bad&digest_as={form}{extra}"
        ));
        let out = get(&bad, &dir, Policy::default()).await;
        assert!(
            matches!(out, Err(DownloadError::Integrity { .. })),
            "{form}: a wrong checksum gave {out:?}"
        );
        assert!(!dir.join(format!("b{i}.bin")).exists(), "{form}");
        cleanup(&dir);
    }
    // Body checksums on a range response are not used (they'd describe a part).
    let dir = tmpdir("hdr-range");
    let out = get(
        &srv.url("/file/r.bin?size=1MiB&digest=bad&digest_as=content"),
        &dir,
        Policy::default(),
    )
    .await;
    assert!(
        matches!(&out, Ok(Outcome::Completed(c)) if c.digest.is_none()),
        "{out:?}"
    );
    cleanup(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn checksum_files_are_used_only_when_switched_on() {
    let srv = TestServer::start().await.unwrap();
    let size = 2u64 << 20;
    // (sums, style): own = x.iso.sha256 next to the file, folder = SHA256SUMS.
    let cases = [
        ("own", "gnu"),
        ("own", "lone"),
        ("folder", "gnu"),
        ("folder", "bsd"),
        ("folder", "ps"),
        ("folder", "win"),
    ];
    for (i, (sums, style)) in cases.into_iter().enumerate() {
        let dir = tmpdir(&format!("side{i}"));
        let name = format!("s{i}.iso");
        let url = srv.url(&format!(
            "/file/{name}?size=2MiB&seed={i}&sums={sums}&sums_style={style}&sums_name={name}"
        ));
        // Off (the default): no checksum, and not one request for a checksum file.
        for f in ["SHA256SUMS", "SHA512SUMS"] {
            srv.forget(&format!("sums:{f}"));
        }
        let out = get(&url, &dir, Policy::default()).await;
        assert!(
            matches!(&out, Ok(Outcome::Completed(c)) if c.digest.is_none()),
            "{out:?}"
        );
        for f in [
            format!("{name}.sha256"),
            format!("{name}.sha512"),
            format!("{name}.md5"),
            "SHA256SUMS".into(),
            "SHA512SUMS".into(),
        ] {
            assert_eq!(srv.stats(&format!("sums:{f}")).requests, 0, "asked for {f}");
        }
        remove_tree_within(&dir.join(&name), &dir, "s").unwrap();
        // On: found and checked.
        let pol = Policy {
            checksum_files: true,
            ..Policy::default()
        };
        let out = get(&url, &dir, pol).await;
        assert_eq!(
            origin(&out),
            Some(DigestOrigin::Sidecar),
            "{sums}/{style}: {out:?}"
        );
        assert!(matches!(&out, Ok(Outcome::Completed(c)) if c.verified && c.bytes == size));
        cleanup(&dir);
    }
    // On, but the site has no checksum file: the download still works.
    let dir = tmpdir("side-none");
    let out = get(
        &srv.url("/file/plain.iso?size=1MiB"),
        &dir,
        Policy {
            checksum_files: true,
            ..Policy::default()
        },
    )
    .await;
    assert!(
        matches!(&out, Ok(Outcome::Completed(c)) if c.digest.is_none()),
        "{out:?}"
    );
    cleanup(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_probe_reports_the_servers_checksum() {
    let srv = TestServer::start().await.unwrap();
    let url = Url::parse(&srv.url("/file/p.iso?size=1MiB&seed=5&digest=1&digest_as=goog")).unwrap();
    let p = download::probe(&url, &[], &Policy::default())
        .await
        .unwrap();
    let d = p.digest.expect("a checksum");
    assert_eq!(d.origin, DigestOrigin::GoogHash);
    assert_eq!(d.value, content::digest_of("md5", 1 << 20, 5, 0));
    let url = Url::parse(&srv.url("/file/q.iso?size=1MiB&seed=6&sums=own")).unwrap();
    let p = download::probe(
        &url,
        &[],
        &Policy {
            checksum_files: true,
            ..Policy::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(p.digest.map(|d| d.origin), Some(DigestOrigin::Sidecar));
}
