//! Fault parameters (query string or JSON) and per-request scripts.

use serde::{Deserialize, Serialize};

/// How the `ETag` header is produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EtagMode {
    Strong,
    Weak,
    None,
}

/// Whether to send a `Repr-Digest` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DigestMode {
    /// Correct `sha-256` digest of the representation.
    #[serde(alias = "1", alias = "true")]
    Good,
    /// A syntactically valid but wrong digest.
    Bad,
}

trait ParseParam: Sized {
    fn parse_param(s: &str) -> Result<Self, String>;
}

/// Integers accept binary (`KiB`/`K`, `MiB`/`M`, `GiB`/`G`) and decimal (`kB`, `MB`,
/// `GB`) suffixes, so URLs like `?size=64MiB` read naturally.
impl ParseParam for u64 {
    fn parse_param(s: &str) -> Result<Self, String> {
        let s = s.trim();
        let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
        let (num, suffix) = s.split_at(split);
        let n: u64 = num.parse().map_err(|_| format!("not a number: {s:?}"))?;
        let mult: u64 = match suffix {
            "" => 1,
            "K" | "k" | "KiB" => 1 << 10,
            "M" | "MiB" => 1 << 20,
            "G" | "GiB" => 1 << 30,
            "kB" | "KB" => 1_000,
            "MB" => 1_000_000,
            "GB" => 1_000_000_000,
            other => return Err(format!("unknown suffix {other:?}")),
        };
        n.checked_mul(mult).ok_or_else(|| "overflow".to_string())
    }
}

impl ParseParam for u32 {
    fn parse_param(s: &str) -> Result<Self, String> {
        let v = u64::parse_param(s)?;
        u32::try_from(v).map_err(|_| "out of range".to_string())
    }
}

impl ParseParam for u16 {
    fn parse_param(s: &str) -> Result<Self, String> {
        s.parse().map_err(|_| format!("not a status/u16: {s:?}"))
    }
}

impl ParseParam for bool {
    fn parse_param(s: &str) -> Result<Self, String> {
        match s {
            "1" | "true" | "yes" | "on" | "" => Ok(true),
            "0" | "false" | "no" | "off" => Ok(false),
            _ => Err(format!("not a bool: {s:?}")),
        }
    }
}

impl ParseParam for String {
    fn parse_param(s: &str) -> Result<Self, String> {
        Ok(s.to_string())
    }
}

impl ParseParam for EtagMode {
    fn parse_param(s: &str) -> Result<Self, String> {
        match s {
            "strong" => Ok(Self::Strong),
            "weak" => Ok(Self::Weak),
            "none" => Ok(Self::None),
            _ => Err(format!("etag must be strong|weak|none, got {s:?}")),
        }
    }
}

impl ParseParam for DigestMode {
    fn parse_param(s: &str) -> Result<Self, String> {
        match s {
            "1" | "true" | "good" => Ok(Self::Good),
            "bad" => Ok(Self::Bad),
            _ => Err(format!("digest must be 1|bad, got {s:?}")),
        }
    }
}

macro_rules! faults {
    ($( $(#[$m:meta])* $name:ident : $ty:ty ),* $(,)?) => {
        /// Every knob testsrv understands. `None` means the default behavior.
        #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        pub struct Faults {
            $( $(#[$m])* pub $name: Option<$ty>, )*
        }

        impl Faults {
            /// Copy every field that is set in `other` over `self`.
            pub fn overlay(&mut self, other: &Faults) {
                $( if other.$name.is_some() { self.$name = other.$name.clone(); } )*
            }

            fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
                match key {
                    $( stringify!($name) => {
                        self.$name = Some(<$ty as ParseParam>::parse_param(value)
                            .map_err(|e| format!("{key}: {e}"))?);
                        Ok(())
                    } )*
                    _ => Err(format!("unknown parameter {key:?}")),
                }
            }
        }
    };
}

faults! {
    /// Resource size in bytes (default 1 MiB).
    size: u64,
    /// Content seed (default 0).
    seed: u64,
    /// Stats/script key (default: resource name).
    id: String,
    /// Per-response (per-connection) throttle, bytes/s.
    rate: u64,
    /// Aggregate throttle shared by all responses of the key, bytes/s.
    agg_rate: u64,
    /// Max concurrent in-flight responses for the key.
    max_conns: u32,
    /// Status returned when over `max_conns` (default 503).
    cap_status: u16,
    /// `Retry-After` seconds on cap/fail responses.
    retry_after: u64,
    /// Abort the connection after this many body bytes.
    drop_after: u64,
    /// Stop sending after this many body bytes.
    stall_after: u64,
    /// Stall duration (default: until the client goes away).
    stall_ms: u64,
    /// Delay before response headers.
    latency_ms: u64,
    /// Ignore `Range` and answer 200 with the full body.
    no_range: bool,
    /// Serve the range shifted by K bytes (header and body agree on the wrong range).
    cr_shift: u64,
    /// Lie about the total in `Content-Range`.
    cr_total: u64,
    /// Bump the content version on the key's N-th request.
    version_after: u64,
    /// Bump the content version on every K-th request of the key (a file
    /// that keeps changing).
    version_every: u64,
    /// `ETag` flavor (default strong).
    etag: EtagMode,
    /// Send `Last-Modified` (default true).
    lm: bool,
    /// No Content-Length, chunked transfer, Range ignored.
    chunked: bool,
    /// `Content-Encoding` label added to the raw bytes.
    ce: String,
    /// Force a status code.
    status: u16,
    /// Fail the key's first N requests.
    fail_first: u64,
    /// Status for `fail_first` (default 503).
    fail_status: u16,
    /// Serve a small HTML "link expired" page with 200.
    html: bool,
    /// `Content-Disposition: attachment; filename="..."`.
    cd: String,
    /// `Content-Disposition` `filename*=UTF-8''...`; the (decoded) value is re-encoded per RFC 8187.
    cd_star: String,
    /// `Content-Type` (default application/octet-stream).
    ctype: String,
    /// HEAD reports this size instead of the real one.
    head_size: u64,
    /// HEAD omits `Accept-Ranges`.
    head_no_ranges: bool,
    /// Require Basic auth `user:pass`.
    auth: String,
    /// Require a cookie `k=v`.
    require_cookie: String,
    /// Require this exact `Referer`.
    require_referer: String,
    /// `false` sends `Connection: close`.
    keepalive: bool,
    /// `Repr-Digest` header.
    digest: DigestMode,
    /// How `digest` is sent: `repr` (Repr-Digest sha-256, default), `repr512`
    /// (sha-256 and sha-512), `legacy` (RFC 3230 `Digest: SHA-256=..., MD5=...`),
    /// `want` (legacy, only when the request has `Want-Digest`), `goog`
    /// (`x-goog-hash` md5 + crc32c), `content` (Content-Digest, full responses
    /// only), `md5` (Content-MD5, full responses only).
    digest_as: String,
    /// Serve checksum files for this resource: `own` (`name.sha256`,
    /// `name.sha512`, `name.md5`), `folder` (`SHA256SUMS`, `SHA512SUMS` next to
    /// it), `both`. Checksum-file names are 404 otherwise.
    sums: String,
    /// The file name listed in `SHA256SUMS` (default: `id`, else `download.bin`).
    sums_name: String,
    /// Checksum file layout: `gnu` (default), `bsd`, `lone` (just the hex),
    /// `ps` (PowerShell Get-FileHash table), `win` (UTF-8 BOM, CRLF, upper-case
    /// hex, `*` and a backslash path).
    sums_style: String,
    /// Redirect status for `/redirect/...` (default 302).
    rstatus: u16,
    /// Absolute `Location` for redirects.
    rabs: bool,
    /// Signed-URL lifetime in ms (`/sign/...`).
    ttl_ms: u64,
    /// Signed-URL lifetime in uses (`/sign/...`).
    ttl_uses: u64,
    /// Status for expired signed URLs (default 403).
    expired_status: u16,
}

impl Faults {
    /// Parse a URL query string (`a=1&b=2`). Unknown keys are an error so typos in
    /// tests fail loudly.
    pub fn from_query(query: &str) -> Result<Self, String> {
        let mut f = Faults::default();
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            f.set(&percent_decode(k), &percent_decode(v))?;
        }
        Ok(f)
    }

    /// Parse FTP-style params: `size=1M,seed=3,rate=100000`.
    pub fn from_list(list: &str) -> Result<Self, String> {
        let mut f = Faults::default();
        for pair in list.split([',', ';']).filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            f.set(k, v)?;
        }
        Ok(f)
    }
}

/// Decode `%XX` and `+` (as space).
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let h = |c: u8| (c as char).to_digit(16).and_then(|d| u8::try_from(d).ok());
                if let (Some(x), Some(y)) = (h(b[i + 1]), h(b[i + 2])) {
                    out.push(x * 16 + y);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// One script rule: when every given condition holds for the key's request number
/// `n` (1-based), `faults` are overlaid on the request's own parameters.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Rule {
    pub nth: Option<u64>,
    pub from: Option<u64>,
    pub until: Option<u64>,
    pub every: Option<u64>,
    pub faults: Faults,
}

impl Rule {
    pub fn matches(&self, n: u64) -> bool {
        self.nth.is_none_or(|k| n == k)
            && self.from.is_none_or(|k| n >= k)
            && self.until.is_none_or(|k| n <= k)
            && self.every.is_none_or(|k| k != 0 && n.is_multiple_of(k))
    }
}

/// Ordered list of rules; later rules win on conflicting fields.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Script {
    pub rules: Vec<Rule>,
}

impl Script {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply `faults` to request number `n` only.
    #[must_use]
    pub fn on_nth(mut self, n: u64, faults: Faults) -> Self {
        self.rules.push(Rule {
            nth: Some(n),
            faults,
            ..Rule::default()
        });
        self
    }

    /// Apply `faults` to request `n` and every later one.
    #[must_use]
    pub fn from(mut self, n: u64, faults: Faults) -> Self {
        self.rules.push(Rule {
            from: Some(n),
            faults,
            ..Rule::default()
        });
        self
    }

    /// Apply `faults` to every k-th request.
    #[must_use]
    pub fn every(mut self, k: u64, faults: Faults) -> Self {
        self.rules.push(Rule {
            every: Some(k),
            faults,
            ..Rule::default()
        });
        self
    }

    /// Apply `faults` to all requests.
    #[must_use]
    pub fn always(mut self, faults: Faults) -> Self {
        self.rules.push(Rule {
            faults,
            ..Rule::default()
        });
        self
    }

    /// Overlay all matching rules for request `n` onto `base`.
    pub fn apply(&self, n: u64, base: &mut Faults) {
        for r in self.rules.iter().filter(|r| r.matches(n)) {
            base.overlay(&r.faults);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_query_with_suffixes_and_bools() {
        let f = Faults::from_query("size=8MiB&rate=1MB&no_range=1&etag=weak&cd=a%20b.bin").unwrap();
        assert_eq!(f.size, Some(8 << 20));
        assert_eq!(f.rate, Some(1_000_000));
        assert_eq!(f.no_range, Some(true));
        assert_eq!(f.etag, Some(EtagMode::Weak));
        assert_eq!(f.cd.as_deref(), Some("a b.bin"));
    }

    #[test]
    fn unknown_key_is_error() {
        assert!(Faults::from_query("sise=1").is_err());
    }

    #[test]
    fn list_form() {
        let f = Faults::from_list("size=1K,seed=3;rate=10").unwrap();
        assert_eq!((f.size, f.seed, f.rate), (Some(1024), Some(3), Some(10)));
    }

    #[test]
    fn script_rules_overlay_in_order() {
        let s = Script::new()
            .from(
                2,
                Faults {
                    status: Some(500),
                    ..Faults::default()
                },
            )
            .on_nth(
                3,
                Faults {
                    status: Some(404),
                    ..Faults::default()
                },
            )
            .every(
                5,
                Faults {
                    rate: Some(1),
                    ..Faults::default()
                },
            );
        let at = |n| {
            let mut f = Faults::default();
            s.apply(n, &mut f);
            f
        };
        assert_eq!(at(1).status, None);
        assert_eq!(at(2).status, Some(500));
        assert_eq!(at(3).status, Some(404));
        assert_eq!(at(5).rate, Some(1));
        assert_eq!(at(5).status, Some(500));
    }

    #[test]
    fn script_json_roundtrip() {
        let json = r#"[{"nth":3,"faults":{"drop_after":100}},{"from":5,"faults":{"status":503}}]"#;
        let s: Script = serde_json::from_str(json).unwrap();
        assert_eq!(s.rules.len(), 2);
        assert_eq!(s.rules[0].faults.drop_after, Some(100));
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("a%2Fb+c%"), "a/b c%");
        assert_eq!(percent_decode("%E2%82%AC"), "€");
    }
}
