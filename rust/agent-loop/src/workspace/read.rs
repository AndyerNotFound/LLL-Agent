//! Reading files through the workspace jail.
//!
//! A read names a path and then chooses one of three shapes:
//!
//! * nothing — the whole file;
//! * `start_line` / `end_line` — one 1-based slice;
//! * `search` or `field` — the lines that contain a pattern or an exact string,
//!   with a small window of context around each hit.
//!
//! Every returned path is the masked form and every returned byte came from inside
//! the root. A file above `max_read_bytes` is refused rather than truncated: a model
//! that silently receives half a file will edit the wrong line.

use super::{Workspace, WorkspaceError, WorkspaceErrorKind};
use serde::{Deserialize, Serialize};
use std::fs;

/// Lines of context shown around a search hit.
const SEARCH_CONTEXT: usize = 2;
/// Most hits one search returns.
const MAX_HITS: usize = 200;

/// Options for one read.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReadOptions {
    /// File to read, workspace-relative.
    pub path: String,
    /// 1-based first line. Defaults to the first line.
    pub start_line: Option<usize>,
    /// 1-based last line, inclusive. Defaults to the last line.
    pub end_line: Option<usize>,
    /// Regular expression; the matching lines are returned.
    pub search: Option<String>,
    /// Exact substring; the matching lines are returned.
    pub field: Option<String>,
    /// Case-insensitive search. Applies to `search` only.
    pub ignore_case: bool,
}

/// What one read produced.
#[derive(Clone, Debug, Serialize)]
pub struct ReadOutcome {
    /// Masked path.
    pub path: String,
    /// 1-based line number of the first returned line.
    pub first_line: usize,
    /// 1-based line number of the last returned line.
    pub last_line: usize,
    /// Total lines in the file.
    pub total_lines: usize,
    /// Total bytes in the file.
    pub bytes: u64,
    /// Number of search hits, when a search ran.
    pub hits: Option<usize>,
    /// Rendered text. Line numbers are not included; the header carries the range.
    pub text: String,
}

impl ReadOutcome {
    /// Header line a model sees before the body.
    pub fn header(&self) -> String {
        let mut header = format!(
            "{} (lines {}-{} of {}, {} B",
            self.path, self.first_line, self.last_line, self.total_lines, self.bytes
        );
        if let Some(hits) = self.hits {
            header.push_str(&format!(", {hits} hit{}", if hits == 1 { "" } else { "s" }));
        }
        header.push(')');
        header
    }
}

impl Workspace {
    /// Read one file. `options` decides which shape is used.
    pub fn read(&self, options: &ReadOptions) -> Result<ReadOutcome, WorkspaceError> {
        if options.search.is_some() && options.field.is_some() {
            return Err(WorkspaceError::invalid(
                "a read may use `search` or `field`, not both",
            ));
        }
        let real = self.resolve(&options.path)?;
        let metadata = fs::metadata(&real).map_err(|_| {
            WorkspaceError::new(
                WorkspaceErrorKind::NotFound,
                format!("no such file in the workspace: {}", options.path),
            )
        })?;
        if metadata.is_dir() {
            return Err(WorkspaceError::new(
                WorkspaceErrorKind::NotAFile,
                format!("{} is a directory; use the map tool", options.path),
            ));
        }
        if metadata.len() > self.max_read_bytes() {
            return Err(WorkspaceError::new(
                WorkspaceErrorKind::TooLarge,
                format!(
                    "{} is {} B; the read ceiling is {} B",
                    options.path,
                    metadata.len(),
                    self.max_read_bytes()
                ),
            ));
        }
        let bytes = fs::read(&real).map_err(|_| WorkspaceError::io("reading the file"))?;
        let text = String::from_utf8(bytes).map_err(|_| {
            WorkspaceError::invalid(format!("{} is not UTF-8 text", options.path))
        })?;
        let lines: Vec<&str> = text.lines().collect();
        let total = lines.len();
        let path = self.display(&real);

        if options.search.is_some() || options.field.is_some() {
            return self.search(&path, &lines, metadata.len(), options);
        }
        if total == 0 {
            return Ok(ReadOutcome {
                path,
                first_line: 1,
                last_line: 0,
                total_lines: 0,
                bytes: metadata.len(),
                hits: None,
                text: String::new(),
            });
        }
        let first = options.start_line.unwrap_or(1).max(1);
        if first > total {
            return Err(WorkspaceError::invalid(format!(
                "`start_line` {first} is past the last line ({total} total)"
            )));
        }
        let last = options.end_line.unwrap_or(total).min(total);
        if last < first {
            return Err(WorkspaceError::invalid(
                "`end_line` must not be smaller than `start_line`",
            ));
        }
        Ok(ReadOutcome {
            path,
            first_line: first,
            last_line: last,
            total_lines: total,
            bytes: metadata.len(),
            hits: None,
            text: render(&lines[first - 1..last], first),
        })
    }

    fn search(
        &self,
        path: &str,
        lines: &[&str],
        bytes: u64,
        options: &ReadOptions,
    ) -> Result<ReadOutcome, WorkspaceError> {
        let regex = match options.search.as_deref() {
            Some(pattern) => Some(
                regex::RegexBuilder::new(pattern)
                    .case_insensitive(options.ignore_case)
                    .build()
                    .map_err(|_| {
                        WorkspaceError::invalid("`search` is not a valid regular expression")
                    })?,
            ),
            None => None,
        };
        let field = options.field.as_deref().filter(|field| !field.is_empty());
        if options.field.is_some() && field.is_none() {
            return Err(WorkspaceError::invalid("`field` must not be empty"));
        }
        let hits: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| match (&regex, field) {
                (Some(regex), _) => regex.is_match(line),
                (None, Some(field)) => line.contains(field),
                (None, None) => false,
            })
            .map(|(index, _)| index + 1)
            .take(MAX_HITS)
            .collect();
        if hits.is_empty() {
            return Ok(ReadOutcome {
                path: path.to_string(),
                first_line: 1,
                last_line: 0,
                total_lines: lines.len(),
                bytes,
                hits: Some(0),
                text: String::new(),
            });
        }
        let first = hits[0].saturating_sub(SEARCH_CONTEXT).max(1);
        let last = (hits[hits.len() - 1] + SEARCH_CONTEXT).min(lines.len());
        // A hit list with a wide gap is rendered as separate windows so a distant
        // match does not drag the whole file into the transcript.
        let mut text = String::new();
        let mut previous: Option<usize> = None;
        for hit in &hits {
            let window_start = hit.saturating_sub(SEARCH_CONTEXT).max(1);
            let window_end = (hit + SEARCH_CONTEXT).min(lines.len());
            match previous {
                // The new window overlaps or touches the last one: extend it rather
                // than repeat the shared lines.
                Some(end) if window_start <= end + 1 => {
                    if window_end > end {
                        text.push_str(&render(&lines[end..window_end], end + 1));
                        previous = Some(window_end);
                    }
                }
                Some(_) => {
                    text.push_str("...\n");
                    text.push_str(&render(&lines[window_start - 1..window_end], window_start));
                    previous = Some(window_end);
                }
                None => {
                    text.push_str(&render(&lines[window_start - 1..window_end], window_start));
                    previous = Some(window_end);
                }
            }
        }
        Ok(ReadOutcome {
            path: path.to_string(),
            first_line: first,
            last_line: last,
            total_lines: lines.len(),
            bytes,
            hits: Some(hits.len()),
            text,
        })
    }
}

/// Join a slice back into text, tagging each line with its 1-based number so a
/// model can address the exact line it wants to edit.
fn render(lines: &[&str], first_line: usize) -> String {
    let mut out = String::new();
    for (offset, line) in lines.iter().enumerate() {
        out.push_str(&format!("{:>6}\t{line}\n", first_line + offset));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{MaskStyle, WorkspaceConfig};
    use std::path::PathBuf;
    use std::sync::Arc;

    fn workspace(name: &str, body: &str) -> (PathBuf, Arc<Workspace>) {
        let root = std::env::temp_dir().join(format!(
            "lll-workspace-read-{name}-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        fs::create_dir_all(root.join("src")).expect("create fixture");
        fs::write(root.join("src/main.rs"), body).expect("write fixture");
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

    const BODY: &str = "fn main() {\n    let answer = 42;\n    println!(\"{answer}\");\n}\n\nfn helper() {}\n";

    #[test]
    fn a_plain_read_returns_the_whole_file_with_line_numbers() {
        let (root, workspace) = workspace("whole", BODY);
        let outcome = workspace
            .read(&ReadOptions {
                path: "/src/main.rs".into(),
                ..ReadOptions::default()
            })
            .expect("read");
        assert_eq!(outcome.path, "/src/main.rs");
        assert_eq!(outcome.first_line, 1);
        assert_eq!(outcome.last_line, 6);
        assert_eq!(outcome.total_lines, 6);
        assert!(outcome.text.contains("     1\tfn main() {"));
        assert!(outcome.text.contains("     2\t    let answer = 42;"));
        assert!(outcome.header().starts_with("/src/main.rs (lines 1-6 of 6"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_line_range_returns_only_that_slice() {
        let (root, workspace) = workspace("range", BODY);
        let outcome = workspace
            .read(&ReadOptions {
                path: "src/main.rs".into(),
                start_line: Some(2),
                end_line: Some(3),
                ..ReadOptions::default()
            })
            .expect("read");
        assert_eq!(outcome.first_line, 2);
        assert_eq!(outcome.last_line, 3);
        assert!(!outcome.text.contains("fn main"));
        assert!(outcome.text.contains("println!"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_field_search_returns_hits_with_context() {
        let (root, workspace) = workspace("field", BODY);
        let outcome = workspace
            .read(&ReadOptions {
                path: "/src/main.rs".into(),
                field: Some("answer".into()),
                ..ReadOptions::default()
            })
            .expect("read");
        assert_eq!(outcome.hits, Some(2));
        assert!(outcome.text.contains("let answer"));
        assert!(outcome.text.contains("println!"));
        // Context reaches the neighbouring declaration lines.
        assert!(outcome.text.contains("fn main()"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_regex_search_can_ignore_case_and_reports_no_hits_cleanly() {
        let (root, workspace) = workspace("regex", BODY);
        let outcome = workspace
            .read(&ReadOptions {
                path: "/src/main.rs".into(),
                search: Some("FN ".into()),
                ignore_case: true,
                ..ReadOptions::default()
            })
            .expect("read");
        assert_eq!(outcome.hits, Some(2));
        let none = workspace
            .read(&ReadOptions {
                path: "/src/main.rs".into(),
                field: Some("absent".into()),
                ..ReadOptions::default()
            })
            .expect("read");
        assert_eq!(none.hits, Some(0));
        assert!(none.text.is_empty());
        assert!(workspace
            .read(&ReadOptions {
                path: "/src/main.rs".into(),
                search: Some("(".into()),
                ..ReadOptions::default()
            })
            .is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_read_outside_the_workspace_is_refused() {
        let (root, workspace) = workspace("escape", BODY);
        let error = workspace
            .read(&ReadOptions {
                path: "../../etc/passwd".into(),
                ..ReadOptions::default()
            })
            .unwrap_err();
        assert_eq!(error.kind(), WorkspaceErrorKind::EscapesWorkspace);
        let missing = workspace
            .read(&ReadOptions {
                path: "/nope.txt".into(),
                ..ReadOptions::default()
            })
            .unwrap_err();
        assert_eq!(missing.kind(), WorkspaceErrorKind::NotFound);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_directory_and_an_oversized_file_are_refused() {
        let (root, workspace) = workspace("limits", BODY);
        let error = workspace
            .read(&ReadOptions {
                path: "/src".into(),
                ..ReadOptions::default()
            })
            .unwrap_err();
        assert_eq!(error.kind(), WorkspaceErrorKind::NotAFile);
        let _ = fs::remove_dir_all(root);

        let root = std::env::temp_dir().join(format!(
            "lll-workspace-read-big-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        fs::create_dir_all(&root).expect("create");
        fs::write(root.join("big.txt"), "x".repeat(2048)).expect("write");
        let workspace = Workspace::open(
            WorkspaceConfig {
                root: Some(root.clone()),
                max_read_bytes: 1024,
                ..WorkspaceConfig::default()
            },
            true,
        )
        .expect("open");
        let error = workspace
            .read(&ReadOptions {
                path: "/big.txt".into(),
                ..ReadOptions::default()
            })
            .unwrap_err();
        assert_eq!(error.kind(), WorkspaceErrorKind::TooLarge);
        let _ = fs::remove_dir_all(root);
    }
}
