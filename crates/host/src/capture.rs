//! Downloads offered by the browser extension.
//!
//! The extension forwards every download the browser starts; the host decides
//! with the user's settings (Options > Browsers) whether to take it. Taken
//! downloads open the File Info dialog when a window can be shown (the same flow as
//! Add URL), or are added and started right away by a headless host.

use std::sync::Arc;

use rdm_ipc::api::{
    AddOutcome, AddRequest, BROWSER_CAPTURE_KEY, BROWSER_SKIP_SITES_KEY, BROWSER_TYPES_DEFAULT,
    BROWSER_TYPES_KEY, Capture, Event, LinkBatch, Reply,
};
use tracing::{debug, info};

use crate::host::{ApiResult, Host};

/// Why a download stays in the browser (for the log).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// Not http(s): blob:, data:, file:, ftp: and so on.
    Scheme,
    /// Taking downloads is switched off.
    Off,
    /// The site is on the "leave to the browser" list.
    Site,
    /// Not one of the file types to take (or a web page).
    Type,
}

/// The settings that decide.
#[derive(Debug, Clone)]
pub struct Rules {
    pub enabled: bool,
    /// Lower-case extensions without dots.
    pub types: Vec<String>,
    /// Host patterns; `*` matches any run of characters.
    pub skip_sites: Vec<String>,
}

impl Rules {
    pub fn new(enabled: bool, types: &str, skip_sites: &str) -> Self {
        let words = |s: &str| -> Vec<String> {
            s.split(|c: char| c.is_whitespace() || c == ',' || c == ';')
                .map(|w| w.trim().trim_start_matches('.').to_ascii_lowercase())
                .filter(|w| !w.is_empty())
                .collect()
        };
        Self {
            enabled,
            types: words(types),
            skip_sites: words(skip_sites),
        }
    }
}

/// `*` wildcard match, case-insensitive (patterns are lower-case already).
fn glob(pattern: &str, text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return text == pattern;
    }
    let mut rest = text.as_str();
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if i == 0 {
            let Some(r) = rest.strip_prefix(part) else {
                return false;
            };
            rest = r;
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            let Some(at) = rest.find(part) else {
                return false;
            };
            rest = &rest[at + part.len()..];
        }
    }
    true
}

/// A site pattern matches the host itself and, for a plain name, its subdomains
/// (`example.com` covers `dl.example.com`).
fn site_matches(pattern: &str, host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    glob(pattern, &host) || (!pattern.contains('*') && host.ends_with(&format!(".{pattern}")))
}

/// The file's extension: from the browser's name, else the address's last part.
fn extension(c: &Capture, url: &url::Url) -> Option<String> {
    let name = c
        .file_name
        .as_deref()
        .map(|n| n.rsplit(['/', '\\']).next().unwrap_or(n).to_string())
        .filter(|n| !n.is_empty())
        .or_else(|| {
            url.path_segments()
                .and_then(|mut s| s.next_back().map(str::to_string))
        })?;
    let (_, ext) = name.rsplit_once('.')?;
    Some(ext.to_ascii_lowercase())
}

/// Take `c`? `Ok` = take it.
pub fn decide(c: &Capture, r: &Rules) -> Result<(), Skip> {
    let url = url::Url::parse(c.url.trim()).map_err(|_| Skip::Scheme)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Skip::Scheme);
    }
    if c.forced {
        return Ok(());
    }
    if !r.enabled {
        return Err(Skip::Off);
    }
    let host = url.host_str().unwrap_or("");
    if r.skip_sites.iter().any(|p| site_matches(p, host)) {
        return Err(Skip::Site);
    }
    if c.mime
        .as_deref()
        .is_some_and(|m| m.starts_with("text/html") || m.starts_with("application/xhtml"))
    {
        return Err(Skip::Type);
    }
    match extension(c, &url) {
        Some(ext) if r.types.contains(&ext) => Ok(()),
        _ => Err(Skip::Type),
    }
}

/// Downloads waiting for the window, at most.
const MAX_WAITING: usize = 64;
/// Links in one list, at most (a page can have thousands).
pub const MAX_LINKS: usize = 10_000;

/// Keep the web addresses of `b`, each once, in page order, at most
/// [`MAX_LINKS`].
pub fn clean_links(b: &mut LinkBatch) {
    let mut seen = std::collections::HashSet::new();
    b.links.retain_mut(|l| {
        l.url = l.url.trim().to_string();
        url::Url::parse(&l.url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
            && seen.insert(l.url.clone())
    });
    b.links.truncate(MAX_LINKS);
}

impl Host {
    /// `browser.take`.
    pub(crate) fn take_captures(&self) -> Vec<Capture> {
        self.captures
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default()
    }

    fn capture_rules(&self) -> Rules {
        let c = self.catalog();
        let enabled = c
            .setting::<bool>(BROWSER_CAPTURE_KEY)
            .ok()
            .flatten()
            .unwrap_or(true);
        let types = c
            .setting::<String>(BROWSER_TYPES_KEY)
            .ok()
            .flatten()
            .unwrap_or_else(|| BROWSER_TYPES_DEFAULT.to_string());
        let sites = c
            .setting::<String>(BROWSER_SKIP_SITES_KEY)
            .ok()
            .flatten()
            .unwrap_or_default();
        Rules::new(enabled, &types, &sites)
    }

    /// `browser.take_links`.
    pub(crate) fn take_link_batches(&self) -> Vec<LinkBatch> {
        self.link_batches
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default()
    }

    /// `browser.capture_links`: links the user chose in the browser. Always taken
    /// (the user asked for rdm); the window shows them as a list to pick from.
    pub(crate) fn capture_links(self: &Arc<Self>, mut b: LinkBatch) -> Reply {
        clean_links(&mut b);
        if b.links.is_empty() {
            return Reply::Captured(false);
        }
        info!(links = b.links.len(), "links taken from the browser");
        if self.cfg.interactive {
            if let Ok(mut q) = self.link_batches.lock() {
                q.push_back(b);
                while q.len() > MAX_WAITING {
                    q.pop_front();
                }
            }
            self.emit(Event::Captured);
            return Reply::Captured(true);
        }
        // No window: add and start each.
        for l in b.links {
            let req = AddRequest {
                url: l.url,
                referer: b.page.clone(),
                cookies: l.cookies,
                user_agent: b.user_agent.clone(),
                start: true,
                ..AddRequest::default()
            };
            if let Err(e) = self.add(req) {
                debug!(%e, "a link from the browser wasn't added");
            }
        }
        Reply::Captured(true)
    }

    /// `browser.capture`.
    pub(crate) fn capture(self: &Arc<Self>, c: Capture) -> ApiResult<Reply> {
        if let Err(why) = decide(&c, &self.capture_rules()) {
            debug!(?why, "left to the browser");
            return Ok(Reply::Captured(false));
        }
        info!(forced = c.forced, "download taken from the browser");
        if self.cfg.interactive {
            // The window checks the address and shows File Info; it may be closed
            // now (tray), so the download waits here until it asks.
            if let Ok(mut q) = self.captures.lock() {
                q.push_back(c);
                // A window that never comes shouldn't make this grow forever.
                while q.len() > MAX_WAITING {
                    q.pop_front();
                }
            }
            self.emit(Event::Captured);
            return Ok(Reply::Captured(true));
        }
        // No window: add and start it.
        let req = AddRequest {
            url: c.url,
            file_name: c.file_name,
            referer: c.referer,
            cookies: c.cookies,
            user_agent: c.user_agent,
            start: true,
            ..AddRequest::default()
        };
        match self.add(req)? {
            AddOutcome::Added(_) => {}
            // Already in the list: the browser shouldn't download it again either.
            other => debug!(?other, "already known"),
        }
        Ok(Reply::Captured(true))
    }
}

/// Request headers for the browser's context of a download.
pub fn browser_headers(
    referer: Option<&str>,
    cookies: Option<&str>,
    user_agent: Option<&str>,
) -> Vec<(String, String)> {
    let mut h = Vec::new();
    for (k, v) in [
        ("Referer", referer),
        ("Cookie", cookies),
        ("User-Agent", user_agent),
    ] {
        if let Some(v) = v.map(str::trim).filter(|v| !v.is_empty()) {
            // Header values can't hold line breaks.
            if !v.contains(['\r', '\n']) {
                h.push((k.to_string(), v.to_string()));
            }
        }
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(url: &str, name: Option<&str>) -> Capture {
        Capture {
            url: url.into(),
            file_name: name.map(Into::into),
            ..Capture::default()
        }
    }

    #[test]
    fn file_types_sites_and_switches_decide() {
        let r = Rules::new(true, BROWSER_TYPES_DEFAULT, "intranet.local *.cdn.example");
        assert_eq!(decide(&cap("https://h/a.ZIP", None), &r), Ok(()));
        // The browser's name wins over the address (Content-Disposition).
        assert_eq!(
            decide(
                &cap("https://h/get?id=3", Some("/home/u/Downloads/x.iso")),
                &r
            ),
            Ok(())
        );
        assert_eq!(
            decide(&cap("https://h/page.html", None), &r),
            Err(Skip::Type)
        );
        assert_eq!(
            decide(&cap("https://h/get?id=3", None), &r),
            Err(Skip::Type)
        );
        assert_eq!(
            decide(&cap("blob:https://h/1", None), &r),
            Err(Skip::Scheme)
        );
        assert_eq!(
            decide(&cap("data:text/plain,x", None), &r),
            Err(Skip::Scheme)
        );
        assert_eq!(
            decide(&cap("https://dl.intranet.local/a.zip", None), &r),
            Err(Skip::Site)
        );
        assert_eq!(
            decide(&cap("https://eu.cdn.example/a.zip", None), &r),
            Err(Skip::Site)
        );
        let html = Capture {
            mime: Some("text/html; charset=utf-8".into()),
            ..cap("https://h/a.zip", None)
        };
        assert_eq!(decide(&html, &r), Err(Skip::Type));
        // Off: only "Download with rdm" from a link's menu.
        let off = Rules::new(false, BROWSER_TYPES_DEFAULT, "");
        assert_eq!(decide(&cap("https://h/a.zip", None), &off), Err(Skip::Off));
        let forced = Capture {
            forced: true,
            ..cap("https://h/page.html", None)
        };
        assert_eq!(decide(&forced, &off), Ok(()));
        // Types can be written with dots and commas.
        let mine = Rules::new(true, ".epub, .CBZ;mobi", "");
        assert_eq!(decide(&cap("https://h/b.cbz", None), &mine), Ok(()));
    }

    #[test]
    fn headers_skip_empty_and_broken_values() {
        assert_eq!(
            browser_headers(Some(" https://p/ "), Some("a=1; b=2"), Some("")),
            [
                ("Referer".to_string(), "https://p/".to_string()),
                ("Cookie".to_string(), "a=1; b=2".to_string())
            ]
        );
        assert_eq!(
            browser_headers(None, Some("a=1\r\nX: y"), None),
            Vec::<(String, String)>::new()
        );
    }
}
