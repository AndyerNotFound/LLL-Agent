//! Structured text edits and their `+n -m` summary.
//!
//! An edit names its target three different ways, and the tool chooses by what
//! the model supplied:
//!
//! * `line` — replace or delete a 1-based line range;
//! * `field` — replace the first (or the `occurrence`-th) exact occurrence of a
//!   string;
//! * `regex` — replace every match of a pattern, with `$1` style expansions.
//!
//! Every edit is applied to one buffer, in the order given, and the buffer is
//! written once. The returned counts are real added/removed line counts computed
//! from the diff, not a guess from the edit shape, so a `+3 -1` summary means the
//! file grew by two lines.

use super::WorkspaceError;
use regex::Regex;
use serde::{Deserialize, Serialize};

/// One requested change.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    /// 1-based first line, inclusive. Only for `line` edits.
    #[serde(default)]
    pub start_line: Option<usize>,
    /// 1-based last line, inclusive. Defaults to `start_line`.
    #[serde(default)]
    pub end_line: Option<usize>,
    /// Exact text to find. Only for `field` edits.
    #[serde(default)]
    pub field: Option<String>,
    /// Pattern to find. Only for `regex` edits.
    #[serde(default)]
    pub pattern: Option<String>,
    /// Which exact occurrence to replace, 1-based. Defaults to the first.
    #[serde(default)]
    pub occurrence: Option<usize>,
    /// Replacement text. Empty deletes.
    #[serde(default)]
    pub replacement: String,
}

impl Edit {
    /// The kind this edit will be treated as, so the caller can reject a mix.
    pub fn target(&self) -> Result<EditTarget, WorkspaceError> {
        let mut chosen = Vec::new();
        if self.start_line.is_some() || self.end_line.is_some() {
            chosen.push(EditTarget::Line);
        }
        if self.field.is_some() {
            chosen.push(EditTarget::Field);
        }
        if self.pattern.is_some() {
            chosen.push(EditTarget::Regex);
        }
        match chosen.as_slice() {
            [target] => Ok(*target),
            [] => Err(WorkspaceError::invalid(
                "an edit needs `start_line`, `field` or `pattern`",
            )),
            _ => Err(WorkspaceError::invalid(
                "an edit may name only one of `start_line`, `field` or `pattern`",
            )),
        }
    }

    fn first_line(&self) -> Result<usize, WorkspaceError> {
        self.start_line
            .filter(|line| *line > 0)
            .ok_or_else(|| WorkspaceError::invalid("`start_line` must be 1 or greater"))
    }
}

/// Which addressing scheme an edit uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditTarget {
    Line,
    Field,
    Regex,
}

/// What one applied edit changed.
#[derive(Clone, Debug, Serialize)]
pub struct EditOutcome {
    pub target: EditTarget,
    pub added: usize,
    pub removed: usize,
    /// Replacements performed. `0` means the edit matched nothing.
    pub applied: usize,
}

/// Apply `edits` to `text` in order.
///
/// A `field` or `regex` edit that matches nothing is an error rather than a silent
/// no-op: a model that guessed the wrong snippet should learn that before it writes
/// a file that never changed.
pub fn apply_edits(text: &str, edits: &[Edit]) -> Result<(String, Vec<EditOutcome>), WorkspaceError> {
    if edits.is_empty() {
        return Err(WorkspaceError::invalid("no edits were supplied"));
    }
    let mut buffer = text.to_owned();
    let mut outcomes = Vec::with_capacity(edits.len());
    for edit in edits {
        let target = edit.target()?;
        let before = buffer.clone();
        let applied = match target {
            EditTarget::Line => apply_line(&mut buffer, edit)?,
            EditTarget::Field => apply_field(&mut buffer, edit)?,
            EditTarget::Regex => apply_regex(&mut buffer, edit)?,
        };
        if applied == 0 {
            return Err(WorkspaceError::invalid(match target {
                EditTarget::Line => "the line range matched no text",
                EditTarget::Field => "`field` matched no text in the file",
                EditTarget::Regex => "`pattern` matched no text in the file",
            }));
        }
        let (added, removed) = line_delta(&before, &buffer);
        outcomes.push(EditOutcome {
            target,
            added,
            removed,
            applied,
        });
    }
    Ok((buffer, outcomes))
}

fn split_lines(text: &str) -> Vec<&str> {
    // `split_inclusive` keeps the trailing newline attached, so a replacement can
    // preserve the file's final-newline convention without a second rule.
    if text.is_empty() {
        return Vec::new();
    }
    text.split_inclusive('\n').collect()
}

fn apply_line(buffer: &mut String, edit: &Edit) -> Result<usize, WorkspaceError> {
    let start = edit.first_line()?;
    let end = edit.end_line.unwrap_or(start);
    if end < start {
        return Err(WorkspaceError::invalid(
            "`end_line` must not be smaller than `start_line`",
        ));
    }
    let lines = split_lines(buffer.as_str());
    if start > lines.len() {
        return Err(WorkspaceError::invalid(format!(
            "`start_line` {start} is past the last line ({} total)",
            lines.len()
        )));
    }
    let last = end.min(lines.len());
    let mut replacement = edit.replacement.clone();
    if !replacement.is_empty() && !replacement.ends_with('\n') && last < lines.len() {
        // A middle-of-file replacement keeps the following line separate.
        replacement.push('\n');
    }
    let mut out = String::with_capacity(buffer.len() + replacement.len());
    for line in &lines[..start - 1] {
        out.push_str(line);
    }
    out.push_str(&replacement);
    for line in &lines[last..] {
        out.push_str(line);
    }
    *buffer = out;
    Ok(1)
}

fn apply_field(buffer: &mut String, edit: &Edit) -> Result<usize, WorkspaceError> {
    let field = edit
        .field
        .as_deref()
        .filter(|field| !field.is_empty())
        .ok_or_else(|| WorkspaceError::invalid("`field` must not be empty"))?;
    let occurrence = edit.occurrence.unwrap_or(1);
    if occurrence == 0 {
        return Err(WorkspaceError::invalid("`occurrence` must be 1 or greater"));
    }
    let mut from = 0;
    let mut found = 0;
    let mut target = None;
    loop {
        let Some(offset) = buffer[from..].find(field) else {
            break;
        };
        found += 1;
        let at = from + offset;
        if found == occurrence {
            target = Some(at);
            break;
        }
        from = at + field.len();
    }
    let Some(at) = target else {
        return Ok(0);
    };
    buffer.replace_range(at..at + field.len(), &edit.replacement);
    Ok(1)
}

fn apply_regex(buffer: &mut String, edit: &Edit) -> Result<usize, WorkspaceError> {
    let pattern = edit
        .pattern
        .as_deref()
        .filter(|pattern| !pattern.is_empty())
        .ok_or_else(|| WorkspaceError::invalid("`pattern` must not be empty"))?;
    let regex = Regex::new(pattern)
        .map_err(|_| WorkspaceError::invalid("`pattern` is not a valid regular expression"))?;
    let applied = regex.find_iter(buffer.as_str()).count();
    if applied == 0 {
        return Ok(0);
    }
    let replaced = regex
        .replace_all(buffer.as_str(), edit.replacement.as_str())
        .into_owned();
    *buffer = replaced;
    Ok(applied)
}

/// Real added/removed line counts between two versions of a file.
///
/// A shared prefix and suffix are skipped, and the remaining middle is compared
/// line by line. That is exact for the common edit shapes (an insertion, a
/// deletion, or a same-size replacement) and never overstates the change.
pub fn line_delta(before: &str, after: &str) -> (usize, usize) {
    if before == after {
        return (0, 0);
    }
    let old = split_lines(before);
    let new = split_lines(after);
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old.len() - prefix
        && suffix < new.len() - prefix
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let removed = old.len() - prefix - suffix;
    let added = new.len() - prefix - suffix;
    (added, removed)
}

/// Render the `+n -m` summary a model sees next to each edit.
pub fn render_outcome(outcome: &EditOutcome) -> String {
    format!(
        "{:?} +{} -{} ({} replacement{})",
        outcome.target,
        outcome.added,
        outcome.removed,
        outcome.applied,
        if outcome.applied == 1 { "" } else { "s" }
    )
    .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(start: usize, end: Option<usize>, replacement: &str) -> Edit {
        Edit {
            start_line: Some(start),
            end_line: end,
            field: None,
            pattern: None,
            occurrence: None,
            replacement: replacement.into(),
        }
    }

    fn field(text: &str, occurrence: Option<usize>, replacement: &str) -> Edit {
        Edit {
            start_line: None,
            end_line: None,
            field: Some(text.into()),
            pattern: None,
            occurrence,
            replacement: replacement.into(),
        }
    }

    fn regex(pattern: &str, replacement: &str) -> Edit {
        Edit {
            start_line: None,
            end_line: None,
            field: None,
            pattern: Some(pattern.into()),
            occurrence: None,
            replacement: replacement.into(),
        }
    }

    const FILE: &str = "alpha\nbeta\ngamma\ndelta\n";

    #[test]
    fn a_line_edit_replaces_one_line_and_reports_growth() {
        let (text, outcomes) = apply_edits(FILE, &[line(2, None, "BETA\nextra")]).unwrap();
        assert_eq!(text, "alpha\nBETA\nextra\ngamma\ndelta\n");
        assert_eq!(outcomes[0].added, 2);
        assert_eq!(outcomes[0].removed, 1);
        assert_eq!(render_outcome(&outcomes[0]), "line +2 -1 (1 replacement)");
    }

    #[test]
    fn a_line_range_can_be_deleted_by_an_empty_replacement() {
        let (text, outcomes) = apply_edits(FILE, &[line(2, Some(3), "")]).unwrap();
        assert_eq!(text, "alpha\ndelta\n");
        assert_eq!(outcomes[0].added, 0);
        assert_eq!(outcomes[0].removed, 2);
    }

    #[test]
    fn a_field_edit_honors_the_occurrence_number() {
        let source = "let x = 1;\nlet y = 1;\n";
        let (text, outcomes) = apply_edits(source, &[field("= 1;", Some(2), "= 2;")]).unwrap();
        assert_eq!(text, "let x = 1;\nlet y = 2;\n");
        assert_eq!(outcomes[0].applied, 1);
        let error = apply_edits(source, &[field("= 9;", None, "= 2;")]).unwrap_err();
        assert!(error.to_string().contains("matched no text"));
    }

    #[test]
    fn a_regex_edit_replaces_every_match_and_expands_groups() {
        let source = "fn one() {}\nfn two() {}\n";
        let (text, outcomes) =
            apply_edits(source, &[regex(r"fn (\w+)\(\)", "pub fn $1()")]).unwrap();
        assert_eq!(text, "pub fn one() {}\npub fn two() {}\n");
        assert_eq!(outcomes[0].applied, 2);
        assert!(apply_edits(source, &[regex("(", "x")]).is_err());
    }

    #[test]
    fn edits_apply_in_order_and_an_impossible_range_is_rejected() {
        let (text, _) = apply_edits(
            FILE,
            &[field("beta", None, "B"), regex("(?m)^B$", "beta!")],
        )
        .unwrap();
        assert_eq!(text, "alpha\nbeta!\ngamma\ndelta\n");
        assert!(apply_edits(FILE, &[line(9, None, "x")]).is_err());
        assert!(apply_edits(FILE, &[line(3, Some(2), "x")]).is_err());
        assert!(apply_edits(FILE, &[]).is_err());
    }

    #[test]
    fn an_edit_must_name_exactly_one_addressing_scheme() {
        let mixed = Edit {
            start_line: Some(1),
            field: Some("a".into()),
            ..line(1, None, "b")
        };
        assert!(mixed.target().is_err());
        let empty = Edit {
            start_line: None,
            end_line: None,
            field: None,
            pattern: None,
            occurrence: None,
            replacement: String::new(),
        };
        assert!(empty.target().is_err());
        assert_eq!(line(1, None, "x").target().unwrap(), EditTarget::Line);
        assert_eq!(field("a", None, "b").target().unwrap(), EditTarget::Field);
        assert_eq!(regex("a", "b").target().unwrap(), EditTarget::Regex);
    }

    #[test]
    fn a_pure_insertion_and_a_pure_deletion_have_exact_counts() {
        assert_eq!(line_delta("a\nb\n", "a\nb\nc\n"), (1, 0));
        assert_eq!(line_delta("a\nb\nc\n", "a\nc\n"), (0, 1));
        assert_eq!(line_delta("same\n", "same\n"), (0, 0));
        assert_eq!(line_delta("a\nb\nc\nd\n", "a\nX\nc\nd\n"), (1, 1));
    }
}
