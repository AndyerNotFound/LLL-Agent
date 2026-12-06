//! Workspace path jail.
//!
//! The model never receives a host path. When masking is in effect the workspace
//! root is presented as `/` (or `~/`) and every request is mapped back onto the
//! real root. Two independent checks keep the jail closed:
//!
//! * lexical normalization, which rejects any `..` that would climb above the root;
//! * a real-path check on the deepest existing ancestor, which rejects a symlink
//!   that leaves the root even when the lexical path is inside it.
//!
//! Failures never carry a host path: the message names the request the model made,
//! so a masked workspace cannot leak its real location through an error string.

use serde::{Deserialize, Serialize};
use std::error::Error;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Component, Path, PathBuf};

/// How the workspace root is presented to the model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaskStyle {
    /// The root is `/`, so `/src/main.rs` names the workspace copy of that file.
    #[default]
    Root,
    /// The root is `~/`, so `~/src/main.rs` names the same file.
    Home,
}

impl MaskStyle {
    /// Prefix prepended to a workspace-relative path.
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Root => "/",
            Self::Home => "~/",
        }
    }
}

/// Stable classification of a workspace refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceErrorKind {
    InvalidRoot,
    InvalidArgument,
    EscapesWorkspace,
    NotFound,
    NotAFile,
    NotADirectory,
    TooLarge,
    Denied,
    Io,
}

/// A workspace refusal. `Display` prints a redacted, model-facing message.
#[derive(Clone, Debug)]
pub struct WorkspaceError {
    kind: WorkspaceErrorKind,
    message: String,
}

impl WorkspaceError {
    pub fn new(kind: WorkspaceErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn kind(&self) -> WorkspaceErrorKind {
        self.kind
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(WorkspaceErrorKind::InvalidArgument, message)
    }

    pub fn denied(message: impl Into<String>) -> Self {
        Self::new(WorkspaceErrorKind::Denied, message)
    }

    /// The request itself is the only path in the message, never the host root.
    pub fn escapes(requested: &str) -> Self {
        Self::new(
            WorkspaceErrorKind::EscapesWorkspace,
            format!("path escapes the workspace: {requested}"),
        )
    }

    pub fn not_found(requested: &str) -> Self {
        Self::new(
            WorkspaceErrorKind::NotFound,
            format!("no such path in the workspace: {requested}"),
        )
    }

    pub fn io(action: &str) -> Self {
        Self::new(WorkspaceErrorKind::Io, format!("{action} failed"))
    }
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for WorkspaceError {}

/// Lexical and real-path confinement for one workspace root.
#[derive(Clone, Debug)]
pub struct PathGuard {
    root: PathBuf,
    canonical_root: PathBuf,
    mask: MaskStyle,
}

impl PathGuard {
    /// Canonicalize the root once; every later request is checked against it.
    pub fn new(root: &Path, mask: MaskStyle) -> Result<Self, WorkspaceError> {
        let canonical_root = std::fs::canonicalize(root).map_err(|_| {
            WorkspaceError::new(
                WorkspaceErrorKind::InvalidRoot,
                "workspace root is not an accessible directory",
            )
        })?;
        if !canonical_root.is_dir() {
            return Err(WorkspaceError::new(
                WorkspaceErrorKind::InvalidRoot,
                "workspace root is not a directory",
            ));
        }
        Ok(Self {
            root: canonical_root.clone(),
            canonical_root,
            mask,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn mask(&self) -> MaskStyle {
        self.mask
    }

    /// Map a model-supplied path onto a real path inside the root.
    ///
    /// A masked absolute path is workspace-relative by definition, so `/etc/passwd`
    /// names `<root>/etc/passwd`. Without masking an absolute path is taken
    /// literally and must already be inside the root.
    pub fn resolve(&self, requested: &str, masked: bool) -> Result<PathBuf, WorkspaceError> {
        let requested = requested.trim();
        if requested.is_empty() {
            return Err(WorkspaceError::invalid("path must be nonempty"));
        }
        if requested.chars().any(char::is_control) {
            return Err(WorkspaceError::invalid("path contains a control character"));
        }
        let mut rest = requested;
        if masked {
            if let Some(stripped) = rest.strip_prefix(self.mask.prefix()) {
                rest = stripped;
            } else if rest == "~" {
                rest = "";
            }
        } else if Path::new(rest).is_absolute() {
            // Unmasked means the model speaks real paths, so an absolute request is
            // taken literally and only the containment check applies.
            let candidate = Path::new(rest);
            self.verify_inside(candidate, requested)?;
            return Ok(candidate.to_path_buf());
        }
        let mut relative = PathBuf::new();
        for component in Path::new(rest).components() {
            match component {
                Component::RootDir => {}
                Component::Prefix(_) => {
                    return Err(WorkspaceError::invalid(
                        "path must not name a Windows drive or share",
                    ))
                }
                Component::CurDir => {}
                Component::ParentDir => {
                    if !relative.pop() {
                        return Err(WorkspaceError::escapes(requested));
                    }
                }
                Component::Normal(name) => relative.push(name),
            }
        }
        let candidate = self.root.join(relative);
        self.verify_inside(&candidate, requested)?;
        Ok(candidate)
    }

    /// Walk up to the deepest existing ancestor, canonicalize it, and require the
    /// result to stay inside the root. A missing tail is legal: the caller reports
    /// the missing file itself.
    fn verify_inside(&self, candidate: &Path, requested: &str) -> Result<(), WorkspaceError> {
        let mut existing = candidate;
        let mut tail: Vec<&OsStr> = Vec::new();
        loop {
            if let Ok(real) = std::fs::canonicalize(existing) {
                let mut resolved = real;
                for name in tail.iter().rev() {
                    resolved.push(name);
                }
                if resolved.starts_with(&self.canonical_root) {
                    return Ok(());
                }
                return Err(WorkspaceError::escapes(requested));
            }
            let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
                return Err(WorkspaceError::escapes(requested));
            };
            tail.push(name);
            existing = parent;
        }
    }

    /// True when `path` is lexically inside the root.
    pub fn contains(&self, path: &Path) -> bool {
        path.starts_with(&self.root)
    }

    /// Model-facing form of a real path.
    pub fn display(&self, real: &Path, masked: bool) -> String {
        if !masked {
            return real.to_string_lossy().into_owned();
        }
        match real.strip_prefix(&self.root) {
            Ok(relative) if relative.as_os_str().is_empty() => self.mask.prefix().to_string(),
            Ok(relative) => format!(
                "{}{}",
                self.mask.prefix(),
                relative.to_string_lossy().replace('\\', "/")
            ),
            Err(_) => "<outside the workspace>".to_string(),
        }
    }

    /// Workspace-relative form, used for grouping and for map rendering.
    pub fn relative(&self, real: &Path) -> Option<PathBuf> {
        real.strip_prefix(&self.root).ok().map(Path::to_path_buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn guard(name: &str) -> (PathBuf, PathGuard) {
        let root = std::env::temp_dir().join(format!(
            "lll-workspace-path-{name}-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        fs::create_dir_all(root.join("src")).expect("create fixture");
        fs::write(root.join("src/main.rs"), "fn main() {}\n").expect("write fixture");
        let guard = PathGuard::new(&root, MaskStyle::Root).expect("guard");
        // The guard canonicalizes once; the fixture path may still contain a
        // symlinked prefix (macOS `/tmp`), so comparisons use the resolved form.
        let root = guard.root().to_path_buf();
        (root, guard)
    }

    #[test]
    fn masked_absolute_paths_name_the_workspace_root() {
        let (root, guard) = guard("masked");
        assert_eq!(
            guard.resolve("/src/main.rs", true).unwrap(),
            root.join("src/main.rs")
        );
        assert_eq!(
            guard.resolve("src/main.rs", true).unwrap(),
            root.join("src/main.rs")
        );
        assert_eq!(guard.resolve("/", true).unwrap(), root);
        assert_eq!(guard.resolve(".", true).unwrap(), root);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn parent_segments_cannot_climb_above_the_root() {
        let (root, guard) = guard("climb");
        let error = guard.resolve("../etc/passwd", true).unwrap_err();
        assert_eq!(error.kind(), WorkspaceErrorKind::EscapesWorkspace);
        assert!(!error.to_string().contains("lll-workspace-path"));
        // A climb that returns inside the root stays legal.
        assert_eq!(
            guard.resolve("src/../src/main.rs", true).unwrap(),
            root.join("src/main.rs")
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn unmasked_absolute_paths_outside_the_root_are_refused() {
        let (root, guard) = guard("unmasked");
        let error = guard.resolve("/etc/passwd", false).unwrap_err();
        assert_eq!(error.kind(), WorkspaceErrorKind::EscapesWorkspace);
        let inside = root.join("src/main.rs");
        assert_eq!(
            guard.resolve(inside.to_str().unwrap(), false).unwrap(),
            inside
        );
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_root_is_refused() {
        let (root, guard) = guard("symlink");
        let outside = root.parent().expect("parent").join(format!(
            "lll-workspace-outside-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        fs::create_dir_all(&outside).expect("create outside");
        fs::write(outside.join("secret.txt"), "secret\n").expect("write secret");
        let link = root.join("link");
        std::os::unix::fs::symlink(&outside, &link).expect("symlink");
        let error = guard.resolve("/link/secret.txt", true).unwrap_err();
        assert_eq!(error.kind(), WorkspaceErrorKind::EscapesWorkspace);
        let _ = fs::remove_file(link);
        let _ = fs::remove_dir_all(&outside);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn display_masks_and_relative_paths_stay_inside() {
        let (root, guard) = guard("display");
        let real = root.join("src/main.rs");
        assert_eq!(guard.display(&real, true), "/src/main.rs");
        assert_eq!(guard.display(&root, true), "/");
        assert_eq!(
            guard.relative(&real).as_deref(),
            Some(Path::new("src/main.rs"))
        );
        let home = PathGuard::new(&root, MaskStyle::Home).expect("guard");
        assert_eq!(home.display(&real, true), "~/src/main.rs");
        assert_eq!(home.resolve("~/src/main.rs", true).unwrap(), real);
        let _ = fs::remove_dir_all(root);
    }
}
