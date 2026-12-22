//! Site rules: one ordered list replacing per-server connection
//! exceptions, capture exceptions, proxy bypass, site logins and category extension
//! lists. Evaluation is pure: for each field, the first enabled matching rule that sets
//! it wins. Categories become preset rules appended after the user's rules.
//!
//! Two phases: before the probe only `host`/`extensions`/`origin` are known; after it,
//! MIME type and size too. Rules that need unknown facts don't match yet.

use std::path::PathBuf;

use ldm_core::journal::JournalError;
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::queues::{Category, Result};
use crate::{Catalog, st};

/// What a rule matches. Empty fields match everything.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Match {
    /// Host glob, `*` = any run of characters (`*.example.com`). Case-insensitive.
    pub host: Option<String>,
    /// File extensions (lower case, no dot).
    pub extensions: Vec<String>,
    /// MIME type prefix (`video/`).
    pub mime_prefix: Option<String>,
    /// Smallest file size, bytes.
    pub min_size: Option<u64>,
    /// Largest file size, bytes.
    pub max_size: Option<u64>,
    /// browser / manual / clipboard / cli.
    pub origin: Option<String>,
}

/// Whether LDM takes a download the browser started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capture {
    /// Take it when the other settings allow.
    Auto,
    /// Leave it to the browser.
    Never,
    /// Ask the user.
    Ask,
}

/// What a rule sets. `None` leaves it to later rules or the defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Actions {
    /// The folder to save into.
    pub folder: Option<PathBuf>,
    /// The queue (by name) to put the download in.
    pub queue: Option<String>,
    /// The category.
    pub category: Option<String>,
    /// The most connections for one download.
    pub max_connections: Option<u32>,
    /// Speed limit, bytes per second.
    pub speed_limit: Option<u64>,
    /// The User-Agent to send.
    pub user_agent: Option<String>,
    /// Whether to take downloads from the browser.
    pub capture: Option<Capture>,
    /// Keychain item id for credentials (never the secret itself).
    pub credentials_ref: Option<String>,
}

impl Actions {
    fn fill_from(&mut self, o: &Actions) {
        macro_rules! fill {
            ($($f:ident),*) => { $( if self.$f.is_none() { self.$f = o.$f.clone(); } )* };
        }
        fill!(
            folder,
            queue,
            category,
            max_connections,
            speed_limit,
            user_agent,
            capture,
            credentials_ref
        );
    }
}

/// One site rule: when a download matches, what it sets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    /// The row id; -1 for rules made from categories.
    pub id: i64,
    /// The user's name for it.
    pub name: Option<String>,
    /// A rule that is turned off matches nothing.
    pub enabled: bool,
    /// What it matches.
    pub when: Match,
    /// What it sets.
    pub then: Actions,
}

/// Facts about a download for rule evaluation.
#[derive(Debug, Clone, Default)]
pub struct Context<'a> {
    /// The server's host name.
    pub host: &'a str,
    /// The file name (its extension is matched).
    pub file_name: &'a str,
    /// The MIME type, once the server sent it.
    pub mime: Option<&'a str>,
    /// The size in bytes, once known.
    pub size: Option<u64>,
    /// Where the download came from: browser, manual, clipboard or cli.
    pub origin: Option<&'a str>,
}

/// `*` glob, case-insensitive, whole-string.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn extension(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty() && !ext.is_empty()).then(|| ext.to_ascii_lowercase())
}

impl Match {
    /// Whether a download with these facts matches. A field that needs a fact
    /// not known yet doesn't match.
    pub fn matches(&self, cx: &Context<'_>) -> bool {
        if let Some(h) = &self.host
            && !glob_match(h, cx.host)
        {
            return false;
        }
        if !self.extensions.is_empty() {
            match extension(cx.file_name) {
                Some(e) if self.extensions.iter().any(|x| x.eq_ignore_ascii_case(&e)) => {}
                _ => return false,
            }
        }
        if let Some(m) = &self.mime_prefix {
            match cx.mime {
                Some(mime)
                    if mime
                        .to_ascii_lowercase()
                        .starts_with(&m.to_ascii_lowercase()) => {}
                _ => return false,
            }
        }
        if self.min_size.is_some() || self.max_size.is_some() {
            let Some(size) = cx.size else { return false };
            if self.min_size.is_some_and(|m| size < m) || self.max_size.is_some_and(|m| size > m) {
                return false;
            }
        }
        if let Some(o) = &self.origin
            && cx.origin != Some(o.as_str())
        {
            return false;
        }
        true
    }
}

/// Category presets as rules (an extension gives a category label and folder).
pub fn category_rules(cats: &[Category]) -> Vec<Rule> {
    cats.iter()
        .map(|c| Rule {
            id: -1,
            name: Some(format!("category: {}", c.name)),
            enabled: true,
            when: Match {
                extensions: c.extensions.clone(),
                ..Match::default()
            },
            then: Actions {
                category: Some(c.name.clone()),
                folder: c.folder.clone(),
                ..Actions::default()
            },
        })
        .collect()
}

/// Evaluate rules in order; first match wins per field.
pub fn evaluate(rules: &[Rule], cx: &Context<'_>) -> Actions {
    let mut out = Actions::default();
    for r in rules.iter().filter(|r| r.enabled && r.when.matches(cx)) {
        out.fill_from(&r.then);
    }
    out
}

impl Catalog {
    /// User rules in order.
    pub fn rules(&self) -> Result<Vec<Rule>> {
        let conn = self.lock()?;
        let mut q = conn
            .prepare("SELECT id, name, enabled, match_json, actions_json FROM rules ORDER BY position, id")
            .map_err(st)?;
        let rows = q
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(st)?;
        rows.map(|r| {
            let (id, name, enabled, m, a) = r.map_err(st)?;
            Ok(Rule {
                id,
                name,
                enabled,
                when: serde_json::from_str(&m).map_err(|e| JournalError::Corrupt(e.to_string()))?,
                then: serde_json::from_str(&a).map_err(|e| JournalError::Corrupt(e.to_string()))?,
            })
        })
        .collect()
    }

    /// Append a rule; returns its id.
    pub fn add_rule(&self, name: Option<&str>, when: &Match, then: &Actions) -> Result<i64> {
        let conn = self.lock()?;
        conn.query_row(
            "INSERT INTO rules (position, name, match_json, actions_json)
             VALUES (COALESCE((SELECT MAX(position) + 1 FROM rules), 0), ?1, ?2, ?3) RETURNING id",
            params![
                name,
                serde_json::to_string(when).map_err(st)?,
                serde_json::to_string(then).map_err(st)?
            ],
            |r| r.get(0),
        )
        .map_err(st)
    }

    /// Delete a rule.
    pub fn remove_rule(&self, id: i64) -> Result<()> {
        let conn = self.lock()?;
        conn.execute("DELETE FROM rules WHERE id = ?1", params![id])
            .map_err(st)?;
        Ok(())
    }

    /// Effective actions: user rules first, then category presets.
    pub fn effective(&self, cx: &Context<'_>) -> Result<Actions> {
        let mut rules = self.rules()?;
        rules.extend(category_rules(&self.categories()?));
        Ok(evaluate(&rules, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        assert!(glob_match("*.example.com", "dl.Example.com"));
        assert!(!glob_match("*.example.com", "example.com"));
        assert!(glob_match("*", ""));
        assert!(glob_match("a*b*c", "aXXbYYc"));
        assert!(!glob_match("a*b*c", "aXXbYY"));
    }

    #[test]
    fn first_match_wins_per_field_and_categories_follow() {
        let c = Catalog::open_in_memory().unwrap();
        c.add_rule(
            Some("slow host"),
            &Match {
                host: Some("*.slow.test".into()),
                ..Match::default()
            },
            &Actions {
                max_connections: Some(2),
                ..Actions::default()
            },
        )
        .unwrap();
        c.add_rule(
            Some("big videos"),
            &Match {
                mime_prefix: Some("video/".into()),
                min_size: Some(1 << 30),
                ..Match::default()
            },
            &Actions {
                queue: Some("night".into()),
                max_connections: Some(8),
                ..Actions::default()
            },
        )
        .unwrap();
        // Before the probe: no MIME type or size yet, so only the host rule and the
        // category apply.
        let pre = Context {
            host: "cdn.slow.test",
            file_name: "movie.MKV",
            ..Context::default()
        };
        let a = c.effective(&pre).unwrap();
        assert_eq!(
            (a.max_connections, a.category.as_deref(), a.queue.as_deref()),
            (Some(2), Some("Video"), None)
        );
        // Post-probe: the video rule also matches; the earlier host rule keeps max_connections.
        let post = Context {
            mime: Some("video/x-matroska"),
            size: Some(4 << 30),
            ..pre
        };
        let a = c.effective(&post).unwrap();
        assert_eq!(
            (a.max_connections, a.queue.as_deref()),
            (Some(2), Some("night"))
        );
        let none = Context {
            host: "x.test",
            file_name: "README",
            ..Context::default()
        };
        assert_eq!(c.effective(&none).unwrap(), Actions::default());
    }
}
