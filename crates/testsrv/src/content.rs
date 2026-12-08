//! Deterministic synthetic content.
//!
//! Byte `i` of a resource is a pure function of `(seed, version, i)`, so any range can
//! be produced in O(len) with no storage, and tests can compute the expected digest
//! independently of the server.

use rdm_model::num;
use sha2::{Digest, Sha256};

const GOLDEN: u64 = 0x9E37_79B9_7F4A_7C15;

fn splitmix64(mut z: u64) -> u64 {
    z = z.wrapping_add(GOLDEN);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Seed actually used for generation. Version 0 leaves the seed unchanged.
pub fn effective_seed(seed: u64, version: u64) -> u64 {
    seed ^ version.wrapping_mul(0xD6E8_FEB8_6659_FD93)
}

/// Fill `buf` with the resource bytes starting at `offset`.
pub fn fill(seed: u64, version: u64, offset: u64, buf: &mut [u8]) {
    let s = effective_seed(seed, version);
    let mut pos = offset;
    let mut i = 0usize;
    while i < buf.len() {
        let word = splitmix64(s ^ (pos / 8).wrapping_mul(GOLDEN)).to_le_bytes();
        let o = (pos % 8) as usize;
        let n = (8 - o).min(buf.len() - i);
        buf[i..i + n].copy_from_slice(&word[o..o + n]);
        i += n;
        pos += n as u64;
    }
}

/// Bytes `[offset, offset + len)` as a vector.
pub fn bytes(seed: u64, version: u64, offset: u64, len: usize) -> Vec<u8> {
    let mut v = vec![0u8; len];
    fill(seed, version, offset, &mut v);
    v
}

/// SHA-256 of the whole resource.
pub fn sha256(size: u64, seed: u64, version: u64) -> [u8; 32] {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut off = 0u64;
    while off < size {
        let n = num::u64_to_usize(size - off).min(buf.len());
        fill(seed, version, off, &mut buf[..n]);
        h.update(&buf[..n]);
        off += n as u64;
    }
    h.finalize().into()
}

/// Lower-case hex encoding.
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// Standard base64 (with padding), used for `Repr-Digest`.
pub fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// A digest of the synthetic content: `sha-256`, `sha-512` or `md5`.
pub fn digest_of(algo: &str, size: u64, seed: u64, version: u64) -> Vec<u8> {
    fn run<D: sha2::Digest>(size: u64, seed: u64, version: u64) -> Vec<u8> {
        let mut h = D::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut off = 0u64;
        while off < size {
            let n = num::u64_to_usize(size - off).min(buf.len());
            fill(seed, version, off, &mut buf[..n]);
            h.update(&buf[..n]);
            off += n as u64;
        }
        h.finalize().to_vec()
    }
    match algo {
        "sha-512" => run::<sha2::Sha512>(size, seed, version),
        "md5" => run::<md5::Md5>(size, seed, version),
        _ => run::<sha2::Sha256>(size, seed, version),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_is_offset_consistent() {
        let whole = bytes(7, 0, 0, 4096);
        for off in [0usize, 1, 7, 8, 9, 1000, 4095] {
            for len in [0usize, 1, 3, 8, 17, 100] {
                let end = (off + len).min(4096);
                let part = bytes(7, 0, off as u64, end - off);
                assert_eq!(part, &whole[off..end], "off={off} len={len}");
            }
        }
    }

    #[test]
    fn version_and_seed_change_content() {
        assert_ne!(bytes(1, 0, 0, 64), bytes(2, 0, 0, 64));
        assert_ne!(bytes(1, 0, 0, 64), bytes(1, 1, 0, 64));
    }

    #[test]
    fn sha256_matches_manual() {
        let data = bytes(3, 2, 0, 3_000_000);
        let manual: [u8; 32] = Sha256::digest(&data).into();
        assert_eq!(sha256(3_000_000, 3, 2), manual);
    }

    #[test]
    fn base64_known_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }
}
