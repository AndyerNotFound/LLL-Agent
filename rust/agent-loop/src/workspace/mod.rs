//! Proot-style workspace confinement for the model-facing file and command tools.
//!
//! One workspace is one directory. Everything the model does — reading, writing,
//! listing, running a command — is expressed relative to that directory, and the
//! host path never reaches the model.
//!
//! # Path masking
//!
//! With masking on, the root is presented as `/` (or `~/`). A model that asks for
//! `/src/main.rs` is served `<root>/src/main.rs`; a model that asks for
//! `../../etc/passwd` is refused, and so is a symlink that points outside the
//! root. See [`PathGuard`] for the two checks that make that hold.
//!
//! Strict security mode forces masking on. A host can also enable it on its own,
//! but it cannot disable it while strict mode is enabled: the stricter of the two
//! settings wins.
//!
//! # Network control
//!
//! Strict security mode also forces the workspace offline. Two layers cooperate:
//!
//! * known network programs and network subcommands (`curl`, `git fetch`,
//!   `cargo install`, ...) are refused unless the operator allowed them;
//! * every child runs with proxy variables pointed at a closed loopback port, so
//!   a proxy-aware client cannot quietly reach out.
//!
//! Neither layer is a kernel sandbox. [`NetworkIsolation::Unshare`] asks the host
//! for `unshare -n` on top of them, and [`SandboxMode::Proot`] runs the child under
//! `proot` with only the workspace bound in.
//!
//! # Commands
//!
//! [`Workspace::run`] is the only way a command starts. Before the child exists the
//! call is matched against the user's rules, so the tool safety module can refuse
//! a program, a substring, or a regular expression. Refusals name the rule and never
//! echo the command line, so a blocked secret stays out of the transcript.

mod edit;
mod map;
mod path;
mod policy;
mod read;
mod run;
mod write;

pub use edit::{apply_edits, line_delta, render_outcome, Edit, EditOutcome, EditTarget};
pub use map::{top_level_symbols, MapEntry, MapMode, MapOptions};
pub use path::{MaskStyle, PathGuard, WorkspaceError, WorkspaceErrorKind};
pub use policy::{
    blocked_network_env, command_line, network_need, program_name, CommandAccess, CommandRule,
    NetworkAccess, NetworkIsolation, SandboxMode,
};
pub use read::{ReadOptions, ReadOutcome};
pub use run::{CommandOutcome, CommandRequest};
pub use write::{WriteOptions, WriteOutcome};

use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Serialized workspace settings, shared by the CLI and by library hosts.
///
/// `strict` mirrors the host's strict security mode. When it is true, masking and
/// the offline default are both forced on, whatever the other fields say.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceConfig {
    /// Directory the model is confined to. `None` disables the workspace tools.
    pub root: Option<PathBuf>,
    /// Strict security mode as configured. [`Workspace::open`] raises this to the
    /// live host mode when the host is stricter.
    pub strict: bool,
    /// How the root is presented. Forced on under strict mode.
    pub mask: MaskStyle,
    /// Present the root as `/` or `~/` even without strict mode.
    pub mask_paths: bool,
    /// Outbound traffic. Forced to [`NetworkAccess::Deny`] under strict mode.
    pub network: NetworkAccess,
    /// Programs allowed to reach the network while it is otherwise denied.
    pub allow_network_programs: Vec<String>,
    /// How children are isolated from the network.
    pub network_isolation: NetworkIsolation,
    /// Which commands may start.
    pub command: CommandAccess,
    /// Commands allowed under [`CommandAccess::Allowlist`].
    pub allow: Vec<CommandRule>,
    /// Commands refused under every policy.
    pub deny: Vec<CommandRule>,
    /// Where children run.
    pub sandbox: SandboxMode,
    /// Largest file the read tool returns.
    pub max_read_bytes: u64,
    /// Largest captured command output, per stream.
    pub max_output_bytes: usize,
    /// Upper bound on one command, in milliseconds.
    pub max_command_millis: u64,
    /// Upper bound on files visited by the map tool.
    pub map_max_files: usize,
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            root: None,
            strict: false,
            mask: MaskStyle::Root,
            mask_paths: false,
            network: NetworkAccess::Allow,
            allow_network_programs: Vec::new(),
            network_isolation: NetworkIsolation::Deny,
            command: CommandAccess::Allow,
            allow: Vec::new(),
            deny: Vec::new(),
            sandbox: SandboxMode::Direct,
            max_read_bytes: 1024 * 1024,
            max_output_bytes: 200_000,
            max_command_millis: 120_000,
            map_max_files: 400,
        }
    }
}

/// Upper bounds a host cannot raise past.
const MAX_READ_CEILING: u64 = 16 * 1024 * 1024;
const MAX_OUTPUT_CEILING: usize = 4 * 1024 * 1024;
const MAX_COMMAND_CEILING: u64 = 600_000;
const MAX_MAP_CEILING: usize = 2000;

impl WorkspaceConfig {
    /// The unconfined default used by [`crate::AgentConfig`]: no root, so no
    /// workspace tool is registered and no policy is imposed on anything else.
    pub fn unconfined() -> Self {
        Self::default()
    }

    /// Reject settings that cannot be honored, before any tool exists.
    pub fn validate(&self) -> Result<(), WorkspaceError> {
        if self.max_read_bytes == 0
            || self.max_output_bytes == 0
            || self.max_command_millis == 0
            || self.map_max_files == 0
        {
            return Err(WorkspaceError::invalid(
                "workspace limits must be greater than zero",
            ));
        }
        if let SandboxMode::Proot { rootfs } = &self.sandbox {
            if rootfs.as_os_str().is_empty() {
                return Err(WorkspaceError::invalid("proot rootfs must not be empty"));
            }
        }
        for rule in self.allow.iter().chain(self.deny.iter()) {
            match rule {
                CommandRule::Program { name, .. } if name.trim().is_empty() => {
                    return Err(WorkspaceError::invalid(
                        "a command rule needs a program name",
                    ))
                }
                CommandRule::Contains { text, .. } if text.is_empty() => {
                    return Err(WorkspaceError::invalid("a command rule needs a substring"))
                }
                CommandRule::Regex { pattern, .. } => {
                    regex::Regex::new(pattern).map_err(|_| {
                        WorkspaceError::invalid("a command rule contains an invalid pattern")
                    })?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Masking as it will actually behave, after strict mode is folded in.
    pub fn masks(&self, strict_live: bool) -> bool {
        self.mask_paths || self.strict || strict_live
    }

    /// Effective network posture. Strict mode always wins.
    pub fn network_denied(&self, strict_live: bool) -> bool {
        self.network == NetworkAccess::Deny || self.strict || strict_live
    }
}

/// One opened workspace: a validated config plus a canonical root.
#[derive(Debug)]
pub struct Workspace {
    config: WorkspaceConfig,
    guard: PathGuard,
    strict: bool,
}

impl Workspace {
    /// Open `config.root`, clamping every limit and folding in the host's live
    /// strict mode. A host that is stricter than the file wins.
    pub fn open(config: WorkspaceConfig, strict_live: bool) -> Result<Arc<Self>, WorkspaceError> {
        config.validate()?;
        let root = config
            .root
            .clone()
            .ok_or_else(|| WorkspaceError::invalid("workspace root is not configured"))?;
        let guard = PathGuard::new(&root, config.mask)?;
        let mut config = config;
        config.max_read_bytes = config.max_read_bytes.min(MAX_READ_CEILING);
        config.max_output_bytes = config.max_output_bytes.min(MAX_OUTPUT_CEILING);
        config.max_command_millis = config.max_command_millis.min(MAX_COMMAND_CEILING);
        config.map_max_files = config.map_max_files.min(MAX_MAP_CEILING);
        let strict = strict_live || config.strict;
        config.root = Some(guard.root().to_path_buf());
        Ok(Arc::new(Self {
            config,
            guard,
            strict,
        }))
    }

    /// Open the current directory with default settings, used by the CLI when the
    /// operator passes no `--workspace`.
    pub fn open_current_dir(strict_live: bool) -> Result<Arc<Self>, WorkspaceError> {
        let cwd = std::env::current_dir()
            .map_err(|_| WorkspaceError::new(WorkspaceErrorKind::InvalidRoot, "no current dir"))?;
        Self::open(
            WorkspaceConfig {
                root: Some(cwd),
                ..WorkspaceConfig::default()
            },
            strict_live,
        )
    }

    pub fn config(&self) -> &WorkspaceConfig {
        &self.config
    }

    pub fn guard(&self) -> &PathGuard {
        &self.guard
    }

    pub fn root(&self) -> &Path {
        self.guard.root()
    }

    /// True when the host is in strict security mode for this workspace.
    pub fn strict(&self) -> bool {
        self.strict
    }

    /// True when paths are presented masked.
    pub fn masks(&self) -> bool {
        self.config.masks(self.strict)
    }

    /// True when children may not reach the network.
    pub fn network_denied(&self) -> bool {
        self.config.network_denied(self.strict)
    }

    /// Map a model path onto the real filesystem.
    pub fn resolve(&self, requested: &str) -> Result<PathBuf, WorkspaceError> {
        self.guard.resolve(requested, self.masks())
    }

    /// Model-facing form of a real path.
    pub fn display(&self, real: &Path) -> String {
        self.guard.display(real, self.masks())
    }

    /// Replace every occurrence of the real root in `text` with the mask prefix,
    /// so command output cannot reveal where the workspace lives.
    pub fn redact(&self, text: &str) -> String {
        if !self.masks() {
            return text.to_owned();
        }
        let root = self.root().to_string_lossy();
        if root.is_empty() || root == "/" {
            return text.to_owned();
        }
        text.replace(
            root.as_ref(),
            self.config.mask.prefix().trim_end_matches('/'),
        )
    }

    pub fn max_read_bytes(&self) -> u64 {
        self.config.max_read_bytes
    }

    pub fn max_output_bytes(&self) -> usize {
        self.config.max_output_bytes
    }

    pub fn max_command_millis(&self) -> u64 {
        self.config.max_command_millis
    }

    pub fn map_max_files(&self) -> usize {
        self.config.map_max_files
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fixture(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "lll-workspace-mod-{name}-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        fs::create_dir_all(root.join("src")).expect("create fixture");
        fs::write(root.join("src/lib.rs"), "pub fn answer() -> u32 { 42 }\n").expect("write");
        // The workspace canonicalizes its root; a symlinked temp prefix must not
        // make the fixture path differ from the resolved one.
        std::fs::canonicalize(&root).expect("canonical fixture")
    }

    #[test]
    fn strict_mode_forces_masking_and_offline() {
        let root = fixture("strict");
        let workspace = Workspace::open(
            WorkspaceConfig {
                root: Some(root.clone()),
                ..WorkspaceConfig::default()
            },
            true,
        )
        .expect("open");
        assert!(workspace.strict());
        assert!(workspace.masks());
        assert!(workspace.network_denied());
        assert_eq!(workspace.display(&root.join("src/lib.rs")), "/src/lib.rs");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_relaxed_workspace_keeps_real_paths_and_its_own_policy() {
        let root = fixture("relaxed");
        let workspace = Workspace::open(
            WorkspaceConfig {
                root: Some(root.clone()),
                network: NetworkAccess::Allow,
                ..WorkspaceConfig::default()
            },
            false,
        )
        .expect("open");
        assert!(!workspace.masks());
        assert!(!workspace.network_denied());
        assert_eq!(
            workspace.display(&root.join("src/lib.rs")),
            root.join("src/lib.rs").to_string_lossy()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn redaction_covers_the_real_root_inside_output() {
        let root = fixture("redact");
        let workspace = Workspace::open(
            WorkspaceConfig {
                root: Some(root.clone()),
                ..WorkspaceConfig::default()
            },
            true,
        )
        .expect("open");
        let text = format!("built {} and {}/src/lib.rs", root.display(), root.display());
        let redacted = workspace.redact(&text);
        assert!(!redacted.contains(&root.to_string_lossy().to_string()));
        assert!(redacted.contains("/src/lib.rs"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn invalid_limits_and_rules_fail_before_any_tool_exists() {
        assert!(WorkspaceConfig {
            max_read_bytes: 0,
            ..WorkspaceConfig::default()
        }
        .validate()
        .is_err());
        assert!(WorkspaceConfig {
            deny: vec![CommandRule::Regex {
                pattern: "(".into(),
                reason: None
            }],
            ..WorkspaceConfig::default()
        }
        .validate()
        .is_err());
        assert!(WorkspaceConfig {
            deny: vec![CommandRule::Program {
                name: "  ".into(),
                reason: None
            }],
            ..WorkspaceConfig::default()
        }
        .validate()
        .is_err());
    }

    #[test]
    fn opening_without_a_root_is_refused() {
        assert!(Workspace::open(WorkspaceConfig::default(), false).is_err());
    }
}
