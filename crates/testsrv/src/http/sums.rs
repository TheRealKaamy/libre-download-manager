//! Checksum files next to a resource (`name.sha256`, `SHA256SUMS` and so on).

use bytes::Bytes;
use http::{Response, StatusCode, header};

use crate::content;
use crate::faults::Faults;
use crate::state::State;

use super::{RespBody, full, internal, text};

/// A checksum file for a resource (`name.sha256`, `SHA256SUMS` and so on), when `name` is
/// one: the text if the resource's `sums` asks for it, else 404.
pub(super) fn checksum_file(st: &State, name: &str, f: &Faults) -> Option<Response<RespBody>> {
    let (algo, base, own) = if let Some(b) = name.strip_suffix(".sha256") {
        ("sha-256", b, true)
    } else if let Some(b) = name.strip_suffix(".sha512") {
        ("sha-512", b, true)
    } else if let Some(b) = name.strip_suffix(".md5") {
        ("md5", b, true)
    } else if name == "SHA256SUMS" {
        ("sha-256", "", false)
    } else if name == "SHA512SUMS" {
        ("sha-512", "", false)
    } else {
        return None;
    };
    // Counted under "sums:<name>", so tests can see that nobody asked.
    st.lock()
        .keys
        .entry(format!("sums:{name}"))
        .or_default()
        .requests += 1;
    let wanted = match f.sums.as_deref() {
        Some("both") => true,
        Some("own") => own,
        Some("folder") => !own,
        _ => false,
    };
    if !wanted {
        return Some(text(StatusCode::NOT_FOUND, "no such checksum file"));
    }
    let listed = if own {
        base.to_string()
    } else {
        f.sums_name
            .clone()
            .or_else(|| f.id.clone())
            .unwrap_or_else(|| "download.bin".into())
    };
    let key = f.id.clone().unwrap_or_else(|| listed.clone());
    let (size, seed) = (f.size.unwrap_or(1 << 20), f.seed.unwrap_or(0));
    let hex = content::hex(&content::digest_of(algo, size, seed, st.version(&key)));
    // Another file's line first, so a reader must match by name.
    let decoy = content::hex(&content::digest_of(algo, 1000, seed + 1, 0));
    let tag = match algo {
        "sha-512" => "SHA512",
        "md5" => "MD5",
        _ => "SHA256",
    };
    let body = match f.sums_style.as_deref().unwrap_or("gnu") {
        "bsd" => format!("{tag} (other.bin) = {decoy}\n{tag} ({listed}) = {hex}\n"),
        "lone" => format!("{hex}\n"),
        "ps" => format!(
            "\u{feff}\r\nAlgorithm       Hash        Path\r\n---------       ----        ----\r\n\
             {tag}          {}  C:\\Users\\me\\Downloads\\other.bin\r\n\
             {tag}          {}  C:\\Users\\me\\My Downloads\\{listed}\r\n",
            decoy.to_uppercase(),
            hex.to_uppercase()
        ),
        "win" => format!(
            "\u{feff}{} *dist\\other.bin\r\n{} *dist\\{listed}\r\n",
            decoy.to_uppercase(),
            hex.to_uppercase()
        ),
        _ => format!("{decoy}  other.bin\n{hex}  {listed}\n"),
    };
    let body = if own && f.sums_style.as_deref() == Some("lone") {
        format!("{hex}\n")
    } else {
        body
    };
    Some(
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .header(header::CONTENT_LENGTH, body.len())
            .body(full(Bytes::from(body)))
            .unwrap_or_else(|_| internal()),
    )
}
