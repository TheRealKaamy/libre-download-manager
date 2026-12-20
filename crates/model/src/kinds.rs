//! Small enums that are stored and sent as words. Each has one spelling, used
//! in SQLite and in JSON alike.

use serde::{Deserialize, Serialize};

macro_rules! word_enum {
    (
        $(#[$doc:meta])*
        $name:ident, fallback $fallback:ident {
            $($(#[$vdoc:meta])* $variant:ident = $word:literal,)+
        }
    ) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name {
            $($(#[$vdoc])* #[serde(rename = $word)] $variant,)+
        }

        impl $name {
            /// The stored and sent spelling.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $word,)+
                }
            }

            /// Read a stored word. Unknown words (from a newer version) give
            #[doc = concat!("`", stringify!($fallback), "`.")]
            pub fn parse(s: &str) -> Self {
                match s {
                    $($word => Self::$variant,)+
                    _ => Self::$fallback,
                }
            }
        }

        #[cfg(feature = "sqlite")]
        impl rusqlite::ToSql for $name {
            fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
                Ok(self.as_str().into())
            }
        }

        #[cfg(feature = "sqlite")]
        impl rusqlite::types::FromSql for $name {
            fn column_result(v: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
                v.as_str().map(Self::parse)
            }
        }
    };
}

word_enum!(
    /// Where a download stands, as the user sees it. The engine's own state
    /// lives in the journal.
    ItemStatus, fallback Queued {
        /// Waiting to start (in a queue, or for a free slot).
        Queued = "queued",
        /// Running now.
        Downloading = "downloading",
        /// Stopped by the user or by rdm; it can resume.
        Paused = "paused",
        /// The file is complete and in place.
        Completed = "completed",
        /// Stopped by an error it couldn't get past.
        Failed = "failed",
    }
);

impl ItemStatus {
    /// The download is done (completed).
    pub fn is_finished(self) -> bool {
        self == Self::Completed
    }
}

word_enum!(
    /// What a queue does with finished downloads.
    QueueKind, fallback Download {
        /// Finished downloads leave the queue.
        Download = "download",
        /// Finished downloads stay, and each pass checks them for a newer version.
        Sync = "sync",
    }
);

word_enum!(
    /// Where a download's checksum came from, when the user didn't type it.
    ChecksumSource, fallback Server {
        /// A header from the server.
        Server = "server",
        /// A checksum file next to the download (like `file.iso.sha256`).
        ChecksumFile = "checksum-file",
    }
);

/// Stored name of the built-in queue for downloads.
pub const MAIN_QUEUE: &str = "main";
/// Stored name of the built-in queue for synchronization.
pub const SYNC_QUEUE: &str = "sync";

/// How a queue's name is shown. The built-in queues get words.
pub fn queue_display_name(name: &str) -> &str {
    match name {
        MAIN_QUEUE => "Main queue",
        SYNC_QUEUE => "Synchronization",
        n => n,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_queues_get_words() {
        assert_eq!(queue_display_name(MAIN_QUEUE), "Main queue");
        assert_eq!(queue_display_name("Videos"), "Videos");
    }

    #[test]
    fn words_round_trip_and_unknown_falls_back() {
        for s in [
            ItemStatus::Queued,
            ItemStatus::Failed,
            ItemStatus::Completed,
        ] {
            assert_eq!(ItemStatus::parse(s.as_str()), s);
        }
        assert_eq!(ItemStatus::parse("from-the-future"), ItemStatus::Queued);
        assert_eq!(QueueKind::parse("sync"), QueueKind::Sync);
        assert_eq!(
            serde_json::to_string(&ChecksumSource::ChecksumFile)
                .ok()
                .as_deref(),
            Some("\"checksum-file\"")
        );
    }
}
