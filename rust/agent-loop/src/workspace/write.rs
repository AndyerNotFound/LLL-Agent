//! Writing and editing files inside the workspace.
//!
//! A write is one of three shapes, chosen by what the model supplied:
//!
//! * `content` alone — replace the whole file (creating it, and its parent
//!   directories when `create_dirs` is set);
//! * `edits` alone — apply structured edits to the existing file;
//! * `content` then `edits` — write the new body and refine it in one call.
//!
//! Every shape reports real added/removed line counts, so a `+3 -1` answer means
//! the file grew by two lines. The write is atomic: the new body lands in a
//! temporary file next to the target and is renamed over it, so a crash cannot
//! leave a half-written source file behind.

use super::edit::{apply_edits, line_delta, render_outcome, Edit};
use super::{Workspace, WorkspaceError, WorkspaceErrorKind};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::Path;

/// Options for one write.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct WriteOptions {
    /// File to write, workspace-relative.
    pub path: String,
    /// Full replacement body. Omit to edit an existing file only.
    pub content: Option<String>,
    /// Structured edits, applied in order after `content` when both are given.
    pub edits: Vec<Edit>,
    /// Create missing parent directories.
    pub create_dirs: bool,
    /// Require the file to exist. A missing file is then an error, not a create.
    pub must_exist: bool,
}

/// What one write changed.
#[derive(Clone, Debug, Serialize)]
pub struct WriteOutcome {
    /// Masked path.
    pub path: String,
    pub created: bool,
    pub added: usize,
    pub removed: usize,
    pub bytes: u64,
    pub lines: usize,
    /// Per-edit summaries, empty for a whole-file write.
    pub edits: Vec<String>,
}

impl WriteOutcome {
    /// One-line `+n -m` summary.
    pub fn summary(&self) -> String {
        let verb = if self.created { "created" } else { "wrote" };
        format!(
            "{verb} {} +{} -{} ({} B, {} lines)",
            self.path, self.added, self.removed, self.bytes, self.lines
        )
    }
}

impl Workspace {
    /// Apply one write request.
    pub fn write(&self, options: &WriteOptions) -> Result<WriteOutcome, WorkspaceError> {
        if options.content.is_none() && options.edits.is_empty() {
            return Err(WorkspaceError::invalid(
                "a write needs `content`, `edits`, or both",
            ));
        }
        let real = self.resolve(&options.path)?;
        let existed = real.exists();
        if existed && real.is_dir() {
            return Err(WorkspaceError::new(
                WorkspaceErrorKind::NotAFile,
                format!("{} is a directory", options.path),
            ));
        }
        if !existed && options.must_exist {
            return Err(WorkspaceError::new(
                WorkspaceErrorKind::NotFound,
                format!("no such file in the workspace: {}", options.path),
            ));
        }
        if !existed && !options.create_dirs {
            if let Some(parent) = real.parent() {
                if !parent.is_dir() {
                    return Err(WorkspaceError::new(
                        WorkspaceErrorKind::NotFound,
                        format!(
                            "the parent directory of {} does not exist; set `create_dirs`",
                            options.path
                        ),
                    ));
                }
            }
        }
        let before = if existed {
            let bytes = fs::read(&real).map_err(|_| WorkspaceError::io("reading the file"))?;
            String::from_utf8(bytes).map_err(|_| {
                WorkspaceError::invalid(format!("{} is not UTF-8 text", options.path))
            })?
        } else {
            String::new()
        };
        let mut body = match &options.content {
            Some(content) => content.clone(),
            None => before.clone(),
        };
        let mut summaries = Vec::new();
        if !options.edits.is_empty() {
            if !existed && options.content.is_none() {
                return Err(WorkspaceError::new(
                    WorkspaceErrorKind::NotFound,
                    format!(
                        "cannot edit {} because it does not exist; supply `content`",
                        options.path
                    ),
                ));
            }
            let (edited, outcomes) = apply_edits(&body, &options.edits)?;
            body = edited;
            summaries = outcomes.iter().map(render_outcome).collect();
        }
        if body.len() as u64 > self.max_read_bytes() {
            return Err(WorkspaceError::new(
                WorkspaceErrorKind::TooLarge,
                format!(
                    "{} would be {} B; the file ceiling is {} B",
                    options.path,
                    body.len(),
                    self.max_read_bytes()
                ),
            ));
        }
        if let Some(parent) = real.parent() {
            if options.create_dirs && !parent.is_dir() {
                fs::create_dir_all(parent)
                    .map_err(|_| WorkspaceError::io("creating the parent directory"))?;
            }
        }
        write_atomically(&real, body.as_bytes())?;
        let (added, removed) = line_delta(&before, &body);
        Ok(WriteOutcome {
            path: self.display(&real),
            created: !existed,
            added,
            removed,
            bytes: body.len() as u64,
            lines: body.lines().count(),
            edits: summaries,
        })
    }

    /// Apply a batch of edits to one existing file, without a replacement body.
    pub fn edit(&self, path: &str, edits: &[Edit]) -> Result<WriteOutcome, WorkspaceError> {
        self.write(&WriteOptions {
            path: path.to_string(),
            content: None,
            edits: edits.to_vec(),
            create_dirs: false,
            must_exist: true,
        })
    }
}

/// Replace `path` with `bytes` through a sibling temporary file.
///
/// The temporary file lives in the same directory so the final rename stays on one
/// filesystem and is therefore atomic. A failure at any step removes the temporary
/// file, so a refused write leaves the workspace exactly as it was.
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), WorkspaceError> {
    let parent = path.parent().ok_or_else(|| {
        WorkspaceError::new(
            WorkspaceErrorKind::InvalidArgument,
            "the target has no parent directory",
        )
    })?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let temporary = parent.join(format!(".{name}.lll-{:016x}.tmp", fastrand::u64(..)));
    let result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
        return Err(WorkspaceError::io("writing the file"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{MaskStyle, WorkspaceConfig};
    use std::path::PathBuf;
    use std::sync::Arc;

    fn workspace(name: &str) -> (PathBuf, Arc<Workspace>) {
        let root = std::env::temp_dir().join(format!(
            "lll-workspace-write-{name}-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        fs::create_dir_all(root.join("src")).expect("create fixture");
        fs::write(root.join("src/main.rs"), "alpha\nbeta\ngamma\n").expect("write fixture");
        let workspace = Workspace::open(
            WorkspaceConfig {
                root: Some(root.clone()),
                mask: MaskStyle::Root,
                ..WorkspaceConfig::default()
            },
            true,
        )
        .expect("open");
        (root, workspace)
    }

    fn edit(start: usize, replacement: &str) -> Edit {
        Edit {
            start_line: Some(start),
            end_line: None,
            field: None,
            pattern: None,
            occurrence: None,
            replacement: replacement.into(),
        }
    }

    #[test]
    fn a_whole_file_write_replaces_the_body_and_reports_counts() {
        let (root, workspace) = workspace("whole");
        let outcome = workspace
            .write(&WriteOptions {
                path: "/src/main.rs".into(),
                content: Some("one\ntwo\n".into()),
                ..WriteOptions::default()
            })
            .expect("write");
        assert!(!outcome.created);
        assert_eq!(outcome.added, 2);
        assert_eq!(outcome.removed, 3);
        assert_eq!(
            fs::read_to_string(root.join("src/main.rs")).unwrap(),
            "one\ntwo\n"
        );
        assert!(outcome.summary().starts_with("wrote /src/main.rs +2 -3"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_new_file_needs_create_dirs_when_the_parent_is_missing() {
        let (root, workspace) = workspace("create");
        let refused = workspace.write(&WriteOptions {
            path: "/new/deep/file.txt".into(),
            content: Some("x\n".into()),
            ..WriteOptions::default()
        });
        assert_eq!(refused.unwrap_err().kind(), WorkspaceErrorKind::NotFound);
        let outcome = workspace
            .write(&WriteOptions {
                path: "/new/deep/file.txt".into(),
                content: Some("x\n".into()),
                create_dirs: true,
                ..WriteOptions::default()
            })
            .expect("write");
        assert!(outcome.created);
        assert_eq!(
            fs::read_to_string(root.join("new/deep/file.txt")).unwrap(),
            "x\n"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn an_edit_rewrites_one_line_and_reports_the_delta() {
        let (root, workspace) = workspace("edit");
        let outcome = workspace
            .edit("/src/main.rs", &[edit(2, "BETA")])
            .expect("edit");
        assert_eq!(outcome.added, 1);
        assert_eq!(outcome.removed, 1);
        assert_eq!(outcome.edits.len(), 1);
        assert_eq!(
            fs::read_to_string(root.join("src/main.rs")).unwrap(),
            "alpha\nBETA\ngamma\n"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn content_then_edits_refine_one_call() {
        let (root, workspace) = workspace("both");
        let outcome = workspace
            .write(&WriteOptions {
                path: "/src/main.rs".into(),
                content: Some("x\ny\nz\n".into()),
                edits: vec![Edit {
                    start_line: None,
                    end_line: None,
                    field: Some("y".into()),
                    pattern: None,
                    occurrence: None,
                    replacement: "Y".into(),
                }],
                ..WriteOptions::default()
            })
            .expect("write");
        assert_eq!(outcome.edits.len(), 1);
        assert_eq!(
            fs::read_to_string(root.join("src/main.rs")).unwrap(),
            "x\nY\nz\n"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn an_edit_of_a_missing_file_is_refused_without_creating_it() {
        let (root, workspace) = workspace("missing");
        let error = workspace
            .write(&WriteOptions {
                path: "/src/absent.rs".into(),
                edits: vec![edit(1, "x")],
                ..WriteOptions::default()
            })
            .unwrap_err();
        assert_eq!(error.kind(), WorkspaceErrorKind::NotFound);
        assert!(!root.join("src/absent.rs").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_write_outside_the_workspace_is_refused() {
        let (root, workspace) = workspace("escape");
        let error = workspace
            .write(&WriteOptions {
                path: "/../../escape.txt".into(),
                content: Some("x".into()),
                ..WriteOptions::default()
            })
            .unwrap_err();
        assert_eq!(error.kind(), WorkspaceErrorKind::EscapesWorkspace);
        assert!(!root.parent().unwrap().join("escape.txt").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn no_temporary_file_survives_a_successful_write() {
        let (root, workspace) = workspace("temp");
        workspace
            .write(&WriteOptions {
                path: "/src/main.rs".into(),
                content: Some("final\n".into()),
                ..WriteOptions::default()
            })
            .expect("write");
        let names: Vec<String> = fs::read_dir(root.join("src"))
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["main.rs".to_string()]);
        let _ = fs::remove_dir_all(root);
    }
}
