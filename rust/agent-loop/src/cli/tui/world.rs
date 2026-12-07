//! What the interface knows about the session, and what it is told back.
//!
//! [`World`] is a value, not a handle. The interface reads it and never reaches
//! into the agent, so a stale copy can only cost a missing completion or an
//! outdated header — never a wrong write, a wrong approval or a lost message.
//!
//! [`Report`] is the answer to a `/command`: one titled block in the transcript,
//! the same shape whether the command was informational (`/tools`) or a failure
//! (`/model typo`).
//!
//! # Where a `World` comes from
//!
//! The worker publishes one at startup and after every command that changes the
//! session, and the driver seeds the first frame from the shared runtime. Both
//! sources describe the same session; the worker's copy is the one that also
//! knows the workspace root and the file index, because those are not part of
//! the runtime.

/// A snapshot of the session, for completion and for the header line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct World {
    /// The selected route, or the upstream model name for a single endpoint.
    pub model: String,
    /// Routes this client can switch to. Empty means the model is fixed.
    pub routes: Vec<String>,
    /// Registered tool names, sorted by the registry.
    pub tools: Vec<String>,
    /// Workspace root as a filesystem path, when the run has one.
    pub workspace: Option<String>,
    pub session: String,
    pub agent: String,
    pub conversation: String,
    /// Workspace-relative file paths, `/`-separated, for `@` completion.
    pub files: Vec<String>,
}

impl World {
    /// The model name, or a placeholder before anything has been reported.
    ///
    /// A header that reads `· ·` because a field is still empty looks broken;
    /// naming the gap says the session is still starting.
    pub fn model_name(&self) -> &str {
        if self.model.is_empty() {
            "unknown model"
        } else {
            &self.model
        }
    }
}

/// The result of one `/command`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub title: String,
    /// Body lines, already indented by the caller where that reads better.
    pub lines: Vec<String>,
    /// Whether the command failed, which draws the block as an error.
    pub failed: bool,
}

impl Report {
    pub fn info(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            lines: Vec::new(),
            failed: false,
        }
    }

    pub fn failure(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            lines: Vec::new(),
            failed: true,
        }
    }

    pub fn with_lines(mut self, lines: Vec<String>) -> Self {
        self.lines = lines;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreported_model_is_named_rather_than_left_blank() {
        assert_eq!(World::default().model_name(), "unknown model");
    }

    #[test]
    fn a_reported_model_is_returned_unchanged() {
        let world = World {
            model: "fast".into(),
            ..World::default()
        };
        assert_eq!(world.model_name(), "fast");
    }

    #[test]
    fn a_report_carries_a_title_body_and_outcome() {
        let report = Report::info("tools").with_lines(vec!["  calc".into()]);
        assert_eq!(report.title, "tools");
        assert_eq!(report.lines, vec!["  calc".to_owned()]);
        assert!(!report.failed);
        assert!(Report::failure("boom").failed);
    }
}
