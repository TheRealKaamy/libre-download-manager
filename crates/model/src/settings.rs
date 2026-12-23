//! The user's settings: one field per stored key, with its default and its
//! allowed range.
//!
//! Each setting is stored as its own key with a JSON value, as before this
//! type existed, so the stored data didn't change. [`Settings::from_stored`]
//! reads them (a missing or unreadable key keeps its default), and
//! [`Settings::entries`] gives what to write for a [`SettingsPatch`].
//!
//! Host state that isn't a setting (the quota usage, the per-download "when
//! done" actions) is stored the same way but isn't part of this type.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::MIN_RATE;

/// Default file types taken from the browser: archives, disk images, programs,
/// audio, video and documents people usually want managed.
pub const BROWSER_TYPES_DEFAULT: &str = "zip rar 7z gz bz2 xz zst tar tgz iso img bin \
    exe msi deb rpm appimage dmg pkg apk flatpak \
    mp3 flac wav ogg m4a aac opus wma \
    mp4 mkv avi mov webm m4v wmv flv mpg mpeg ts 3gp \
    pdf epub";

/// The most downloads that may run at once, and connections per download.
pub const MAX_PARALLEL: u32 = 32;

/// Longest quota window (30 days).
pub const MAX_WINDOW_SECS: i64 = 720 * 3600;

/// The global speed limit: one total for all downloads, optionally only during
/// some hours (for example limited by day, full speed at night).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalLimit {
    /// The limit is turned on.
    pub on: bool,
    /// Bytes per second.
    pub rate: u64,
    /// Only from `.0` to `.1` (local time, minutes after midnight). When `.1` is
    /// earlier than `.0` the span crosses midnight. `None`: all day.
    #[serde(default)]
    pub between: Option<(u16, u16)>,
}

impl GlobalLimit {
    /// The limit in force at `minute` after midnight (local time).
    pub fn rate_at(&self, minute: u16) -> Option<u64> {
        if !self.on || self.rate == 0 {
            return None;
        }
        let inside = match self.between {
            None => true,
            Some((a, b)) if a == b => true,
            Some((a, b)) if a < b => (a..b).contains(&minute),
            Some((a, b)) => minute >= a || minute < b,
        };
        inside.then_some(self.rate)
    }
}

/// At most `limit_bytes` downloaded in any `window_secs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quota {
    /// The most bytes in one window.
    pub limit_bytes: u64,
    /// The window's length, seconds.
    pub window_secs: i64,
}

impl Quota {
    /// The window length, kept within sane bounds whatever was stored.
    pub fn window(&self) -> i64 {
        self.window_secs.clamp(60, MAX_WINDOW_SECS)
    }
}

/// The list's columns: the ones shown, in order, and their widths. Both by
/// the column's key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Columns {
    /// The keys of the shown columns, in order.
    #[serde(default)]
    pub visible: Vec<String>,
    /// Widths in points, by key.
    #[serde(default)]
    pub widths: BTreeMap<String, f32>,
}

/// Defines [`Settings`] and [`SettingsPatch`] from one list, so a field, its
/// stored key and its default are written once.
macro_rules! settings {
    ($( $(#[doc = $doc:literal])* $field:ident: $ty:ty = $default:expr, $key:literal; )*) => {
        /// The user's settings. See the module doc for how they are stored.
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct Settings {
            $( $(#[doc = $doc])* pub $field: $ty, )*
        }

        impl Default for Settings {
            fn default() -> Self {
                Self { $( $field: $default, )* }
            }
        }

        /// Some settings to change; a field left `None` stays as it is.
        #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct SettingsPatch {
            $(
                $(#[doc = $doc])*
                #[serde(
                    skip_serializing_if = "Option::is_none",
                    deserialize_with = "crate::patch::present"
                )]
                pub $field: Option<$ty>,
            )*
        }

        impl SettingsPatch {
            /// Nothing would change.
            pub fn is_empty(&self) -> bool {
                true $( && self.$field.is_none() )*
            }
        }

        impl Settings {
            /// Read the settings from their stored keys. A missing key keeps
            /// its default; so does a value that doesn't read as its type,
            /// and its key is returned so the caller can log it.
            pub fn from_stored(
                mut get: impl FnMut(&str) -> Option<Value>,
            ) -> (Self, Vec<&'static str>) {
                let mut s = Self::default();
                let mut bad = Vec::new();
                $(
                    if let Some(v) = get($key) {
                        match serde_json::from_value(v) {
                            Ok(x) => s.$field = x,
                            Err(_) => bad.push($key),
                        }
                    }
                )*
                (s, bad)
            }

            /// Change the fields set in `p`.
            pub fn apply(&mut self, p: SettingsPatch) {
                $( if let Some(v) = p.$field { self.$field = v; } )*
            }

            /// The fields of `new` that differ from `self`.
            #[allow(clippy::float_cmp, reason = "any difference is a change")]
            pub fn changes(&self, new: &Self) -> SettingsPatch {
                SettingsPatch {
                    $( $field: (self.$field != new.$field).then(|| new.$field.clone()), )*
                }
            }

            /// The stored keys and values for the fields set in `p`.
            pub fn entries(p: &SettingsPatch) -> Vec<(&'static str, Value)> {
                let mut out = Vec::new();
                $(
                    if let Some(v) = &p.$field {
                        out.push(($key, serde_json::to_value(v).unwrap_or(Value::Null)));
                    }
                )*
                out
            }
        }
    };
}

settings! {
    /// The download folder; empty: the system's Downloads folder.
    default_dir: String = String::new(), "downloads.default_dir";
    /// Connections per download (1 to [`MAX_PARALLEL`]).
    max_connections: u32 = 16, "downloads.max_connections";
    /// Downloads that may run at once (1 to [`MAX_PARALLEL`]).
    max_total: u32 = 4, "downloads.max_total";
    /// Keep the computer awake while downloads run.
    keep_awake: bool = true, "downloads.keep_awake";
    /// Look for a checksum file next to a download that has no checksum.
    checksum_files: bool = false, "downloads.checksum_files";
    /// Show File Info before a download starts.
    show_file_info: bool = true, "downloads.show_file_info";
    /// Show the progress window when a download starts.
    show_progress: bool = true, "downloads.show_progress";
    /// Show a window when a download finishes.
    show_complete: bool = true, "downloads.show_complete";
    /// Take downloads from the browser.
    browser_capture: bool = true, "browser.capture";
    /// File types taken from the browser (extensions, separated by spaces).
    browser_types: String = BROWSER_TYPES_DEFAULT.to_string(), "browser.types";
    /// Sites whose downloads stay in the browser (`*` matches anything).
    browser_skip_sites: String = String::new(), "browser.skip_sites";
    /// Offer to download links copied to the clipboard ([`Settings::copied_links`]).
    clipboard_watch: bool = true, "clipboard.watch";
    /// Offer them as soon as they are copied, whatever program is in front.
    clipboard_anywhere: bool = false, "clipboard.anywhere";
    /// The speed limit for all downloads together.
    global_limit: GlobalLimit = GlobalLimit::default(), "speed.global";
    /// The download quota; `None`: no quota.
    quota: Option<Quota> = None, "quota";
    /// `system`, `light` or `dark`; empty: the default.
    theme: String = String::new(), "ui.theme";
    /// `comfortable` or `compact`; empty: the default.
    density: String = String::new(), "ui.density";
    /// The window font's key; empty: the default.
    font: String = String::new(), "ui.font";
    /// Zoom of the whole window (0.5 to 3).
    zoom: f32 = 1.0, "ui.zoom";
    /// The download list's columns; empty: the default ones.
    columns: Columns = Columns::default(), "ui.columns";
    /// Addresses typed into Add URL, newest first.
    add_url_history: Vec<String> = Vec::new(), "ui.add_url_history";
    /// Look for a newer version of LDM once a day.
    check_updates: bool = true, "updates.check";
    /// A version the user chose to skip; empty: none.
    skip_version: String = String::new(), "updates.skip";
}

/// What LDM does with download links the user copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopiedLinks {
    /// Comes to the front and offers them as soon as they are copied.
    Anywhere,
    /// Offers them when the user opens LDM or goes back to it.
    InLdm,
    /// Nothing.
    Ignore,
}

impl Settings {
    /// What to do with copied download links.
    pub fn copied_links(&self) -> CopiedLinks {
        match (self.clipboard_watch, self.clipboard_anywhere) {
            (false, _) => CopiedLinks::Ignore,
            (true, true) => CopiedLinks::Anywhere,
            (true, false) => CopiedLinks::InLdm,
        }
    }

    /// Change what to do with copied download links.
    pub fn set_copied_links(&mut self, c: CopiedLinks) {
        self.clipboard_watch = c != CopiedLinks::Ignore;
        self.clipboard_anywhere = c == CopiedLinks::Anywhere;
    }

    /// Whether every value is in its range. The error says which isn't, in
    /// words for the user.
    pub fn check(&self) -> Result<(), String> {
        let parallel = 1..=MAX_PARALLEL;
        if !parallel.contains(&self.max_connections) {
            return Err(format!(
                "Connections per download must be 1 to {MAX_PARALLEL}."
            ));
        }
        if !parallel.contains(&self.max_total) {
            return Err(format!("Downloads at once must be 1 to {MAX_PARALLEL}."));
        }
        let g = &self.global_limit;
        if g.on && g.rate < MIN_RATE {
            return Err(format!(
                "The speed limit must be at least {} KB/s.",
                MIN_RATE / 1000
            ));
        }
        if g.between.is_some_and(|(a, b)| a >= 1440 || b >= 1440) {
            return Err("The speed limit's hours aren't valid times.".into());
        }
        if let Some(q) = &self.quota
            && (q.limit_bytes == 0 || !(60..=MAX_WINDOW_SECS).contains(&q.window_secs))
        {
            return Err("The quota needs an amount and a period of 1 to 720 hours.".into());
        }
        if !(0.5..=3.0).contains(&self.zoom) {
            return Err("Zoom must be 50% to 300%.".into());
        }
        Ok(())
    }

    /// [`Settings::check`] for the fields `p` sets, and only those. A value
    /// stored before its range got narrower (or by an older version) then
    /// doesn't block changing other settings. Each check looks at one field,
    /// so the others can stay at their defaults, which are in range.
    pub fn check_patch(p: &SettingsPatch) -> Result<(), String> {
        let mut s = Self::default();
        s.apply(p.clone());
        s.check()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn stored_keys_read_with_defaults_for_missing_and_bad_ones() {
        let stored: HashMap<&str, Value> = [
            ("downloads.max_total", serde_json::json!(7)),
            ("ui.zoom", serde_json::json!(1.25)),
            ("browser.capture", serde_json::json!("not a bool")),
            (
                "quota",
                serde_json::json!({"limit_bytes": 5, "window_secs": 3600}),
            ),
            ("something.else", serde_json::json!(1)),
        ]
        .into_iter()
        .collect();
        let (s, bad) = Settings::from_stored(|k| stored.get(k).cloned());
        assert_eq!(s.max_total, 7);
        assert!((s.zoom - 1.25).abs() < f32::EPSILON);
        assert!(s.browser_capture, "a bad value keeps the default");
        assert_eq!(bad, ["browser.capture"]);
        assert_eq!(
            s.quota,
            Some(Quota {
                limit_bytes: 5,
                window_secs: 3600
            })
        );
        assert_eq!(s.max_connections, 16);
    }

    #[test]
    fn a_patch_changes_only_its_fields_and_writes_only_them() {
        let old = Settings::default();
        let mut new = old.clone();
        new.max_total = 2;
        new.quota = Some(Quota {
            limit_bytes: 1,
            window_secs: 60,
        });
        let p = old.changes(&new);
        assert_eq!(p.max_total, Some(2));
        assert_eq!(p.theme, None);
        let keys: Vec<&str> = Settings::entries(&p).into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["downloads.max_total", "quota"]);
        let mut applied = old.clone();
        applied.apply(p);
        assert_eq!(applied, new);
        assert!(old.changes(&old).is_empty());
    }

    #[test]
    fn copied_links_are_offered_in_ldm_unless_the_user_chose_otherwise() {
        let mut s = Settings::default();
        assert_eq!(s.copied_links(), CopiedLinks::InLdm);
        for c in [
            CopiedLinks::Anywhere,
            CopiedLinks::InLdm,
            CopiedLinks::Ignore,
        ] {
            s.set_copied_links(c);
            assert_eq!(s.copied_links(), c);
        }
        // Turned off in an older version, which knew only on and off.
        let off = |k: &str| (k == "clipboard.watch").then_some(serde_json::Value::Bool(false));
        assert_eq!(
            Settings::from_stored(off).0.copied_links(),
            CopiedLinks::Ignore
        );
    }

    #[test]
    fn stored_values_keep_their_old_form() {
        let s = Settings {
            global_limit: GlobalLimit {
                on: true,
                rate: 2048,
                between: Some((60, 120)),
            },
            columns: Columns {
                visible: vec!["name".into()],
                widths: BTreeMap::new(),
            },
            ..Settings::default()
        };
        let p = Settings::default().changes(&s);
        let e: HashMap<&str, Value> = Settings::entries(&p).into_iter().collect();
        assert_eq!(
            e["speed.global"],
            serde_json::json!({"on": true, "rate": 2048, "between": [60, 120]})
        );
        assert_eq!(
            e["ui.columns"],
            serde_json::json!({"visible": ["name"], "widths": {}})
        );
    }

    #[test]
    fn check_names_the_value_out_of_range() {
        assert_eq!(Settings::default().check(), Ok(()));
        let bad = [
            Settings {
                max_total: 0,
                ..Settings::default()
            },
            Settings {
                max_connections: 33,
                ..Settings::default()
            },
            Settings {
                global_limit: GlobalLimit {
                    on: true,
                    rate: 10,
                    between: None,
                },
                ..Settings::default()
            },
            Settings {
                quota: Some(Quota {
                    limit_bytes: 0,
                    window_secs: 3600,
                }),
                ..Settings::default()
            },
            Settings {
                zoom: 9.0,
                ..Settings::default()
            },
        ];
        for s in bad {
            assert!(s.check().is_err(), "{s:?}");
        }
    }

    #[test]
    fn one_kilobyte_per_second_is_the_lowest_limit() {
        let limit = |rate| Settings {
            global_limit: GlobalLimit {
                on: true,
                rate,
                between: None,
            },
            ..Settings::default()
        };
        assert_eq!(limit(1000).check(), Ok(()));
        assert_eq!(
            limit(999).check(),
            Err("The speed limit must be at least 1 KB/s.".into())
        );
    }

    #[test]
    fn a_bad_stored_value_does_not_block_other_changes() {
        // Stored by an older version: no quota amount, 40 downloads at once.
        let stored = Settings {
            quota: Some(Quota {
                limit_bytes: 0,
                window_secs: 3600,
            }),
            max_total: 40,
            ..Settings::default()
        };
        assert!(stored.check().is_err());
        let zoom = SettingsPatch {
            zoom: Some(1.25),
            ..SettingsPatch::default()
        };
        assert_eq!(Settings::check_patch(&zoom), Ok(()));
        let bad = SettingsPatch {
            max_total: Some(40),
            ..SettingsPatch::default()
        };
        assert!(Settings::check_patch(&bad).is_err());
    }

    #[test]
    fn global_limit_hours_wrap_past_midnight() {
        let day = GlobalLimit {
            on: true,
            rate: 1000,
            between: Some((8 * 60, 23 * 60)),
        };
        assert_eq!(day.rate_at(12 * 60), Some(1000));
        assert_eq!(day.rate_at(23 * 60), None);
        assert_eq!(day.rate_at(3 * 60), None);
        let night = GlobalLimit {
            between: Some((23 * 60, 7 * 60)),
            ..day.clone()
        };
        assert_eq!(night.rate_at(60), Some(1000));
        assert_eq!(night.rate_at(12 * 60), None);
        let off = GlobalLimit { on: false, ..day };
        assert_eq!(off.rate_at(12 * 60), None);
    }
}
