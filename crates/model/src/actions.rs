//! What to do when a queue or a download finishes.
//!
//! A queue keeps a list of [`CompletionAction`]s. At most one of them is a
//! "when done" choice ([`WhenDone`]): quit rdm, or a power action. The rest
//! are programs to run.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// One thing to do when a queue finishes. Stored as JSON in the catalog with
/// these words, so renaming a variant needs a migration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum CompletionAction {
    /// Open a file with its default program.
    OpenFile {
        /// The file.
        path: PathBuf,
    },
    /// `[File]` in `args` is replaced by the file path (as one argument).
    RunProgram {
        /// The program, run without a shell.
        program: PathBuf,
        /// Its arguments.
        args: Vec<String>,
    },
    /// Quit rdm.
    ExitApp,
    /// Shut the computer down.
    Shutdown {
        /// Even if programs try to delay it.
        force: bool,
    },
    /// Put the computer to sleep.
    Sleep,
    /// Hibernate the computer.
    Hibernate,
}

impl CompletionAction {
    /// Shut down, sleep or hibernate.
    pub fn is_power(&self) -> bool {
        matches!(self, Self::Shutdown { .. } | Self::Sleep | Self::Hibernate)
    }

    /// The "when done" choice this action stands for, if it is one.
    pub fn when_done(&self) -> Option<WhenDone> {
        match self {
            Self::ExitApp => Some(WhenDone::Exit),
            Self::Sleep => Some(WhenDone::Sleep),
            Self::Hibernate => Some(WhenDone::Hibernate),
            Self::Shutdown { force: false } => Some(WhenDone::Shutdown),
            Self::Shutdown { force: true } => Some(WhenDone::ForceShutdown),
            Self::OpenFile { .. } | Self::RunProgram { .. } => None,
        }
    }
}

/// The one-at-a-time action after a queue or a download finishes. Power
/// actions run after a countdown the user can cancel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhenDone {
    /// Quit rdm (downloads are paused first).
    Exit,
    /// Put the computer to sleep.
    Sleep,
    /// Hibernate the computer.
    Hibernate,
    /// Shut the computer down.
    Shutdown,
    /// Shut down even if programs try to delay it.
    ForceShutdown,
}

impl WhenDone {
    /// Every choice, in the order menus list them.
    pub const ALL: [Self; 5] = [
        Self::Exit,
        Self::Sleep,
        Self::Hibernate,
        Self::Shutdown,
        Self::ForceShutdown,
    ];

    /// Shut down, sleep or hibernate (not Exit).
    pub fn is_power(self) -> bool {
        self != Self::Exit
    }

    /// The queue action that stands for this choice.
    pub fn action(self) -> CompletionAction {
        match self {
            Self::Exit => CompletionAction::ExitApp,
            Self::Sleep => CompletionAction::Sleep,
            Self::Hibernate => CompletionAction::Hibernate,
            Self::Shutdown => CompletionAction::Shutdown { force: false },
            Self::ForceShutdown => CompletionAction::Shutdown { force: true },
        }
    }
}

/// The "when done" choice in a queue's actions. A power action wins over
/// quitting, since quitting first would stop the power action from running.
pub fn when_done_of(actions: &[CompletionAction]) -> Option<WhenDone> {
    let mut found = None;
    for w in actions.iter().filter_map(CompletionAction::when_done) {
        if w.is_power() {
            return Some(w);
        }
        found = Some(w);
    }
    found
}

/// `actions` with its "when done" choice set to `choice` (or removed when it
/// is `None`). Programs to run are kept, in order.
pub fn with_when_done(
    actions: &[CompletionAction],
    choice: Option<WhenDone>,
) -> Vec<CompletionAction> {
    actions
        .iter()
        .filter(|a| a.when_done().is_none())
        .cloned()
        .chain(choice.map(WhenDone::action))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prog() -> CompletionAction {
        CompletionAction::RunProgram {
            program: "/bin/true".into(),
            args: vec!["[File]".into()],
        }
    }

    #[test]
    fn stored_words_stay_the_same() {
        let v = serde_json::to_value([
            CompletionAction::ExitApp,
            CompletionAction::Shutdown { force: true },
            CompletionAction::Sleep,
        ])
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!([
                {"kind": "exit_app"},
                {"kind": "shutdown", "force": true},
                {"kind": "sleep"},
            ])
        );
        assert_eq!(
            serde_json::to_value(WhenDone::ForceShutdown).unwrap(),
            "force_shutdown"
        );
    }

    #[test]
    fn every_choice_maps_back_to_itself() {
        for w in WhenDone::ALL {
            assert_eq!(w.action().when_done(), Some(w));
        }
        assert_eq!(prog().when_done(), None);
    }

    #[test]
    fn power_wins_over_exit() {
        let a = [
            CompletionAction::ExitApp,
            prog(),
            CompletionAction::Hibernate,
        ];
        assert_eq!(when_done_of(&a), Some(WhenDone::Hibernate));
        assert_eq!(when_done_of(&a[..2]), Some(WhenDone::Exit));
        assert_eq!(when_done_of(&a[1..2]), None);
    }

    #[test]
    fn setting_the_choice_keeps_programs() {
        let a = [CompletionAction::ExitApp, prog(), CompletionAction::Sleep];
        assert_eq!(
            with_when_done(&a, Some(WhenDone::Shutdown)),
            vec![prog(), CompletionAction::Shutdown { force: false }]
        );
        assert_eq!(with_when_done(&a, None), vec![prog()]);
        for w in WhenDone::ALL {
            let v = with_when_done(&a, Some(w));
            assert_eq!(when_done_of(&v), Some(w));
            assert_eq!(v[0], prog());
            assert_eq!(v.len(), 2);
        }
    }
}
