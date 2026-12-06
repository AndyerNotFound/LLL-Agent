//! Repository map and directory listing.
//!
//! The map is a skim, not a transcript: it walks the workspace with the `ignore`
//! crate, so `.gitignore`, `.ignore` and the usual dependency directories are
//! already filtered, and prints one line per file with its size and the top-level
//! symbols found by a cheap per-language scan.
//!
//! Nothing here reads a file outside the workspace: the walk starts at the
//! canonical root, symlinks are never followed, and every rendered path is the
//! masked form the model already uses.

use super::{Workspace, WorkspaceError, WorkspaceErrorKind};
use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

/// Largest file the symbol scan opens.
const MAX_SYMBOL_FILE_BYTES: u64 = 256 * 1024;

/// Options for one map request.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct MapOptions {
    /// Subdirectory to map, workspace-relative. Empty means the whole workspace.
    pub path: Option<String>,
    /// Maximum directory depth below the start. `1` lists direct children only.
    pub depth: Option<usize>,
    /// Include dot files and dot directories.
    pub hidden: bool,
    /// Include the per-file symbol list.
    pub symbols: bool,
}

/// What one entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MapMode {
    File,
    Directory,
}

/// One rendered entry.
#[derive(Clone, Debug, Serialize)]
pub struct MapEntry {
    /// Model-facing path.
    pub path: String,
    pub kind: MapMode,
    /// Byte size for a file, `0` for a directory.
    pub bytes: u64,
    /// 1-based line count for a text file, `None` when not counted.
    pub lines: Option<usize>,
    pub symbols: Vec<String>,
}

impl MapEntry {
    pub fn render(&self) -> String {
        match self.kind {
            MapMode::Directory => format!("{}/", self.path.trim_end_matches('/')),
            MapMode::File => {
                let mut line = format!("{} ({} B", self.path, self.bytes);
                if let Some(lines) = self.lines {
                    line.push_str(&format!(", {lines} lines"));
                }
                line.push(')');
                if !self.symbols.is_empty() {
                    line.push_str(": ");
                    line.push_str(&self.symbols.join(", "));
                }
                line
            }
        }
    }
}

impl Workspace {
    /// Walk the workspace and collect entries, stopping at `map_max_files`.
    pub fn map(&self, options: &MapOptions) -> Result<Vec<MapEntry>, WorkspaceError> {
        let start = match options.path.as_deref() {
            Some(path) if !path.trim().is_empty() => self.resolve(path)?,
            _ => self.root().to_path_buf(),
        };
        let metadata = fs::metadata(&start).map_err(|_| {
            WorkspaceError::new(
                WorkspaceErrorKind::NotFound,
                "the map path does not exist in the workspace",
            )
        })?;
        if metadata.is_file() {
            return Ok(vec![self.entry_for(&start, options.symbols)?]);
        }
        let mut builder = WalkBuilder::new(&start);
        builder
            .hidden(!options.hidden)
            .follow_links(false)
            .require_git(false)
            .sort_by_file_name(|a, b| a.cmp(b));
        if let Some(depth) = options.depth {
            // The walk is rooted at `start`, so its depth already counts from there.
            builder.max_depth(Some(depth));
        }
        let mut entries = Vec::new();
        for result in builder.build() {
            let entry = match result {
                Ok(entry) => entry,
                Err(_) => continue,
            };
            if entry.depth() == 0 {
                continue;
            }
            let Some(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                entries.push(MapEntry {
                    path: self.display(entry.path()),
                    kind: MapMode::Directory,
                    bytes: 0,
                    lines: None,
                    symbols: Vec::new(),
                });
            } else if file_type.is_file() {
                entries.push(self.entry_for(entry.path(), options.symbols)?);
            }
            if entries.len() >= self.map_max_files() {
                break;
            }
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(entries)
    }

    fn entry_for(&self, path: &Path, want_symbols: bool) -> Result<MapEntry, WorkspaceError> {
        let metadata =
            fs::metadata(path).map_err(|_| WorkspaceError::io("reading file metadata"))?;
        let bytes = metadata.len();
        let mut lines = None;
        let mut symbols = Vec::new();
        if bytes <= MAX_SYMBOL_FILE_BYTES {
            if let Ok(text) = fs::read_to_string(path) {
                lines = Some(text.lines().count());
                if want_symbols {
                    symbols = top_level_symbols(path, &text);
                }
            }
        }
        Ok(MapEntry {
            path: self.display(path),
            kind: MapMode::File,
            bytes,
            lines,
            symbols,
        })
    }
}

/// Cheap per-language scan for top-level declarations.
///
/// The goal is orientation, not parsing: a line that starts at column zero with a
/// declaration keyword is a symbol, and anything indented is treated as a body.
pub fn top_level_symbols(path: &Path, text: &str) -> Vec<String> {
    let language = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let keywords: &[&str] = match language.as_str() {
        "rs" => &[
            "pub fn",
            "fn",
            "pub struct",
            "struct",
            "pub enum",
            "enum",
            "impl",
            "pub trait",
            "trait",
            "mod",
        ],
        "kt" | "kts" => &[
            "fun",
            "class",
            "object",
            "interface",
            "enum class",
            "data class",
            "sealed class",
        ],
        "java" => &["class", "interface", "enum", "record"],
        "ts" | "tsx" | "js" | "jsx" => &[
            "export function",
            "function",
            "export class",
            "class",
            "export const",
            "export interface",
            "interface",
        ],
        "py" => &["def", "class", "async def"],
        "go" => &["func", "type"],
        _ => &[],
    };
    if keywords.is_empty() {
        return Vec::new();
    }
    let mut symbols = Vec::new();
    for line in text.lines() {
        if symbols.len() >= 12 {
            break;
        }
        if line.starts_with([' ', '\t', '}', ')', '#', '/']) {
            continue;
        }
        let trimmed = line.trim_end();
        let Some(keyword) = keywords
            .iter()
            .find(|keyword| trimmed.starts_with(*keyword))
        else {
            continue;
        };
        let name = trimmed[keyword.len()..]
            .trim_start()
            .split(|c: char| {
                c.is_whitespace() || matches!(c, '(' | '{' | '<' | ':' | ';' | '=' | ',')
            })
            .next()
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let rendered = format!(
            "{} {name}",
            keyword.split_whitespace().last().unwrap_or(keyword)
        );
        if !symbols.contains(&rendered) {
            symbols.push(rendered);
        }
    }
    symbols
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{MaskStyle, WorkspaceConfig, WorkspaceErrorKind};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn workspace(name: &str) -> (PathBuf, Arc<Workspace>) {
        let root = std::env::temp_dir().join(format!(
            "lll-workspace-map-{name}-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        fs::create_dir_all(root.join("src/nested")).expect("create fixture");
        fs::create_dir_all(root.join("target")).expect("create target");
        fs::write(
            root.join("src/lib.rs"),
            "pub fn answer() -> u32 { 42 }\nstruct S;\n",
        )
        .expect("write");
        fs::write(root.join("src/nested/deep.rs"), "fn deep() {}\n").expect("write");
        fs::write(root.join("README.txt"), "text\n").expect("write");
        fs::write(root.join("target/skip.rs"), "fn skipped() {}\n").expect("write");
        fs::write(root.join(".gitignore"), "target/\n").expect("write");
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

    #[test]
    fn a_map_lists_files_with_masked_paths_and_symbols() {
        let (root, workspace) = workspace("list");
        let entries = workspace
            .map(&MapOptions {
                symbols: true,
                ..MapOptions::default()
            })
            .expect("map");
        let rendered: Vec<String> = entries.iter().map(MapEntry::render).collect();
        assert!(rendered.iter().any(|line| line.starts_with("/src/lib.rs")));
        assert!(rendered.iter().any(|line| line.contains("fn answer")));
        assert!(rendered.iter().any(|line| line == "/src/nested/"));
        assert!(!rendered
            .iter()
            .any(|line| line.contains(&root.to_string_lossy().to_string())));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn gitignored_directories_stay_out_of_the_map() {
        let (root, workspace) = workspace("ignored");
        let entries = workspace.map(&MapOptions::default()).expect("map");
        assert!(!entries.iter().any(|entry| entry.path.contains("target")));
        assert!(!entries
            .iter()
            .any(|entry| entry.path.contains(".gitignore")));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn depth_one_lists_only_direct_children() {
        let (root, workspace) = workspace("depth");
        let entries = workspace
            .map(&MapOptions {
                depth: Some(1),
                ..MapOptions::default()
            })
            .expect("map");
        let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert!(paths.contains(&"/src"));
        assert!(!paths.iter().any(|path| path.contains("nested/deep.rs")));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_map_of_one_file_reads_that_file_only() {
        let (root, workspace) = workspace("single");
        let entries = workspace
            .map(&MapOptions {
                path: Some("/README.txt".into()),
                ..MapOptions::default()
            })
            .expect("map");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].lines, Some(1));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_map_cannot_start_outside_the_workspace() {
        let (root, workspace) = workspace("escape");
        let error = workspace
            .map(&MapOptions {
                path: Some("../../etc".into()),
                ..MapOptions::default()
            })
            .unwrap_err();
        assert_eq!(error.kind(), WorkspaceErrorKind::EscapesWorkspace);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn symbol_scan_is_shallow_and_bounded() {
        let text = "pub fn a() {}\nfn b() {}\n    fn nested() {}\nimpl S {\n    fn m() {}\n}\n";
        let symbols = top_level_symbols(Path::new("x.rs"), text);
        assert!(symbols.contains(&"fn a".to_string()));
        assert!(symbols.contains(&"fn b".to_string()));
        assert!(symbols.contains(&"impl S".to_string()));
        assert!(!symbols.iter().any(|symbol| symbol.contains("nested")));
        assert!(top_level_symbols(Path::new("x.md"), "fn a()").is_empty());
    }
}
