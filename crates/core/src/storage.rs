//! The part file, finalization and safe deletes.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// Free-space margin required beyond the file size.
pub const SPACE_MARGIN: u64 = 64 << 20;

/// Suffix of in-progress files next to the destination.
pub const PART_SUFFIX: &str = ".rdm-part";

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

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn len(&self) -> io::Result<u64> {
        Ok(self.file.metadata()?.len())
    }

    pub fn is_empty(&self) -> io::Result<bool> {
        Ok(self.len()? == 0)
    }

    /// Positional write of all of `buf` at `off`.
    pub fn write_at(&self, off: u64, buf: &[u8]) -> io::Result<()> {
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

    /// SHA-256 of the first `len` bytes.
    pub fn sha256(&self, len: u64) -> io::Result<[u8; 32]> {
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut off = 0;
        while off < len {
            let n = ((len - off) as usize).min(buf.len());
            self.read_at(off, &mut buf[..n])?;
            h.update(&buf[..n]);
            off += n as u64;
        }
        Ok(h.finalize().into())
    }
}

fn parent_dir(p: &Path) -> PathBuf {
    match p.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    }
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
        Ok(()) => std::fs::remove_file(from),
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
    let tmp = PathBuf::from(format!("{}.rdm-tmp", dest.display()));
    std::fs::copy(part, &tmp)?;
    File::open(&tmp)?.sync_all()?;
    rename_noreplace(&tmp, dest)?;
    std::fs::remove_file(part)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rdm-storage-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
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
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn create_refuses_existing_and_impossible_sizes() {
        let d = tmpdir("b");
        let pp = d.join("x.rdm-part");
        PartFile::create(&pp, Some(1)).unwrap();
        assert!(PartFile::create(&pp, Some(1)).is_err());
        let e = PartFile::create(&d.join("huge.rdm-part"), Some(u64::MAX / 2)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::StorageFull);
        let _ = std::fs::remove_dir_all(&d);
    }
}
