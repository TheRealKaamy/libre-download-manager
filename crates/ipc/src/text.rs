//! Small text helpers shared by the host and the GUI.

/// Web addresses in pasted or copied text (one per line, or separated by spaces),
/// in order, without repeats. Quotes and angle brackets around them are dropped.
pub fn links_in(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in text.split(|c: char| c.is_whitespace() || c == '"' || c == '<' || c == '>') {
        let w = w.trim_matches(|c: char| matches!(c, '\'' | ',' | ';' | '(' | ')'));
        if (w.starts_with("http://") || w.starts_with("https://"))
            && w.len() > 8
            && !out.iter().any(|x| x == w)
        {
            out.push(w.to_string());
        }
    }
    out
}

/// The lowercase file extension of an address's last path segment ("zip" for
/// `https://x.org/a/file.ZIP?x=1`), if any.
pub fn url_extension(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let path = rest.split(['?', '#']).next()?;
    let (_, path) = path.split_once('/')?;
    let last = path.rsplit('/').next()?;
    let (stem, ext) = last.rsplit_once('.')?;
    (!stem.is_empty()
        && !ext.is_empty()
        && ext.len() <= 8
        && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
    .then(|| ext.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_come_from_the_last_path_segment() {
        assert_eq!(
            url_extension("https://x.org/a/file.ZIP?x=1").as_deref(),
            Some("zip")
        );
        assert_eq!(
            url_extension("https://x.org/a/file.part01.rar#y").as_deref(),
            Some("rar")
        );
        assert_eq!(url_extension("https://x.org/"), None);
        assert_eq!(url_extension("https://x.org"), None);
        assert_eq!(url_extension("https://www.example.com/page"), None);
        assert_eq!(url_extension("https://x.org/.hidden"), None);
    }

    #[test]
    fn links_are_found_once() {
        let t = "see <https://a.org/x.zip>, and \"https://a.org/x.zip\" or https://b.org/y.iso";
        assert_eq!(
            links_in(t),
            vec!["https://a.org/x.zip", "https://b.org/y.iso"]
        );
    }
}
