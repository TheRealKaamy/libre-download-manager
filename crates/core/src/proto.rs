//! HTTP protocol helpers: Content-Range, Content-Disposition (RFC 6266/8187), entity
//! tags, digest headers (RFC 9530), and the download identity.

use http::{HeaderMap, HeaderValue, StatusCode, header};

/// Parsed `Content-Range: bytes a-b/total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentRange {
    /// Inclusive first byte, or `None` for `bytes */total`.
    pub range: Option<(u64, u64)>,
    /// `None` for `*`.
    pub total: Option<u64>,
}

/// Parse a `Content-Range` value; `None` when it is malformed.
pub fn parse_content_range(v: &str) -> Option<ContentRange> {
    let rest = v.trim().strip_prefix("bytes")?.trim_start();
    let (r, total) = rest.split_once('/')?;
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    let range = match r.trim() {
        "*" => None,
        r => {
            let (a, b) = r.split_once('-')?;
            let (a, b): (u64, u64) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
            if b < a || total.is_some_and(|t| b >= t) {
                return None;
            }
            Some((a, b))
        }
    };
    Some(ContentRange { range, total })
}

/// An entity tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ETag {
    /// A weak tag (`W/"..."`).
    pub weak: bool,
    /// Including the quotes, as sent.
    pub tag: String,
}

impl ETag {
    /// Parse an `ETag` header value.
    pub fn parse(v: &str) -> Option<Self> {
        let v = v.trim();
        let (weak, tag) = match v.strip_prefix("W/") {
            Some(t) => (true, t),
            None => (false, v),
        };
        if tag.len() < 2 || !tag.starts_with('"') || !tag.ends_with('"') {
            return None;
        }
        Some(Self {
            weak,
            tag: tag.to_string(),
        })
    }

    /// The header value form.
    pub fn header_value(&self) -> String {
        if self.weak {
            format!("W/{}", self.tag)
        } else {
            self.tag.clone()
        }
    }
}

/// Filename from `Content-Disposition`. `filename*` (RFC 8187) wins over `filename`.
pub fn content_disposition_filename(v: &str) -> Option<String> {
    let mut plain = None;
    let mut ext = None;
    for part in split_params(v).into_iter().skip(1) {
        let Some((k, val)) = part.split_once('=') else {
            continue;
        };
        let k = k.trim().to_ascii_lowercase();
        let val = val.trim();
        match k.as_str() {
            "filename*" => ext = decode_ext_value(val),
            "filename" => plain = Some(unquote(val)),
            _ => {}
        }
    }
    ext.or(plain).filter(|s| !s.is_empty())
}

/// Split on `;` outside quoted strings.
fn split_params(v: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut escape = false;
    for c in v.chars() {
        if escape {
            cur.push(c);
            escape = false;
            continue;
        }
        match c {
            '\\' if quoted => {
                cur.push(c);
                escape = true;
            }
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            ';' if !quoted => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

fn unquote(v: &str) -> String {
    let v = v.trim();
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        let inner = &v[1..v.len() - 1];
        let mut out = String::new();
        let mut esc = false;
        for c in inner.chars() {
            if esc {
                out.push(c);
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else {
                out.push(c);
            }
        }
        out
    } else {
        v.to_string()
    }
}

/// RFC 8187 `charset'lang'pct-encoded`. UTF-8 and ISO-8859-1 are supported.
fn decode_ext_value(v: &str) -> Option<String> {
    let mut it = v.splitn(3, '\'');
    let charset = it.next()?.to_ascii_lowercase();
    let _lang = it.next()?;
    let bytes = percent_decode_bytes(it.next()?);
    match charset.as_str() {
        "utf-8" => String::from_utf8(bytes).ok(),
        "iso-8859-1" => Some(bytes.iter().map(|&b| b as char).collect()),
        _ => None,
    }
}

/// Decode `%XX` escapes; a bad escape is kept as it is.
pub fn percent_decode_bytes(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let h = |c: u8| (c as char).to_digit(16).and_then(|d| u8::try_from(d).ok());
            if let (Some(x), Some(y)) = (h(b[i + 1]), h(b[i + 2])) {
                out.push(x * 16 + y);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// Supported digest algorithms. Servers' digest headers give SHA-256; checksums the
/// user pastes from a download page may also be MD5, SHA-1 or SHA-512.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigestAlgo {
    /// SHA-256.
    Sha256,
    /// SHA-512.
    Sha512,
    /// SHA-1.
    Sha1,
    /// MD5.
    Md5,
}

impl DigestAlgo {
    /// The name used in the journal and the API (RFC 9530 style).
    pub fn name(self) -> &'static str {
        match self {
            Self::Sha256 => "sha-256",
            Self::Sha512 => "sha-512",
            Self::Sha1 => "sha-1",
            Self::Md5 => "md5",
        }
    }

    /// Parse a [`DigestAlgo::name`], ignoring case.
    pub fn parse(s: &str) -> Option<Self> {
        [Self::Sha256, Self::Sha512, Self::Sha1, Self::Md5]
            .into_iter()
            .find(|a| a.name().eq_ignore_ascii_case(s))
    }

    /// Also the spellings tools print: `SHA256`, `sha256`, `SHA-256`, `SHA1`, `MD5`.
    pub fn parse_loose(s: &str) -> Option<Self> {
        let t: String = s
            .chars()
            .filter(|c| *c != '-')
            .collect::<String>()
            .to_ascii_lowercase();
        match t.as_str() {
            "sha256" => Some(Self::Sha256),
            "sha512" => Some(Self::Sha512),
            "sha1" | "sha" => Some(Self::Sha1),
            "md5" => Some(Self::Md5),
            _ => None,
        }
    }

    /// Digest length in bytes.
    pub fn bytes(self) -> usize {
        match self {
            Self::Sha256 => 32,
            Self::Sha512 => 64,
            Self::Sha1 => 20,
            Self::Md5 => 16,
        }
    }

    /// The algorithm of a digest of `bytes` length (each length is unique).
    pub fn for_len(bytes: usize) -> Option<Self> {
        [Self::Sha256, Self::Sha512, Self::Sha1, Self::Md5]
            .into_iter()
            .find(|a| a.bytes() == bytes)
    }
}

/// An incremental hasher for any [`DigestAlgo`].
/// (Boxed: the states are a few hundred bytes and travel inside engine results.)
#[derive(Clone)]
pub enum Hasher {
    /// SHA-256.
    Sha256(Box<sha2::Sha256>),
    /// SHA-512.
    Sha512(Box<sha2::Sha512>),
    /// SHA-1.
    Sha1(Box<sha1::Sha1>),
    /// MD5.
    Md5(Box<md5::Md5>),
}

impl Hasher {
    /// A new hasher for `algo`.
    pub fn new(algo: DigestAlgo) -> Self {
        use sha2::Digest;
        match algo {
            DigestAlgo::Sha256 => Self::Sha256(Box::new(sha2::Sha256::new())),
            DigestAlgo::Sha512 => Self::Sha512(Box::new(sha2::Sha512::new())),
            DigestAlgo::Sha1 => Self::Sha1(Box::new(sha1::Sha1::new())),
            DigestAlgo::Md5 => Self::Md5(Box::new(md5::Md5::new())),
        }
    }

    /// The algorithm.
    pub fn algo(&self) -> DigestAlgo {
        match self {
            Self::Sha256(_) => DigestAlgo::Sha256,
            Self::Sha512(_) => DigestAlgo::Sha512,
            Self::Sha1(_) => DigestAlgo::Sha1,
            Self::Md5(_) => DigestAlgo::Md5,
        }
    }

    /// Add bytes.
    pub fn update(&mut self, data: &[u8]) {
        use sha2::Digest;
        match self {
            Self::Sha256(h) => h.update(data),
            Self::Sha512(h) => h.update(data),
            Self::Sha1(h) => h.update(data),
            Self::Md5(h) => h.update(data),
        }
    }

    /// The digest of everything added.
    pub fn finalize(self) -> Vec<u8> {
        use sha2::Digest;
        match self {
            Self::Sha256(h) => (*h).finalize().to_vec(),
            Self::Sha512(h) => (*h).finalize().to_vec(),
            Self::Sha1(h) => (*h).finalize().to_vec(),
            Self::Md5(h) => (*h).finalize().to_vec(),
        }
    }
}

impl std::fmt::Debug for Hasher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Hasher({})", self.algo().name())
    }
}

/// A stored checksum, "algo:hex" (see [`DigestAlgo::name`]).
pub fn parse_stored_checksum(s: &str) -> Option<(DigestAlgo, Vec<u8>)> {
    let (a, hex) = s.split_once(':')?;
    let algo = DigestAlgo::parse(a)?;
    hex_decode(hex)
        .filter(|v| v.len() == algo.bytes())
        .map(|v| (algo, v))
}

/// The stored form of a checksum: "algo:hex".
pub fn stored_checksum(algo: DigestAlgo, value: &[u8]) -> String {
    format!("{}:{}", algo.name(), hex_encode(value))
}

/// A checksum pasted by the user: the first run of hex digits with the length of
/// a known digest (so `sha256sum` lines and "SHA-256: ..." labels work). Returns the
/// algorithm and the bytes.
pub fn parse_checksum(text: &str) -> Option<(DigestAlgo, Vec<u8>)> {
    text.split(|c: char| !c.is_ascii_hexdigit())
        .find_map(|run| {
            let algo = DigestAlgo::for_len(run.len() / 2).filter(|_| run.len() % 2 == 0)?;
            Some((algo, hex_decode(run)?))
        })
}

/// An expected digest and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedDigest {
    /// The algorithm.
    pub algo: DigestAlgo,
    /// The digest bytes.
    pub value: Vec<u8>,
    /// Where it came from.
    pub origin: DigestOrigin,
}

/// Where an expected checksum came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigestOrigin {
    /// The user typed or pasted it.
    User,
    /// `Repr-Digest` (RFC 9530): the whole file.
    ReprDigest,
    /// `Content-Digest` (RFC 9530) on a full response.
    ContentDigest,
    /// `Digest` (RFC 3230, older; distro mirrors send it when asked).
    Digest,
    /// `x-goog-hash` (Google Cloud Storage).
    GoogHash,
    /// `Content-MD5` (RFC 1864) on a full response.
    ContentMd5,
    /// A checksum file next to the download (`name.sha256`, `SHA256SUMS`).
    Sidecar,
}

impl DigestOrigin {
    /// Came from the server (in any form), not from the user.
    pub fn is_server(self) -> bool {
        self != Self::User
    }
}

/// The strongest of several `(algorithm, bytes)` candidates (SHA-512, then
/// SHA-256, SHA-1, MD5), keeping only values of the right length.
fn strongest(c: impl IntoIterator<Item = (DigestAlgo, Vec<u8>)>) -> Option<(DigestAlgo, Vec<u8>)> {
    let rank = |a: DigestAlgo| match a {
        DigestAlgo::Sha512 => 4,
        DigestAlgo::Sha256 => 3,
        DigestAlgo::Sha1 => 2,
        DigestAlgo::Md5 => 1,
    };
    c.into_iter()
        .filter(|(a, v)| v.len() == a.bytes())
        .max_by_key(|(a, _)| rank(*a))
}

/// `Repr-Digest` / `Content-Digest` (RFC 9530 structured dictionary):
/// `sha-256=:BASE64:, sha-512=:...:`. Only the secure algorithms (SHA-256,
/// SHA-512) are used, the strongest one present.
pub fn parse_digest_field(v: &str) -> Option<(DigestAlgo, Vec<u8>)> {
    strongest(v.split(',').filter_map(|member| {
        let (k, val) = member.trim().split_once('=')?;
        let algo = match k.trim().to_ascii_lowercase().as_str() {
            "sha-256" => DigestAlgo::Sha256,
            "sha-512" => DigestAlgo::Sha512,
            _ => return None,
        };
        let val = val.trim().strip_prefix(':')?.strip_suffix(':')?;
        Some((algo, base64_decode(val)?))
    }))
}

/// `Digest` (RFC 3230): `SHA-256=BASE64, MD5=BASE64` (algorithm names in any case;
/// `SHA` is SHA-1).
pub fn parse_legacy_digest(v: &str) -> Option<(DigestAlgo, Vec<u8>)> {
    strongest(v.split(',').filter_map(|member| {
        let (k, val) = member.trim().split_once('=')?;
        let algo = match k.trim().to_ascii_uppercase().as_str() {
            "SHA-512" => DigestAlgo::Sha512,
            "SHA-256" => DigestAlgo::Sha256,
            "SHA" => DigestAlgo::Sha1,
            "MD5" => DigestAlgo::Md5,
            _ => return None,
        };
        Some((algo, base64_decode(val.trim())?))
    }))
}

/// `x-goog-hash: crc32c=BASE64,md5=BASE64` (one header or several): the MD5.
pub fn parse_goog_hash<'a>(
    values: impl IntoIterator<Item = &'a str>,
) -> Option<(DigestAlgo, Vec<u8>)> {
    strongest(
        values
            .into_iter()
            .flat_map(|v| v.split(','))
            .filter_map(|member| {
                let (k, val) = member.trim().split_once('=')?;
                k.trim()
                    .eq_ignore_ascii_case("md5")
                    .then(|| Some((DigestAlgo::Md5, base64_decode(val.trim())?)))?
            }),
    )
}

/// The checksum the server sends for the whole file, from any of the header forms
/// servers use, the most trustworthy first: `Repr-Digest`, `Digest`, `x-goog-hash`;
/// and when the response is the whole file (`full`), `Content-Digest` and
/// `Content-MD5` (they describe the response body only).
pub fn server_digest(h: &HeaderMap, full: bool) -> Option<ExpectedDigest> {
    let one = |n: &str| h.get(n).and_then(|v| v.to_str().ok());
    let found = one("repr-digest")
        .and_then(parse_digest_field)
        .map(|d| (d, DigestOrigin::ReprDigest))
        .or_else(|| {
            one("digest")
                .and_then(parse_legacy_digest)
                .map(|d| (d, DigestOrigin::Digest))
        })
        .or_else(|| {
            parse_goog_hash(
                h.get_all("x-goog-hash")
                    .iter()
                    .filter_map(|v| v.to_str().ok()),
            )
            .map(|d| (d, DigestOrigin::GoogHash))
        })
        .or_else(|| {
            full.then(|| one("content-digest").and_then(parse_digest_field))
                .flatten()
                .map(|d| (d, DigestOrigin::ContentDigest))
        })
        .or_else(|| {
            full.then(|| {
                one("content-md5")
                    .and_then(base64_decode)
                    .map(|v| (DigestAlgo::Md5, v))
                    .filter(|(a, v)| v.len() == a.bytes())
            })
            .flatten()
            .map(|d| (d, DigestOrigin::ContentMd5))
        })?;
    let ((algo, value), origin) = found;
    Some(ExpectedDigest {
        algo,
        value,
        origin,
    })
}

/// Ask the server to include a checksum (RFC 9530 `Want-Repr-Digest`, RFC 3230
/// `Want-Digest`); servers that don't know these headers ignore them.
pub fn want_digest_headers(h: &mut HeaderMap) {
    h.insert(
        header::HeaderName::from_static("want-repr-digest"),
        HeaderValue::from_static("sha-512=9, sha-256=10"),
    );
    h.insert(
        header::HeaderName::from_static("want-digest"),
        HeaderValue::from_static("sha-512;q=0.9, sha-256;q=1, md5;q=0.1"),
    );
}

/// The checksum for `name` in the text of a checksum file. Understands GNU
/// (`HEX  name`, `HEX *name`), BSD (`SHA256 (name) = HEX`), Windows PowerShell
/// `Get-FileHash` tables (`SHA256  HEX  C:\\dir\\name`), CRLF line ends, a UTF-8
/// BOM, upper-case hex and `/` or `\\` paths; names match exactly, else ignoring
/// case (Windows servers do). A lone `HEX` counts only when `single` (a file named
/// after the download, such as `name.sha256`).
pub fn find_in_checksum_file(
    text: &str,
    name: &str,
    single: bool,
) -> Option<(DigestAlgo, Vec<u8>)> {
    let algo_of = |hex: &str| {
        DigestAlgo::for_len(hex.len() / 2)
            .filter(|_| hex.len().is_multiple_of(2) && hex.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    let base = |p: &str| p.rsplit(['/', '\\']).next().unwrap_or(p).trim().to_string();
    let text = text.trim_start_matches('\u{feff}');
    // (algorithm, hex, name as written); `None` name = a lone checksum.
    let mut entries: Vec<(DigestAlgo, String, Option<String>)> = Vec::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        // BSD: ALGO (name) = HEX
        if let Some((left, hex)) = line.rsplit_once(" = ")
            && let Some(n) = left.split_once(" (").and_then(|(_, r)| r.strip_suffix(')'))
        {
            if let Some(a) = algo_of(hex.trim()) {
                entries.push((a, hex.trim().to_string(), Some(base(n))));
            }
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        // PowerShell: ALGO HEX PATH (the path may hold spaces)
        if words.len() >= 3
            && DigestAlgo::parse_loose(words[0]).is_some()
            && let Some(a) = algo_of(words[1])
        {
            let path = line
                .split_once(words[1])
                .map_or("", |(_, rest)| rest.trim());
            entries.push((a, words[1].to_string(), Some(base(path))));
            continue;
        }
        // GNU: HEX  name / HEX *name / HEX
        let Some(&hex) = words.first() else { continue };
        let Some(a) = algo_of(hex) else { continue };
        let rest = line[hex.len()..].trim().trim_start_matches('*');
        entries.push((a, hex.to_string(), (!rest.is_empty()).then(|| base(rest))));
    }
    let pick = |e: &(DigestAlgo, String, Option<String>)| hex_decode(&e.1).map(|v| (e.0, v));
    entries
        .iter()
        .find(|e| e.2.as_deref() == Some(name))
        .or_else(|| {
            entries
                .iter()
                .find(|e| e.2.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(name)))
        })
        .or_else(|| {
            single
                .then(|| entries.iter().find(|e| e.2.is_none()))
                .flatten()
        })
        .and_then(pick)
}

/// Standard base64 with padding (for `Authorization: Basic`).
pub fn base64_encode(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in input.chunks(3) {
        let b = [
            c[0],
            c.get(1).copied().unwrap_or(0),
            c.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Decode base64, standard or URL-safe (whitespace is skipped); `None` on a
/// bad character.
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            // Only the low byte is left above the remaining bits.
            let [byte, ..] = (acc >> bits).to_le_bytes();
            out.push(byte);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Decode hex; `None` when it isn't hex or has an odd length.
pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Lower-case hex.
pub fn hex_encode(b: &[u8]) -> String {
    use std::fmt::Write;
    b.iter()
        .fold(String::with_capacity(b.len() * 2), |mut s, x| {
            let _ = write!(s, "{x:02x}");
            s
        })
}

/// What makes "the same file": its size and the server's validators (`ETag`,
/// Last-Modified).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Identity {
    /// The size, when the server says.
    pub total: Option<u64>,
    /// The `ETag`.
    pub etag: Option<ETag>,
    /// The `Last-Modified` value.
    pub last_modified: Option<String>,
    /// The `Content-Type` value.
    pub content_type: Option<String>,
    /// The `Content-Encoding` value (not `identity`).
    pub content_encoding: Option<String>,
    /// The file name from `Content-Disposition`.
    pub cd_filename: Option<String>,
}

impl Identity {
    /// Identity from a response (status decides how `total` is read).
    pub fn from_response(status: StatusCode, h: &HeaderMap) -> Self {
        let get =
            |n: header::HeaderName| h.get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
        let total = if status == StatusCode::PARTIAL_CONTENT
            || status == StatusCode::RANGE_NOT_SATISFIABLE
        {
            get(header::CONTENT_RANGE)
                .and_then(|v| parse_content_range(&v))
                .and_then(|c| c.total)
        } else if get(header::TRANSFER_ENCODING).is_some_and(|t| t.contains("chunked")) {
            None
        } else {
            get(header::CONTENT_LENGTH).and_then(|v| v.trim().parse().ok())
        };
        Self {
            total,
            etag: get(header::ETAG).and_then(|v| ETag::parse(&v)),
            last_modified: get(header::LAST_MODIFIED),
            content_type: get(header::CONTENT_TYPE),
            content_encoding: get(header::CONTENT_ENCODING)
                .filter(|e| !e.trim().eq_ignore_ascii_case("identity")),
            cd_filename: get(header::CONTENT_DISPOSITION)
                .and_then(|v| content_disposition_filename(&v)),
        }
    }

    /// The `ETag` if it is strong.
    pub fn strong_etag(&self) -> Option<&ETag> {
        self.etag.as_ref().filter(|e| !e.weak)
    }

    /// Value for `If-Range` (strong `ETag` only; dates are weak validators in practice).
    pub fn if_range(&self) -> Option<String> {
        self.strong_etag().map(ETag::header_value)
    }

    /// Compare a later response's identity against the recorded one.
    pub fn compare(&self, now: &Identity, ignore_mtime: bool) -> IdentityDiff {
        if self.total != now.total {
            return IdentityDiff::SizeChanged;
        }
        let etag_changed = match (&self.etag, &now.etag) {
            (Some(a), Some(b)) => a.tag != b.tag || a.weak != b.weak,
            _ => false,
        };
        let lm_changed = match (&self.last_modified, &now.last_modified) {
            (Some(a), Some(b)) => a != b,
            _ => false,
        };
        let weaker = (self.strong_etag().is_some() && now.strong_etag().is_none())
            || (self.last_modified.is_some() && now.last_modified.is_none());
        if etag_changed || (lm_changed && !ignore_mtime) {
            IdentityDiff::ValidatorChanged
        } else if lm_changed || weaker || self.strong_etag().is_none() {
            IdentityDiff::NeedsSample
        } else {
            IdentityDiff::Same
        }
    }
}

/// Result of comparing identities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityDiff {
    /// Same size and strong validators match.
    Same,
    /// Same size, but validators are weak/absent/ignored: verify an overlap sample.
    NeedsSample,
    /// Same size, `ETag` (or LM without the ignore setting) changed.
    ValidatorChanged,
    /// The size changed.
    SizeChanged,
}

/// Windows reserved device names (COM1 to COM9 and LPT1 to LPT9 are checked
/// separately).
const RESERVED: &[&str] = &["CON", "PRN", "AUX", "NUL"];

/// Make a server-provided name safe for every supported OS.
pub fn sanitize_filename(name: &str) -> String {
    // Keep only the last path component; servers may send "../../x" or "C:\\x".
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut s: String = base
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            // Bidi overrides/isolates can disguise extensions ("exe.txt" shown reversed).
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' => '_',
            c => c,
        })
        .collect();
    // Windows: no trailing dots or spaces.
    while s.ends_with('.') || s.ends_with(' ') {
        s.pop();
    }
    let s = s.trim_start().to_string();
    let mut s = if s.is_empty() || s == "." || s == ".." {
        "download".to_string()
    } else {
        s
    };
    // Windows reserved device names, with or without an extension.
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    let is_reserved = RESERVED.contains(&stem.as_str())
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
    if is_reserved {
        s.insert(0, '_');
    }
    truncate_name(&s, 240)
}

/// Truncate to at most `max` bytes (and at most `max` UTF-16 units), keeping the extension.
fn truncate_name(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let (stem, ext) = match s.rfind('.') {
        Some(i) if i > 0 && s.len() - i <= 16 => (&s[..i], &s[i..]),
        _ => (s, ""),
    };
    let mut out = String::new();
    for c in stem.chars() {
        if out.len() + c.len_utf8() + ext.len() > max {
            break;
        }
        out.push(c);
    }
    out.push_str(ext);
    out
}

/// Fallback name from a URL path: last non-empty segment, percent-decoded.
pub fn filename_from_url(url: &url::Url) -> Option<String> {
    let seg = url.path_segments()?.rev().find(|s| !s.is_empty())?;
    String::from_utf8(percent_decode_bytes(seg))
        .ok()
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {

    fn b64(v: &[u8]) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for c in v.chunks(3) {
            let n = (u32::from(c[0]) << 16)
                | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
                | u32::from(*c.get(2).unwrap_or(&0));
            for k in 0..4 {
                if k <= c.len() {
                    out.push(A[((n >> (18 - 6 * k)) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    #[test]
    fn server_checksums_in_every_header_form() {
        let s256 = [7u8; 32];
        let s512 = [9u8; 64];
        let md5 = [3u8; 16];
        let mut h = HeaderMap::new();
        // RFC 9530: the strongest secure one; md5 is ignored there.
        h.insert(
            "repr-digest",
            format!(
                "md5=:{}:, sha-256=:{}:, sha-512=:{}:",
                b64(&md5),
                b64(&s256),
                b64(&s512)
            )
            .parse()
            .unwrap(),
        );
        let d = server_digest(&h, false).unwrap();
        assert_eq!(
            (d.algo, d.origin),
            (DigestAlgo::Sha512, DigestOrigin::ReprDigest)
        );
        assert_eq!(d.value, s512);
        // RFC 3230 Digest, any case.
        let mut h = HeaderMap::new();
        h.insert(
            "digest",
            format!("md5={}, sha-256={}", b64(&md5), b64(&s256))
                .parse()
                .unwrap(),
        );
        let d = server_digest(&h, false).unwrap();
        assert_eq!(
            (d.algo, d.origin),
            (DigestAlgo::Sha256, DigestOrigin::Digest)
        );
        // Google Cloud Storage: two headers, the MD5.
        let mut h = HeaderMap::new();
        h.append("x-goog-hash", "crc32c=n03x6A==".parse().unwrap());
        h.append("x-goog-hash", format!("md5={}", b64(&md5)).parse().unwrap());
        let d = server_digest(&h, false).unwrap();
        assert_eq!(
            (d.algo, d.origin, d.value),
            (DigestAlgo::Md5, DigestOrigin::GoogHash, md5.to_vec())
        );
        // Body checksums count only for a full response.
        let mut h = HeaderMap::new();
        h.insert("content-md5", b64(&md5).parse().unwrap());
        assert!(server_digest(&h, false).is_none());
        assert_eq!(
            server_digest(&h, true).unwrap().origin,
            DigestOrigin::ContentMd5
        );
        // A value of the wrong length is not a checksum.
        let mut h = HeaderMap::new();
        h.insert("digest", format!("SHA-256={}", b64(&md5)).parse().unwrap());
        assert!(server_digest(&h, true).is_none());
    }

    #[test]
    fn checksum_files_from_linux_bsd_and_windows_tools() {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let want = |hex: &str| Some((DigestAlgo::Sha256, hex_decode(hex).unwrap()));
        // GNU sha256sum, binary-mode star, matched by name.
        let gnu = format!("{a}  other.iso\n{b} *x.iso\n");
        assert_eq!(find_in_checksum_file(&gnu, "x.iso", false), want(&b));
        assert_eq!(find_in_checksum_file(&gnu, "none.iso", false), None);
        // BSD / macOS shasum --tag.
        let bsd = format!("SHA256 (other.iso) = {a}\nSHA256 (x.iso) = {b}\n");
        assert_eq!(find_in_checksum_file(&bsd, "x.iso", false), want(&b));
        // Windows: BOM, CRLF, upper case, backslash paths, case-insensitive names.
        let win = format!(
            "\u{feff}{} *dist\\other.iso\r\n{} *dist\\X.ISO\r\n",
            a.to_uppercase(),
            b.to_uppercase()
        );
        assert_eq!(find_in_checksum_file(&win, "x.iso", false), want(&b));
        // PowerShell Get-FileHash table, a path with spaces.
        let ps = format!(
            "\r\nAlgorithm       Hash  Path\r\n---------       ----  ----\r\n\
             SHA256          {}  C:\\Users\\me\\My Downloads\\x.iso\r\n",
            b.to_uppercase()
        );
        assert_eq!(find_in_checksum_file(&ps, "x.iso", false), want(&b));
        // A lone checksum counts only in a file named after the download.
        let lone = format!("{b}\n");
        assert_eq!(find_in_checksum_file(&lone, "x.iso", true), want(&b));
        assert_eq!(find_in_checksum_file(&lone, "x.iso", false), None);
        // MD5 and SHA-512 by length.
        let m = "c".repeat(32);
        assert_eq!(
            find_in_checksum_file(&format!("{m}  x.iso"), "x.iso", false).map(|x| x.0),
            Some(DigestAlgo::Md5)
        );
    }

    use super::*;

    #[test]
    fn pasted_checksums_are_found_and_their_algorithm_known() {
        let sha256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let (a, v) = parse_checksum(&format!("{sha256}  empty.iso")).unwrap();
        assert_eq!((a, v.len()), (DigestAlgo::Sha256, 32));
        assert_eq!(hex_encode(&v), sha256);
        let (a, _) = parse_checksum("MD5: D41D8CD98F00B204E9800998ECF8427E").unwrap();
        assert_eq!(a, DigestAlgo::Md5);
        let (a, _) = parse_checksum("sha1 da39a3ee5e6b4b0d3255bfef95601890afd80709").unwrap();
        assert_eq!(a, DigestAlgo::Sha1);
        // Too short for any digest.
        assert_eq!(parse_checksum("deadbeef"), None);
        assert_eq!(parse_checksum("not a checksum"), None);
        for a in [
            DigestAlgo::Sha256,
            DigestAlgo::Sha512,
            DigestAlgo::Sha1,
            DigestAlgo::Md5,
        ] {
            assert_eq!(DigestAlgo::parse(a.name()), Some(a));
            let mut h = Hasher::new(a);
            h.update(b"");
            assert_eq!(h.finalize().len(), a.bytes());
        }
        let mut h = Hasher::new(DigestAlgo::Md5);
        h.update(b"");
        assert_eq!(
            hex_encode(&h.finalize()),
            "d41d8cd98f00b204e9800998ecf8427e"
        );
    }

    #[test]
    fn content_range() {
        assert_eq!(
            parse_content_range("bytes 0-99/1000"),
            Some(ContentRange {
                range: Some((0, 99)),
                total: Some(1000)
            })
        );
        assert_eq!(parse_content_range("bytes 0-99/*").unwrap().total, None);
        assert_eq!(parse_content_range("bytes */1000").unwrap().range, None);
        assert_eq!(parse_content_range("bytes 5-1/10"), None);
        assert_eq!(parse_content_range("bytes 0-10/10"), None);
        assert_eq!(parse_content_range("items 0-1/2"), None);
    }

    #[test]
    fn disposition() {
        assert_eq!(
            content_disposition_filename("attachment; filename=\"a b.zip\"").as_deref(),
            Some("a b.zip")
        );
        assert_eq!(
            content_disposition_filename(
                "attachment; filename=\"x.bin\"; filename*=UTF-8''%E2%82%AC%20rates.txt"
            )
            .as_deref(),
            Some("€ rates.txt")
        );
        assert_eq!(
            content_disposition_filename("attachment; filename=plain.txt").as_deref(),
            Some("plain.txt")
        );
        assert_eq!(
            content_disposition_filename("attachment; filename=\"semi;colon.txt\"").as_deref(),
            Some("semi;colon.txt")
        );
        assert_eq!(content_disposition_filename("inline").as_deref(), None);
        assert_eq!(
            content_disposition_filename("attachment; filename*=iso-8859-1'en'%A3%20rates")
                .as_deref(),
            Some("£ rates")
        );
    }

    #[test]
    fn sanitize() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("..\\..\\boot.ini"), "boot.ini");
        assert_eq!(sanitize_filename("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_filename("com1"), "_com1");
        assert_eq!(sanitize_filename("COM10.txt"), "COM10.txt");
        assert_eq!(sanitize_filename("a:b*c?.txt"), "a_b_c_.txt");
        assert_eq!(sanitize_filename("name. . "), "name");
        assert_eq!(sanitize_filename(".."), "download");
        assert_eq!(sanitize_filename(""), "download");
        assert_eq!(sanitize_filename("evil\u{202E}gpj.exe"), "evil_gpj.exe");
        let long = format!("{}.tar.gz", "x".repeat(400));
        let t = sanitize_filename(&long);
        let ext = std::path::Path::new(&t).extension();
        assert!(t.len() <= 240 && ext == Some("gz".as_ref()), "{t}");
    }

    #[test]
    fn etags_and_identity() {
        let e = ETag::parse("W/\"abc\"").unwrap();
        assert!(e.weak);
        assert_eq!(e.header_value(), "W/\"abc\"");
        assert!(ETag::parse("abc").is_none());

        let base = Identity {
            total: Some(10),
            etag: ETag::parse("\"a\""),
            last_modified: Some("x".into()),
            ..Identity::default()
        };
        assert_eq!(base.compare(&base, false), IdentityDiff::Same);
        let other_etag = Identity {
            etag: ETag::parse("\"b\""),
            ..base.clone()
        };
        assert_eq!(
            base.compare(&other_etag, false),
            IdentityDiff::ValidatorChanged
        );
        let other_lm = Identity {
            last_modified: Some("y".into()),
            ..base.clone()
        };
        assert_eq!(
            base.compare(&other_lm, false),
            IdentityDiff::ValidatorChanged
        );
        assert_eq!(base.compare(&other_lm, true), IdentityDiff::NeedsSample);
        let no_etag = Identity {
            etag: None,
            ..base.clone()
        };
        assert_eq!(base.compare(&no_etag, false), IdentityDiff::NeedsSample);
        let bigger = Identity {
            total: Some(11),
            ..base.clone()
        };
        assert_eq!(base.compare(&bigger, false), IdentityDiff::SizeChanged);
    }

    #[test]
    fn digests_and_codecs() {
        assert_eq!(base64_decode("Zm9vYmFy").unwrap(), b"foobar");
        assert_eq!(base64_decode("Zg==").unwrap(), b"f");
        for s in [&b""[..], b"f", b"fo", b"foo", b"user:p\xffss"] {
            assert_eq!(base64_decode(&base64_encode(s)).unwrap(), s);
        }
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        let d = [7u8; 32];
        let b64 = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";
        assert_eq!(
            // A SHA-512 of the wrong length is skipped; the SHA-256 is used.
            parse_digest_field(&format!("sha-512=:AA==:, sha-256=:{b64}:")),
            Some((DigestAlgo::Sha256, d.to_vec()))
        );
        assert_eq!(hex_decode(&hex_encode(&d)), Some(d.to_vec()));
        assert_eq!(hex_decode("zz"), None);
    }

    #[test]
    fn url_names() {
        let u = url::Url::parse("https://h/a/b%20c.iso?x=1").unwrap();
        assert_eq!(filename_from_url(&u).as_deref(), Some("b c.iso"));
        let u = url::Url::parse("https://h/dir/").unwrap();
        assert_eq!(filename_from_url(&u).as_deref(), Some("dir"));
    }
}
