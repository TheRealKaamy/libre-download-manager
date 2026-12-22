//! Shared helpers for LDM's tests, so each test file doesn't build its own.
//!
//! Only test code uses this crate (as a dev-dependency), so plain `unwrap` and
//! `panic` are fine here: a failed helper is a failed test.

pub mod download;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use ldm_core::storage::remove_tree_within;
use sha2::{Digest, Sha256};

/// A test's own folder. It is removed when the value is dropped, also when the
/// test fails (a panic unwinds through `Drop`), so test runs never leave files
/// behind. Removal goes through the guarded delete, so it can only ever remove
/// a folder whose name starts with the prefix, inside the root.
pub struct TmpDir {
    path: PathBuf,
    root: PathBuf,
    prefix: &'static str,
}

impl TmpDir {
    /// A new, empty folder `<temp>/<prefix><tag>-<pid>-<n>`. The prefix names
    /// the test file (like "ldm-dl-") so `just clean-tmp` can find leftovers.
    pub fn new(prefix: &'static str, tag: &str) -> Self {
        Self::new_in(std::env::temp_dir(), prefix, tag)
    }

    /// Like [`TmpDir::new`], under `root` instead of the temp folder.
    pub fn new_in(root: PathBuf, prefix: &'static str, tag: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        assert!(prefix.starts_with("ldm-"), "test folders start with ldm-");
        let n = N.fetch_add(1, Ordering::Relaxed);
        let path = root.join(format!("{prefix}{tag}-{}-{n}", std::process::id()));
        remove_tree_within(&path, &root, prefix).unwrap();
        std::fs::create_dir_all(&path).unwrap();
        Self { path, root, prefix }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Remove the folder now and fail the test if that doesn't work. Dropping
    /// also removes it, but quietly.
    pub fn remove(&self) {
        remove_tree_within(&self.path, &self.root, self.prefix).unwrap();
    }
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

impl AsRef<Path> for TmpDir {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = remove_tree_within(&self.path, &self.root, self.prefix);
    }
}

/// How long [`within`] waits. Long enough for a slow CI machine, short enough
/// that a hang fails the test instead of the whole run.
pub const PATIENCE: Duration = Duration::from_secs(30);

/// Run `f`, failing the test if it takes longer than [`PATIENCE`].
pub async fn within<T>(f: impl Future<Output = T>) -> T {
    tokio::time::timeout(PATIENCE, f).await.expect("timed out")
}

/// SHA-256 of a file's bytes.
pub fn sha256_file(p: &Path) -> [u8; 32] {
    Sha256::digest(std::fs::read(p).unwrap()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_new_and_go_away() {
        let a = TmpDir::new("ldm-kit-", "a");
        let b = TmpDir::new("ldm-kit-", "a");
        assert_ne!(a.path(), b.path());
        std::fs::write(a.join("x"), b"x").unwrap();
        let p = a.path().to_path_buf();
        drop(a);
        assert!(!p.exists());
        b.remove();
        assert!(!b.path().exists());
    }
}
