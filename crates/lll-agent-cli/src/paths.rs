//! Filesystem roots for LLL-Agent runtime data.
//!
//! The single application root is `<user home>/.lllwa` (resolved from
//! [`directories::BaseDirs::home_dir`], never from XDG config/data locations).
//! Configuration and runtime data intentionally share that same root; derived
//! child locations are `resources/` and `tmp/` below it. No configuration file
//! format, loader, or file name is defined here.
//!
//! Directories created by this module are new-only: existing files and
//! directories are never chmod-ed, deleted, migrated or replaced, and there is
//! no fallback to the system temporary directory or the current directory.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Fixed application directory name below the user's home directory.
const APP_DIR_NAME: &str = ".lllwa";

/// Resolved LLL-Agent directory layout.
#[derive(Clone, Debug)]
pub struct AppPaths {
    /// Application root (`<user home>/.lllwa`); user-selected symlinks are preserved.
    home: PathBuf,
}

impl AppPaths {
    /// Discover the layout from the current user's home directory.
    ///
    /// Only the home directory of the current user is consulted; XDG config and
    /// data locations are ignored on purpose.
    pub fn discover() -> io::Result<Self> {
        let base = directories::BaseDirs::new().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "user home directory is not available",
            )
        })?;
        Self::from_home(base.home_dir())
    }

    /// Resolve the layout from an explicit user home directory.
    ///
    /// The home directory must be a non-empty, absolute, existing directory; it
    /// is not created here. Nothing else is written until [`AppPaths::scratch`]
    /// is called.
    pub fn from_home(home: &Path) -> io::Result<Self> {
        if home.as_os_str().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "home directory path is empty",
            ));
        }
        if !home.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "home directory path is not absolute",
            ));
        }
        let metadata = fs::metadata(home)?;
        if !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "home directory path is not a directory",
            ));
        }
        Ok(Self {
            home: home.join(APP_DIR_NAME),
        })
    }

    /// Application root: configuration and runtime data root.
    pub fn root(&self) -> &Path {
        &self.home
    }

    /// Configuration directory; identical to the application root.
    pub fn config_dir(&self) -> &Path {
        self.root()
    }

    /// Runtime data directory; identical to the application root.
    pub fn data_dir(&self) -> &Path {
        self.root()
    }

    /// Directory holding bundled resources and tool assets.
    pub fn resources_dir(&self) -> PathBuf {
        self.root().join("resources")
    }

    /// Directory holding temporary command scratch data.
    pub fn temp_dir(&self) -> PathBuf {
        self.root().join("tmp")
    }

    /// Create a private scratch directory below [`AppPaths::temp_dir`].
    ///
    /// The application root, `resources/` and `tmp/` are created if missing
    /// (mode `0700` for newly created entries on Unix). Existing entries are
    /// left untouched. The returned [`tempfile::TempDir`] removes the scratch
    /// directory again when dropped.
    pub fn scratch(&self, prefix: &str) -> io::Result<tempfile::TempDir> {
        create_private_dir(self.root())?;
        create_private_dir(&self.resources_dir())?;
        create_private_dir(&self.temp_dir())?;
        tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(self.temp_dir())
    }
}

/// Create `path` and missing parents without touching existing entries.
///
/// Newly created directories are restricted to the owner (`0700`) on Unix;
/// directories that already exist keep their current permissions.
#[cfg(unix)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(path)
}

#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)
}

#[cfg(test)]
mod tests {
    use super::AppPaths;
    use std::{fs, path::Path};

    /// Build a layout rooted in a throwaway home; no global environment or cwd
    /// changes and no writes to the real home directory.
    fn layout() -> (tempfile::TempDir, AppPaths) {
        let home = tempfile::tempdir().expect("temporary home");
        let paths = AppPaths::from_home(home.path()).expect("layout for temporary home");
        (home, paths)
    }

    #[test]
    fn root_config_and_data_are_the_same_app_root() {
        let (home, paths) = layout();
        let expected = home.path().join(".lllwa");
        assert_eq!(paths.root(), expected.as_path());
        assert_eq!(paths.config_dir(), expected.as_path());
        assert_eq!(paths.data_dir(), expected.as_path());
        assert!(paths.root().ends_with(".lllwa"));
    }

    #[test]
    fn resources_and_temp_are_children_of_the_app_root() {
        let (_home, paths) = layout();
        assert_eq!(paths.resources_dir(), paths.root().join("resources"));
        assert_eq!(paths.temp_dir(), paths.root().join("tmp"));
        assert_eq!(paths.resources_dir().parent(), Some(paths.root()));
        assert_eq!(paths.temp_dir().parent(), Some(paths.root()));
    }

    #[test]
    fn rejects_empty_relative_and_missing_home_paths() {
        assert!(AppPaths::from_home(Path::new("")).is_err());
        assert!(AppPaths::from_home(Path::new("relative/home")).is_err());
        assert!(AppPaths::from_home(Path::new("./home")).is_err());

        let home = tempfile::tempdir().expect("temporary home");
        let missing = home.path().join("does-not-exist");
        assert!(AppPaths::from_home(&missing).is_err());
        assert!(!missing.exists(), "rejected home must not be created");
    }

    #[test]
    fn rejects_home_path_that_is_a_file() {
        let home = tempfile::tempdir().expect("temporary home");
        let file = home.path().join("file-home");
        fs::write(&file, b"not a directory").expect("write file");
        assert!(AppPaths::from_home(&file).is_err());
    }

    #[test]
    fn scratch_lives_in_app_temp_dir_and_is_removed_on_drop() {
        let (home, paths) = layout();
        let scratch = paths.scratch("lll-agent-test").expect("scratch directory");
        let scratch_path = scratch.path().to_path_buf();

        assert!(scratch_path.starts_with(paths.temp_dir()));
        assert!(scratch_path.starts_with(home.path()));
        assert!(paths.root().is_dir());
        assert!(paths.resources_dir().is_dir());
        assert!(paths.temp_dir().is_dir());

        drop(scratch);
        assert!(!scratch_path.exists());
    }

    #[test]
    fn existing_data_is_preserved() {
        let (home, paths) = layout();
        let sentinel = b"sentinel: user data must survive\n";
        fs::create_dir_all(paths.root()).expect("create app root");
        let sentinel_path = paths.config_dir().join("sentinel.dat");
        fs::write(&sentinel_path, sentinel).expect("write sentinel");

        let scratch = paths
            .scratch("lll-agent-preserve")
            .expect("scratch directory");
        drop(scratch);

        assert_eq!(fs::read(&sentinel_path).expect("read sentinel"), sentinel);
        assert_eq!(
            fs::read_dir(paths.root())
                .expect("list app root")
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name() != "resources" && entry.file_name() != "tmp")
                .count(),
            1,
            "no unexpected entries may appear in the existing app root"
        );
        assert!(sentinel_path.starts_with(home.path()));
    }

    #[test]
    fn blocked_app_root_fails_without_fallback_outside_home() {
        let home = tempfile::tempdir().expect("temporary home");
        let paths = AppPaths::from_home(home.path()).expect("layout");
        fs::write(paths.root(), b"blocking file").expect("block app root with a file");

        assert!(
            paths.scratch("lll-agent-blocked").is_err(),
            "a regular file in place of the app root must be an error"
        );
        assert!(paths.root().is_file(), "existing file must stay untouched");
        assert!(!paths.resources_dir().exists());
        assert!(!paths.temp_dir().exists());

        let entries = fs::read_dir(home.path())
            .expect("list home")
            .filter_map(Result::ok)
            .count();
        assert_eq!(entries, 1, "nothing may be created outside the app root");
    }

    #[cfg(unix)]
    #[test]
    fn new_directories_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let (_home, paths) = layout();
        let scratch = paths.scratch("lll-agent-perms").expect("scratch directory");
        for dir in [
            paths.root(),
            paths.resources_dir().as_path(),
            paths.temp_dir().as_path(),
        ] {
            let mode = fs::metadata(dir).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "unexpected mode {mode:o}");
        }
        assert!(scratch.path().is_dir());
    }

    #[test]
    fn discover_uses_the_user_home_directory() {
        match AppPaths::discover() {
            Ok(paths) => {
                assert!(paths.root().ends_with(".lllwa"));
                assert_eq!(paths.root(), paths.data_dir());
                assert_eq!(paths.root(), paths.config_dir());
            }
            // A sandbox without a home directory must fail cleanly instead of
            // falling back to another location.
            Err(error) => {
                assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
            }
        }
    }
}
