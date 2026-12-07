//! Workspace file references: the index behind `@`, and reading what it names.
//!
//! # What is pure and what is not
//!
//! Ranking ([`candidates`]), parsing ([`references`]) and rendering ([`render`])
//! are pure: they take strings and return strings, so the behaviour of `@` is
//! unit-tested without a filesystem. [`scan`] and [`read`] touch the disk, and
//! both are bounded:
//!
//! * the index stops after [`MAX_FILES`] entries and [`MAX_DEPTH`] levels, and
//!   the `ignore` crate already skips what `.gitignore` names;
//! * a reference is resolved through [`Workspace`], so a path that leaves the
//!   root is refused before a byte is read;
//! * an attachment is capped at [`MAX_FILE_BYTES`], and one message at
//!   [`MAX_TOTAL_BYTES`], so a stray `@` cannot turn a two-line question into a
//!   request the endpoint rejects.
//!
//! # Why references are expanded, not sent as text
//!
//! `@src/main.rs` on its own means nothing to a model that cannot see the file,
//! and the whole point of the syntax is that the user does not have to paste.
//! The message the user typed stays in the transcript; only the prompt carries
//! the file bodies, so a fifty-line attachment does not push the conversation
//! off the screen.

use super::completion::{Candidate, Kind};
use ignore::WalkBuilder;
use lll_agent_loop::workspace::Workspace;
use std::io::Read;
use std::path::Path;

/// Most paths kept in the index.
pub const MAX_FILES: usize = 8192;

/// Deepest directory the index descends into.
pub const MAX_DEPTH: usize = 8;

/// Largest body attached for one reference.
pub const MAX_FILE_BYTES: usize = 32 * 1024;

/// Largest total body attached for one message.
pub const MAX_TOTAL_BYTES: usize = 96 * 1024;

/// Directories whose contents are never a useful reference.
const IGNORED: &[&str] = &[
    "target",
    "node_modules",
    "dist",
    "build",
    "__pycache__",
    ".venv",
    ".gradle",
    ".idea",
];

/// One file body attached to a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    /// The path exactly as the user wrote it after the `@`.
    pub path: String,
    pub content: String,
}

/// Index the workspace, in walk order.
///
/// Hidden entries are skipped: `.git` alone would swamp the index, and a dotfile
/// is rarely what someone means by `@`. Symlinks are not followed, so a link out
/// of the tree cannot pull the rest of the disk in.
pub fn scan(root: &Path, limit: usize) -> Vec<String> {
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(true)
        .follow_links(false)
        .require_git(false)
        .sort_by_file_name(|left, right| left.cmp(right));
    builder.max_depth(Some(MAX_DEPTH));
    let mut files = Vec::new();
    for result in builder.build() {
        let Ok(entry) = result else { continue };
        if entry.depth() == 0 {
            continue;
        }
        let Some(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_file() {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(root) else {
            continue;
        };
        let Some(text) = relative.to_str() else {
            continue;
        };
        // A reference is written with forward slashes on every platform, which
        // is also what the model sees in tool output.
        let normalized = text.replace(std::path::MAIN_SEPARATOR, "/");
        if normalized.split('/').any(|part| IGNORED.contains(&part)) {
            continue;
        }
        files.push(normalized);
        if files.len() >= limit {
            break;
        }
    }
    files
}

/// Rank indexed paths against a reference query.
///
/// A match in the file name wins over a match at the end of the path, which wins
/// over a match anywhere, which wins over a subsequence. Within a rank the index
/// order is kept, so the list is stable across keypresses — a list that reorders
/// while you type is impossible to aim at.
pub fn candidates(files: &[String], query: &str, limit: usize) -> Vec<Candidate> {
    let needle = query.to_lowercase();
    let mut ranked: Vec<(u8, usize)> = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let haystack = file.to_lowercase();
        let score = if needle.is_empty() {
            3
        } else if file_name(&haystack).starts_with(&needle) {
            0
        } else if haystack.ends_with(&needle) {
            1
        } else if haystack.contains(&needle) {
            2
        } else if subsequence(&haystack, &needle) {
            3
        } else {
            continue;
        };
        ranked.push((score, index));
    }
    ranked.sort_by_key(|(score, index)| (*score, *index));
    ranked
        .into_iter()
        .take(limit)
        .map(|(_, index)| {
            let file = &files[index];
            Candidate::new(format!("@{file}"), directory_of(file), Kind::File)
        })
        .collect()
}

/// The `@` references in a message, in order and without repeats.
///
/// A reference has to start a word, or follow an opening bracket or quote: that
/// is what keeps an address such as `me@example.com` from being read as a file
/// called `example.com`. Trailing punctuation is dropped so `see @src/lib.rs.`
/// names a real path.
pub fn references(message: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for word in message.split_whitespace() {
        let Some(index) = word.find('@') else {
            continue;
        };
        let starts_word = index == 0
            || matches!(
                word.as_bytes()[index - 1],
                b'(' | b'[' | b'<' | b'"' | b'\'' | b','
            );
        if !starts_word {
            continue;
        }
        let reference = word[index + 1..].trim_end_matches(|character: char| {
            matches!(character, ',' | '.' | ';' | ':' | ')' | ']' | '"' | '\'')
        });
        if reference.is_empty() || found.iter().any(|seen| seen.as_str() == reference) {
            continue;
        }
        found.push(reference.to_owned());
    }
    found
}

/// Append the attached bodies to a message.
///
/// The delimiters are plain text rather than a Markdown fence: file contents
/// routinely contain backticks, and a fence that a body can close is not a
/// delimiter at all.
pub fn render(message: &str, attachments: &[Attachment]) -> String {
    if attachments.is_empty() {
        return message.to_owned();
    }
    let extra = attachments
        .iter()
        .map(|attachment| attachment.content.len() + attachment.path.len() * 2 + 64)
        .sum::<usize>();
    let mut out = String::with_capacity(message.len() + extra);
    out.push_str(message);
    out.push_str("\n\nThe user attached these files to the message above.\n");
    for attachment in attachments {
        out.push_str("\n=== ");
        out.push_str(&attachment.path);
        out.push_str(" ===\n");
        out.push_str(&attachment.content);
        if !attachment.content.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("=== end of ");
        out.push_str(&attachment.path);
        out.push_str(" ===\n");
    }
    out
}

/// Read one reference inside the workspace.
///
/// `Ok(None)` means the file exists but is not text this program will send: a
/// body with a NUL byte, or bytes that are not UTF-8 after truncation. That is a
/// normal outcome, not an error — the caller reports it as a skipped reference.
pub fn read(
    workspace: &Workspace,
    reference: &str,
    budget: usize,
) -> Result<Option<Attachment>, String> {
    if budget == 0 {
        return Err(format!("@{reference}: attachment budget is used up"));
    }
    let path = workspace
        .resolve(reference)
        .map_err(|_| format!("@{reference}: is not a file inside the workspace"))?;
    let limit = budget.min(MAX_FILE_BYTES);
    let file =
        std::fs::File::open(&path).map_err(|_| format!("@{reference}: could not be opened"))?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| format!("@{reference}: could not be read"))?;
    let truncated = bytes.len() > limit;
    bytes.truncate(limit);
    // A NUL byte means a binary file. Sending it would corrupt the request and
    // telling the model about it is not worth a turn.
    if bytes.contains(&0) {
        return Ok(None);
    }
    let content = match String::from_utf8(bytes) {
        Ok(content) => content,
        Err(error) => {
            if !truncated {
                return Ok(None);
            }
            // A truncation can cut a multi-byte character in half. Drop the
            // partial tail; anything else is genuinely not text.
            let mut bytes = error.into_bytes();
            while !bytes.is_empty() && std::str::from_utf8(&bytes).is_err() {
                bytes.pop();
            }
            match String::from_utf8(bytes) {
                Ok(content) => content,
                Err(_) => return Ok(None),
            }
        }
    };
    let mut content = content;
    if truncated {
        content.push_str(&format!(
            "\n… truncated: only the first {MAX_FILE_BYTES} bytes are shown\n"
        ));
    }
    Ok(Some(Attachment {
        path: reference.to_owned(),
        content,
    }))
}

/// Everything after the last `/`.
fn file_name(path: &str) -> &str {
    match path.rfind('/') {
        Some(index) => &path[index + 1..],
        None => path,
    }
}

/// Everything up to and including the last `/`, or nothing at the root.
fn directory_of(path: &str) -> String {
    match path.rfind('/') {
        Some(index) => path[..=index].to_owned(),
        None => String::new(),
    }
}

/// Whether `needle` appears in `haystack` in order, gaps allowed.
fn subsequence(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let mut remaining = needle.chars();
    let mut wanted = remaining.next();
    for character in haystack.chars() {
        match wanted {
            Some(target) if target == character => wanted = remaining.next(),
            _ => {}
        }
        if wanted.is_none() {
            return true;
        }
    }
    wanted.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lll_agent_loop::workspace::WorkspaceConfig;
    use std::fs;
    use std::path::{Path, PathBuf};

    fn tree() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "lll-agent-files-test-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        fs::create_dir_all(root.join("src/nested")).expect("create tree");
        fs::write(root.join("src/main.rs"), "fn main() {}\n").expect("write main");
        fs::write(root.join("src/nested/lib.rs"), "pub fn answer() {}\n").expect("write lib");
        fs::write(root.join("README.md"), "# hello\n").expect("write readme");
        fs::write(root.join(".hidden.rs"), "fn hidden() {}\n").expect("write hidden");
        fs::create_dir_all(root.join("target/debug")).expect("create target");
        fs::write(root.join("target/debug/artifact"), "x").expect("write artifact");
        root
    }

    fn indexed(root: &Path) -> Vec<String> {
        let files = scan(root, MAX_FILES);
        let _ = fs::remove_dir_all(root);
        files
    }

    #[test]
    fn the_index_skips_hidden_and_build_directories() {
        let root = tree();
        let files = indexed(&root);
        assert!(files.contains(&"src/main.rs".to_owned()), "{files:?}");
        assert!(files.contains(&"src/nested/lib.rs".to_owned()), "{files:?}");
        assert!(
            !files.iter().any(|file| file.contains(".hidden")),
            "{files:?}"
        );
        assert!(
            !files.iter().any(|file| file.starts_with("target/")),
            "{files:?}"
        );
    }

    #[test]
    fn the_index_uses_forward_slashes() {
        let root = tree();
        assert!(indexed(&root).iter().all(|file| !file.contains('\\')));
    }

    #[test]
    fn the_index_stops_at_the_limit() {
        let root = tree();
        let files = scan(&root, 1);
        let _ = fs::remove_dir_all(&root);
        assert_eq!(files.len(), 1);
    }

    fn files() -> Vec<String> {
        vec![
            "src/main.rs".to_owned(),
            "src/model.rs".to_owned(),
            "docs/tui.md".to_owned(),
            "README.md".to_owned(),
        ]
    }

    #[test]
    fn an_empty_query_lists_the_index_in_order() {
        let candidates = candidates(&files(), "", 10);
        assert_eq!(candidates.len(), 4);
        assert_eq!(candidates[0].display, "@src/main.rs");
        assert_eq!(candidates[0].detail, "src/");
    }

    #[test]
    fn a_file_name_match_outranks_a_path_match() {
        let candidates = candidates(&files(), "main", 10);
        assert_eq!(candidates[0].display, "@src/main.rs");
    }

    #[test]
    fn a_path_fragment_matches_the_end_of_a_path() {
        let candidates = candidates(&files(), "docs/", 10);
        assert_eq!(candidates[0].display, "@docs/tui.md");
    }

    #[test]
    fn a_subsequence_matches_an_abbreviation() {
        let candidates = candidates(&files(), "srs", 10);
        assert!(
            candidates
                .iter()
                .any(|candidate| candidate.display == "@src/model.rs"),
            "{candidates:?}"
        );
    }

    #[test]
    fn a_query_that_matches_nothing_yields_no_candidates() {
        assert!(candidates(&files(), "zzz", 10).is_empty());
    }

    #[test]
    fn candidates_are_capped() {
        assert_eq!(candidates(&files(), "", 2).len(), 2);
    }

    #[test]
    fn references_are_found_in_order_without_repeats() {
        let found = references("look at @src/main.rs and @README.md, then @src/main.rs again");
        assert_eq!(found, vec!["src/main.rs", "README.md"]);
    }

    #[test]
    fn trailing_punctuation_is_not_part_of_a_reference() {
        assert_eq!(
            references("see (@docs/tui.md)."),
            vec!["docs/tui.md".to_owned()]
        );
    }

    #[test]
    fn an_address_is_not_a_reference() {
        assert!(references("mail me@example.com").is_empty());
    }

    #[test]
    fn a_bare_at_sign_is_not_a_reference() {
        assert!(references("a lone @ here").is_empty());
    }

    #[test]
    fn rendering_appends_one_block_per_attachment() {
        let attachment = Attachment {
            path: "src/main.rs".into(),
            content: "fn main() {}\n".into(),
        };
        let rendered = render("read this", &[attachment]);
        assert!(rendered.starts_with("read this\n\n"));
        assert!(rendered.contains("=== src/main.rs ===\nfn main() {}\n"));
        assert!(rendered.contains("=== end of src/main.rs ==="));
    }

    #[test]
    fn rendering_without_attachments_returns_the_message_unchanged() {
        assert_eq!(render("plain", &[]), "plain");
    }

    #[test]
    fn a_file_is_read_through_the_workspace_jail() {
        let root = tree();
        let workspace = Workspace::open(
            WorkspaceConfig {
                root: Some(root.clone()),
                ..Default::default()
            },
            false,
        )
        .expect("open workspace");
        let attachment = read(&workspace, "src/main.rs", MAX_TOTAL_BYTES)
            .expect("no error")
            .expect("a text file");
        assert_eq!(attachment.content, "fn main() {}\n");
        assert!(read(&workspace, "../outside", MAX_TOTAL_BYTES).is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_binary_file_is_skipped_rather_than_sent() {
        let root = tree();
        fs::write(root.join("blob.bin"), [0u8, 1, 2, 3]).expect("write blob");
        let workspace = Workspace::open(
            WorkspaceConfig {
                root: Some(root.clone()),
                ..Default::default()
            },
            false,
        )
        .expect("open workspace");
        assert_eq!(read(&workspace, "blob.bin", MAX_TOTAL_BYTES), Ok(None));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_file_larger_than_the_budget_is_truncated_with_a_marker() {
        let root = tree();
        let long = "x".repeat(MAX_FILE_BYTES * 2);
        fs::write(root.join("long.txt"), &long).expect("write long");
        let workspace = Workspace::open(
            WorkspaceConfig {
                root: Some(root.clone()),
                ..Default::default()
            },
            false,
        )
        .expect("open workspace");
        let attachment = read(&workspace, "long.txt", MAX_TOTAL_BYTES)
            .expect("no error")
            .expect("a text file");
        assert!(
            attachment.content.contains("truncated"),
            "{}",
            attachment.content
        );
        assert!(attachment.content.len() < MAX_FILE_BYTES + 200);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn an_attachment_cannot_exceed_the_remaining_budget() {
        let root = tree();
        let workspace = Workspace::open(
            WorkspaceConfig {
                root: Some(root.clone()),
                ..Default::default()
            },
            false,
        )
        .expect("open workspace");
        assert_eq!(
            read(&workspace, "src/main.rs", 0),
            Err("@src/main.rs: attachment budget is used up".into())
        );
        let _ = fs::remove_dir_all(root);
    }
}
