//! The part file, finalization and safe deletes.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use rdm_model::num;

/// Process-wide limits on concurrent blocking disk operations, so many connections
/// and downloads can't flood the disk and make the computer hang. Writes beyond the
/// limit wait, which slows the sockets down too.
pub mod io_gate {
    use std::sync::OnceLock;
    use tokio::sync::{Semaphore, SemaphorePermit};

    /// Concurrent positional writes across the whole process.
    pub const MAX_WRITES: usize = 4;
    /// Concurrent fsyncs across the whole process.
    pub const MAX_SYNCS: usize = 1;
    /// Concurrent bulk reads (verification) across the whole process.
    pub const MAX_READS: usize = 1;
    /// Process-wide memory for write buffers, in MiB. When it's exhausted, new
    /// connections get small buffers instead of more memory.
    pub const BUFFER_BUDGET_MIB: u32 = 256;
    /// Buffer size used when the budget is exhausted; also the unit the budget is
    /// counted in, so any configured size from here up is honoured as asked.
    pub const MIN_BUFFER: usize = 64 << 10;
    /// Budget units ([`MIN_BUFFER`] each).
    const BUFFER_UNITS: u32 = BUFFER_BUDGET_MIB * 16;
    const _: () = assert!(MIN_BUFFER * 16 == 1 << 20, "16 units make 1 MiB");

    fn writes() -> &'static Semaphore {
        static S: OnceLock<Semaphore> = OnceLock::new();
        S.get_or_init(|| Semaphore::new(MAX_WRITES))
    }

    fn syncs() -> &'static Semaphore {
        static S: OnceLock<Semaphore> = OnceLock::new();
        S.get_or_init(|| Semaphore::new(MAX_SYNCS))
    }

    fn reads() -> &'static Semaphore {
        static S: OnceLock<Semaphore> = OnceLock::new();
        S.get_or_init(|| Semaphore::new(MAX_READS))
    }

    fn buffers() -> &'static Semaphore {
        static S: OnceLock<Semaphore> = OnceLock::new();
        S.get_or_init(|| Semaphore::new(BUFFER_UNITS as usize))
    }

    /// Write-buffer memory reserved from the budget right now, in bytes
    /// (diagnostics; buffers handed out without a reservation are not counted).
    pub fn buffered_bytes() -> u64 {
        let free = buffers().available_permits() as u64;
        u64::from(BUFFER_UNITS).saturating_sub(free) * MIN_BUFFER as u64
    }

    /// Reserve buffer memory: `want` bytes (at least [`MIN_BUFFER`]); if the budget
    /// is tight, the largest halving of that which still fits; or [`MIN_BUFFER`]
    /// without a reservation when it's exhausted. Returns the buffer size to use;
    /// keep the permit alive as long as the buffer.
    pub fn buffer(want: usize) -> (Option<SemaphorePermit<'static>>, usize) {
        let mut size = want.max(MIN_BUFFER);
        while size >= MIN_BUFFER {
            // Reserve whole units (rounded up), hand out exactly `size`.
            if let Ok(units) = u32::try_from(size.div_ceil(MIN_BUFFER))
                && let Ok(p) = buffers().try_acquire_many(units)
            {
                return (Some(p), size);
            }
            size /= 2;
        }
        (None, MIN_BUFFER)
    }

    /// Wait for the bulk-read slot.
    pub async fn read() -> Option<SemaphorePermit<'static>> {
        reads().acquire().await.ok()
    }

    /// Wait for a write slot. The semaphores are never closed, so this can't fail.
    pub async fn write() -> Option<SemaphorePermit<'static>> {
        writes().acquire().await.ok()
    }

    /// Wait for the sync slot.
    pub async fn sync() -> Option<SemaphorePermit<'static>> {
        syncs().acquire().await.ok()
    }
}

/// Free space that must remain after the file is fully written. Filling a volume to
/// the last megabytes destabilizes the whole system, so we refuse earlier.
pub const SPACE_MARGIN: u64 = 512 << 20;

#[cfg(windows)]
mod win_sparse;

/// Suffix of in-progress files next to the destination.
pub const PART_SUFFIX: &str = ".rdm-part";
/// Suffix of the temporary copy used for cross-volume finalization.
pub const TMP_SUFFIX: &str = ".rdm-tmp";

// ---------------------------------------------------------------------------
// Guarded deletion. Every delete in this codebase goes through one of these two
// functions. They refuse rather than guess.

fn refuse(path: &Path, why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("refusing to delete {}: {why}", path.display()),
    )
}

/// Delete a file the engine created: a regular file (not a symlink or directory)
/// named `*.rdm-part` or `*.rdm-tmp`. Anything else is refused.
pub fn remove_owned_file(path: &Path) -> io::Result<()> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !(name.ends_with(PART_SUFFIX) || name.ends_with(TMP_SUFFIX)) {
        return Err(refuse(path, "not an rdm temporary file"));
    }
    let md = std::fs::symlink_metadata(path)?;
    if !md.file_type().is_file() {
        return Err(refuse(path, "not a regular file"));
    }
    std::fs::remove_file(path)
}

/// Delete a directory tree for tests and tooling, only if (after resolving symlinks)
/// it lies strictly inside `root`, its own name starts with `prefix`, and it is not
/// itself a symlink. Missing paths are fine.
pub fn remove_tree_within(path: &Path, root: &Path, prefix: &str) -> io::Result<()> {
    let md = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if md.file_type().is_symlink() {
        return Err(refuse(path, "is a symlink"));
    }
    if prefix.is_empty() {
        return Err(refuse(path, "empty name prefix"));
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !name.starts_with(prefix) {
        return Err(refuse(
            path,
            &format!("name does not start with {prefix:?}"),
        ));
    }
    let canon = std::fs::canonicalize(path)?;
    let root = std::fs::canonicalize(root)?;
    if canon == root || !canon.starts_with(&root) || canon.parent().is_none() {
        return Err(refuse(
            path,
            &format!("not strictly inside {}", root.display()),
        ));
    }
    if md.is_dir() {
        std::fs::remove_dir_all(&canon)
    } else {
        std::fs::remove_file(&canon)
    }
}

/// Test knob (feature `test-hooks`, for slow disk tests): every positional
/// write of a part file takes this much longer, like an HDD, USB stick or NAS.
#[cfg(feature = "test-hooks")]
pub mod slow_disk {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    static WRITE_DELAY_US: AtomicU64 = AtomicU64::new(0);

    /// Set the extra time per write (zero: off). Process-wide.
    pub fn set_write_delay(d: Duration) {
        WRITE_DELAY_US.store(
            u64::try_from(d.as_micros()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }

    pub(crate) fn wait() {
        let us = WRITE_DELAY_US.load(Ordering::Relaxed);
        if us > 0 {
            std::thread::sleep(Duration::from_micros(us));
        }
    }
}

/// A preallocated file written with positional writes.
#[derive(Debug)]
pub struct PartFile {
    file: File,
    path: PathBuf,
}

impl PartFile {
    /// Create a new part file of `len` bytes (sparse), make it durable together with
    /// its directory entry, after checking free space.
    pub fn create(path: &Path, len: Option<u64>) -> io::Result<Self> {
        let dir = parent_dir(path);
        if let Some(len) = len {
            check_space(&dir, len)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)?;
        #[cfg(windows)]
        if let Err(e) = win_sparse::set_sparse(&file) {
            // FAT/exFAT and some shares can't: a normal file still works.
            tracing::debug!(path = %path.display(), %e, "sparse file not available");
        }
        if let Some(len) = len {
            file.set_len(len)?;
        }
        file.sync_all()?;
        sync_dir(&dir)?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
        })
    }

    /// Open an existing part file for resume. A file that is too short (a crash
    /// can't cause it, since the file gets its full size before the journal points
    /// at it, but another program may have cut it) is extended. The journal never
    /// claims bytes that a hole would hide.
    pub fn open(path: &Path, len: Option<u64>) -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        if let Some(len) = len
            && file.metadata()?.len() != len
        {
            file.set_len(len)?;
            file.sync_all()?;
        }
        Ok(Self {
            file,
            path: path.to_path_buf(),
        })
    }

    /// The file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The file's length on disk.
    pub fn len(&self) -> io::Result<u64> {
        Ok(self.file.metadata()?.len())
    }

    /// The file is empty.
    pub fn is_empty(&self) -> io::Result<bool> {
        Ok(self.len()? == 0)
    }

    /// Positional write of all of `buf` at `off`.
    pub fn write_at(&self, off: u64, buf: &[u8]) -> io::Result<()> {
        #[cfg(feature = "test-hooks")]
        slow_disk::wait();
        write_all_at(&self.file, off, buf)
    }

    /// Positional read filling `buf` from `off`.
    pub fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        read_exact_at(&self.file, off, buf)
    }

    /// Make all completed writes durable.
    pub fn sync_data(&self) -> io::Result<()> {
        full_sync(&self.file)
    }

    /// Feed bytes `[from, to)` into `h`. Pacing is adaptive, never a fixed MB/s cap:
    /// reads served quickly (page cache, fast SSDs) run at full speed; when a chunk
    /// read is slow (the disk is the bottleneck), we sleep as long as it took, leaving
    /// the disk about half idle for other programs.
    pub fn hash_range(&self, h: &mut crate::proto::Hasher, from: u64, to: u64) -> io::Result<()> {
        const CHUNK: usize = 4 << 20;
        const SLOW_READ: std::time::Duration = std::time::Duration::from_millis(15);
        let mut buf = vec![0u8; CHUNK];
        let mut off = from;
        while off < to {
            let n = num::u64_to_usize(to - off).min(CHUNK);
            let t = std::time::Instant::now();
            self.read_at(off, &mut buf[..n])?;
            let took = t.elapsed();
            h.update(&buf[..n]);
            off += n as u64;
            if took > SLOW_READ {
                std::thread::sleep(took.min(std::time::Duration::from_millis(200)));
            }
        }
        Ok(())
    }
}

fn parent_dir(p: &Path) -> PathBuf {
    match p.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// Hash a whole file (a finished download), paced like [`PartFile::hash_range`].
/// Callers hold an `io_gate::read` permit.
pub fn hash_file(path: &Path, h: &mut crate::proto::Hasher) -> io::Result<()> {
    use std::io::Read;
    const CHUNK: usize = 4 << 20;
    const SLOW_READ: std::time::Duration = std::time::Duration::from_millis(15);
    let mut f = std::fs::File::open(path)?;
    let mut buf = vec![0u8; CHUNK];
    loop {
        let t = std::time::Instant::now();
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        let took = t.elapsed();
        h.update(&buf[..n]);
        if took > SLOW_READ {
            std::thread::sleep(took.min(std::time::Duration::from_millis(200)));
        }
    }
}

/// Free bytes on the volume that holds `dir`; a folder that doesn't exist yet is
/// measured at its nearest existing parent. `None` when it can't be read.
pub fn free_space(dir: &Path) -> Option<u64> {
    let mut d = Some(dir);
    while let Some(p) = d {
        if p.is_dir() {
            return fs4::available_space(p).ok();
        }
        d = p.parent();
    }
    None
}

/// Refuse early when the volume can't hold the file.
pub fn check_space(dir: &Path, len: u64) -> io::Result<()> {
    if let Ok(avail) = fs4::available_space(dir)
        && avail < len.saturating_add(SPACE_MARGIN)
    {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            format!(
                "not enough free space in {}: need {} bytes, have {avail}",
                dir.display(),
                len
            ),
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn write_all_at(f: &File, off: u64, buf: &[u8]) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(f, buf, off)
}

#[cfg(windows)]
fn write_all_at(f: &File, mut off: u64, mut buf: &[u8]) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_write(buf, off)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn read_exact_at(f: &File, off: u64, buf: &mut [u8]) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(f, buf, off)
}

#[cfg(windows)]
fn read_exact_at(f: &File, mut off: u64, mut buf: &mut [u8]) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_read(buf, off)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        off += n as u64;
    }
    Ok(())
}

/// `sync_data`. On Apple platforms std implements it as `fcntl(F_FULLFSYNC)`
/// (library/std/src/sys/fs/unix.rs, checked for Rust 1.99), so the drive cache is
/// flushed too. Check again when the toolchain changes.
fn full_sync(f: &File) -> io::Result<()> {
    f.sync_data()
}

/// Make a directory entry durable (Unix). Windows has no directory fsync; NTFS
/// metadata is journaled.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

/// Pick a destination path that doesn't exist yet: `name`, `name (1).ext` and so on.
#[expect(
    clippy::maybe_infinite_iter,
    reason = "a folder holds a finite number of files, so a free name always turns up"
)]
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (1..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

/// Part path for a destination: `<dest>.rdm-part`, numbered if taken.
#[expect(
    clippy::maybe_infinite_iter,
    reason = "a folder holds a finite number of files, so a free name always turns up"
)]
pub fn part_path_for(dest: &Path) -> PathBuf {
    let base = dest.as_os_str().to_string_lossy().into_owned();
    let first = PathBuf::from(format!("{base}{PART_SUFFIX}"));
    if !first.exists() {
        return first;
    }
    (1..)
        .map(|n| PathBuf::from(format!("{base}.{n}{PART_SUFFIX}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

/// Move the finished part file to `dest` without replacing an existing file
/// Returns the final path, which differs from `dest` when
/// `dest` appeared meanwhile and `overwrite` is false (numbered name).
pub fn finalize(part: &Path, dest: &Path, overwrite: bool) -> io::Result<PathBuf> {
    let dir = parent_dir(dest);
    let mut target = dest.to_path_buf();
    if overwrite {
        // Overwrite replaces regular files only, never a directory or symlink.
        if let Ok(md) = std::fs::symlink_metadata(&target)
            && !md.file_type().is_file()
        {
            return Err(refuse(&target, "overwrite target is not a regular file"));
        }
        std::fs::rename(part, &target)?;
    } else {
        loop {
            match rename_noreplace(part, &target) {
                Ok(()) => break,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let name = target
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    target = unique_path(&dir, &name);
                }
                Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                    copy_across(part, &target)?;
                    break;
                }
                Err(e) => return Err(e),
            }
        }
    }
    sync_dir(&dir)?;
    Ok(target)
}

/// Rename that fails with `AlreadyExists` instead of replacing. A hard link is
/// atomic and never replaces; filesystems without hard links fall back to an
/// existence check (small race window, documented).
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    match std::fs::hard_link(from, to) {
        Ok(()) => remove_owned_file(from),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => Err(e),
        Err(_) => {
            if to.exists() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(from, to)
        }
    }
}

/// Cross-volume: copy to a temp name in the destination dir, sync, rename, delete.
fn copy_across(part: &Path, dest: &Path) -> io::Result<()> {
    let tmp = PathBuf::from(format!("{}{TMP_SUFFIX}", dest.display()));
    std::fs::copy(part, &tmp)?;
    File::open(&tmp)?.sync_all()?;
    rename_noreplace(&tmp, dest)?;
    remove_owned_file(part)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rdm-storage-{tag}-{}", std::process::id()));
        remove_tree_within(&d, &std::env::temp_dir(), "rdm-storage-").unwrap();
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn cleanup(d: &Path) {
        remove_tree_within(d, &std::env::temp_dir(), "rdm-storage-").unwrap();
    }

    #[test]
    fn hashing_in_parts_equals_whole() {
        let d = tmpdir("h");
        let pp = d.join("h.rdm-part");
        let p = PartFile::create(&pp, Some(10 << 20)).unwrap();
        let data: Vec<u8> = (0..10u32 << 20).map(|i| (i % 251) as u8).collect();
        p.write_at(0, &data).unwrap();
        let mut a = crate::proto::Hasher::new(crate::proto::DigestAlgo::Sha256);
        p.hash_range(&mut a, 0, 3_000_001).unwrap();
        p.hash_range(&mut a, 3_000_001, 10 << 20).unwrap();
        let whole: [u8; 32] = Sha256::digest(&data).into();
        assert_eq!(a.finalize(), whole);
        cleanup(&d);
    }

    #[test]
    fn buffer_budget_degrades_gracefully() {
        // A size below 1 MiB is honoured as asked (and reserves only what it needs).
        let (small, got) = io_gate::buffer(256 << 10);
        assert!(small.is_some());
        assert_eq!(got, 256 << 10);
        assert_eq!(io_gate::buffer(0).1, io_gate::MIN_BUFFER);
        drop(small);
        // Grab most of the budget, then ask for more: we get less, never an error.
        let (held, got) = io_gate::buffer((io_gate::BUFFER_BUDGET_MIB as usize - 1) << 20);
        assert!(held.is_some() && got >= 1 << 20);
        // Other tests may hold buffers too: at least ours is counted.
        assert!(io_gate::buffered_bytes() >= got as u64);
        let mut extra = Vec::new();
        for _ in 0..8 {
            extra.push(io_gate::buffer(4 << 20));
        }
        assert!(
            extra
                .iter()
                .any(|(p, n)| p.is_none() && *n == io_gate::MIN_BUFFER)
        );
    }

    #[test]
    fn guards_refuse_unsafe_deletes() {
        let d = tmpdir("g");
        let keep = d.join("important.txt");
        std::fs::write(&keep, b"x").unwrap();
        assert!(remove_owned_file(&keep).is_err(), "non-rdm file");
        let dir_part = d.join("dir.rdm-part");
        std::fs::create_dir(&dir_part).unwrap();
        assert!(remove_owned_file(&dir_part).is_err(), "directory");
        #[cfg(unix)]
        {
            let link = d.join("link.rdm-part");
            std::os::unix::fs::symlink(&keep, &link).unwrap();
            assert!(remove_owned_file(&link).is_err(), "symlink");
            let link_dir = d.join("rdm-storage-link");
            std::os::unix::fs::symlink(&d, &link_dir).unwrap();
            assert!(
                remove_tree_within(&link_dir, &d, "rdm-").is_err(),
                "symlinked dir"
            );
        }
        // Outside the root, the root itself, or the wrong prefix: refused.
        assert!(remove_tree_within(&d, &d, "rdm-").is_err());
        assert!(remove_tree_within(&d, &d.join("sub"), "rdm-").is_err());
        assert!(remove_tree_within(&d, &std::env::temp_dir(), "other-").is_err());
        assert!(remove_tree_within(&d, &std::env::temp_dir(), "").is_err());
        // Overwrite never replaces a directory.
        let pp = d.join("o.rdm-part");
        std::fs::write(&pp, b"new").unwrap();
        std::fs::create_dir(d.join("o")).unwrap();
        assert!(finalize(&pp, &d.join("o"), true).is_err());
        assert!(keep.exists() && dir_part.exists() && pp.exists());
        let real = d.join("real.rdm-part");
        std::fs::write(&real, b"x").unwrap();
        remove_owned_file(&real).unwrap();
        assert!(!real.exists());
        cleanup(&d);
    }

    #[test]
    fn create_write_read_finalize() {
        let d = tmpdir("a");
        let dest = d.join("f.bin");
        let pp = part_path_for(&dest);
        assert!(pp.to_string_lossy().ends_with("f.bin.rdm-part"));
        let p = PartFile::create(&pp, Some(10)).unwrap();
        p.write_at(5, b"world").unwrap();
        p.write_at(0, b"hello").unwrap();
        p.sync_data().unwrap();
        let mut b = [0u8; 10];
        p.read_at(0, &mut b).unwrap();
        assert_eq!(&b, b"helloworld");
        drop(p);
        std::fs::write(&dest, b"existing").unwrap();
        let out = finalize(&pp, &dest, false).unwrap();
        assert_eq!(out, d.join("f (1).bin"));
        assert_eq!(std::fs::read(&out).unwrap(), b"helloworld");
        assert_eq!(std::fs::read(&dest).unwrap(), b"existing");
        assert!(!pp.exists());
        cleanup(&d);
    }

    #[test]
    fn create_refuses_existing_and_impossible_sizes() {
        let d = tmpdir("b");
        let pp = d.join("x.rdm-part");
        PartFile::create(&pp, Some(1)).unwrap();
        assert!(PartFile::create(&pp, Some(1)).is_err());
        let e = PartFile::create(&d.join("huge.rdm-part"), Some(u64::MAX / 2)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::StorageFull);
        cleanup(&d);
    }
}
