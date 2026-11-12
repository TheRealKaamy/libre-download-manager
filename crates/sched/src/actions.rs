//! Completion actions: what to do when a queue or download finishes.
//!
//! Safety rules: programs run with an argument list, never through a shell, so a
//! server-controlled filename can't inject commands. Power actions (shutdown, sleep,
//! hibernate) are never executed directly from here: they are planned with a grace
//! period so the UI can show a countdown with Cancel; the platform layer executes them.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Grace period before any power action, shown as a cancelable countdown.
pub const POWER_GRACE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum CompletionAction {
    OpenFile {
        path: PathBuf,
    },
    /// `[File]` in `args` is replaced by the file path (as one argument).
    RunProgram {
        program: PathBuf,
        args: Vec<String>,
    },
    ExitApp,
    Shutdown {
        force: bool,
    },
    Sleep,
    Hibernate,
}

impl CompletionAction {
    pub fn is_power(&self) -> bool {
        matches!(self, Self::Shutdown { .. } | Self::Sleep | Self::Hibernate)
    }
}

/// What the host should do when a queue finishes naturally.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActionPlan {
    /// Run now (open file, run program, exit app).
    pub immediate: Vec<CompletionAction>,
    /// Run after a cancelable countdown.
    pub power: Option<(CompletionAction, Duration)>,
}

/// Split configured actions into immediate ones and at most one power action.
pub fn plan(actions: &[CompletionAction]) -> ActionPlan {
    let mut p = ActionPlan::default();
    for a in actions {
        if a.is_power() {
            if p.power.is_none() {
                p.power = Some((a.clone(), POWER_GRACE));
            }
        } else {
            p.immediate.push(a.clone());
        }
    }
    p
}

/// Expand `[File]` placeholders. With no arguments at all, the file path is
/// appended (handy for a virus scanner that takes the file as its only argument).
pub fn expand_args(args: &[String], file: Option<&Path>) -> Vec<String> {
    let f = file.map(|p| p.to_string_lossy().into_owned());
    let mut out: Vec<String> = args
        .iter()
        .map(|a| match &f {
            Some(f) => a.replace("[File]", f),
            None => a.clone(),
        })
        .collect();
    if args.is_empty()
        && let Some(f) = f
    {
        out.push(f);
    }
    out
}

/// Start a program without a shell. The caller decides whether to wait.
pub fn run_program(program: &Path, args: &[String], file: Option<&Path>) -> std::io::Result<Child> {
    Command::new(program)
        .args(expand_args(args, file))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// OS power and app actions, implemented by `rdm-platform`. Tests use a recorder.
pub trait SystemActions: Send + Sync {
    fn open(&self, path: &Path) -> std::io::Result<()>;
    fn exit_app(&self);
    fn power(&self, action: &CompletionAction) -> std::io::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_separates_power_actions() {
        let p = plan(&[
            CompletionAction::RunProgram {
                program: "av".into(),
                args: vec![],
            },
            CompletionAction::Shutdown { force: false },
            CompletionAction::Sleep,
        ]);
        assert_eq!(p.immediate.len(), 1);
        assert_eq!(
            p.power,
            Some((CompletionAction::Shutdown { force: false }, POWER_GRACE))
        );
    }

    #[test]
    fn placeholders_are_single_arguments() {
        let f = Path::new("/d/evil; rm -rf ~ .zip");
        assert_eq!(
            expand_args(&["--scan".into(), "[File]".into()], Some(f)),
            vec!["--scan".to_string(), "/d/evil; rm -rf ~ .zip".to_string()]
        );
        assert_eq!(
            expand_args(&[], Some(f)),
            vec!["/d/evil; rm -rf ~ .zip".to_string()]
        );
    }

    #[cfg(unix)]
    #[test]
    fn programs_run_without_a_shell() {
        // `echo` receives the hostile name as one argument; nothing is interpreted.
        let child = run_program(
            Path::new("/bin/echo"),
            &["[File]".into()],
            Some(Path::new("a; false")),
        )
        .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
    }
}
