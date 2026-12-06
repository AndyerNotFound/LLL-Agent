//! Command execution inside the workspace jail.
//!
//! This is the only place a command starts. Before the child exists, four checks
//! run in a fixed order, so a refusal always names the earliest reason:
//!
//! 1. the program and its arguments must be well-formed;
//! 2. the user's command rules decide whether the program may run at all;
//! 3. when the workspace is offline, a known network program or network
//!    subcommand is refused unless the operator allowed it;
//! 4. under masking, every path-like argument is rewritten to the real path
//!    inside the root, and one that would leave the root is refused.
//!
//! Step 4 is what makes masking more than cosmetics. Without a real `chroot` the
//! child would otherwise still open `/etc/passwd` when the model writes
//! `cat /etc/passwd`; rewriting makes that read `<root>/etc/passwd`, which simply
//! does not exist. [`super::SandboxMode::Proot`] is the stronger option, and
//! [`super::NetworkIsolation::Unshare`] adds a network namespace on top of the
//! proxy poisoning.

use super::policy::{
    blocked_network_env, command_line, first_match, network_need, program_name, refusal,
    CommandAccess, NetworkIsolation, SandboxMode,
};
use super::{Workspace, WorkspaceError, WorkspaceErrorKind};
use crate::tool::CancellationToken;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// One command request as the model supplies it.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct CommandRequest {
    /// Program to run: a bare name resolved through `PATH`, or a workspace path.
    pub program: String,
    pub args: Vec<String>,
    /// Working directory, workspace-relative. Defaults to the root.
    pub cwd: Option<String>,
    /// Wall-clock bound in milliseconds. Clamped by the workspace ceiling.
    pub timeout_ms: Option<u64>,
    /// Extra environment entries. Proxy variables are always overridden.
    pub env: Vec<(String, String)>,
}

/// What one finished (or killed) command produced.
#[derive(Clone, Debug, Serialize)]
pub struct CommandOutcome {
    /// Redacted command line, safe to show the model.
    pub command: String,
    /// Exit status, or `None` when the child was killed by a signal or a timeout.
    pub code: Option<i32>,
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
    /// True when either stream hit the capture ceiling.
    pub truncated: bool,
    pub timed_out: bool,
    pub duration_ms: u64,
}

impl CommandOutcome {
    /// One-line status prefix used by the tool renderer.
    pub fn summary(&self) -> String {
        if self.timed_out {
            return format!("timed out after {}ms", self.duration_ms);
        }
        match self.code {
            Some(code) => format!("exit {code} in {}ms", self.duration_ms),
            None => format!("killed after {}ms", self.duration_ms),
        }
    }
}

/// A path-like argument, split so a `--flag=value` keeps its flag.
struct ArgPath<'a> {
    prefix: &'a str,
    value: &'a str,
}

fn split_argument(argument: &str) -> Option<ArgPath<'_>> {
    if argument.is_empty() {
        return None;
    }
    // `scheme://host` is a URL, not a path.
    if let Some((scheme, _)) = argument.split_once("://") {
        if !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            return None;
        }
    }
    // `--out=/sub/x` keeps its flag and rewrites only the value.
    if let Some((flag, value)) = argument.split_once('=') {
        if flag.starts_with('-') {
            return Some(ArgPath {
                prefix: &argument[..flag.len() + 1],
                value,
            });
        }
    }
    if argument.starts_with('-') {
        return None;
    }
    Some(ArgPath {
        prefix: "",
        value: argument,
    })
}

impl Workspace {
    /// Run one command under the full jail and policy set.
    pub fn run(
        &self,
        request: &CommandRequest,
        cancellation: Option<&CancellationToken>,
    ) -> Result<CommandOutcome, WorkspaceError> {
        self.validate_request(request)?;
        let line = command_line(&request.program, &request.args);
        self.authorize_command(request, &line)?;
        let cwd = match request.cwd.as_deref() {
            Some(cwd) if !cwd.trim().is_empty() => self.resolve_directory(cwd)?,
            _ => self.root().to_path_buf(),
        };
        let (program, args) = self.child_command(request)?;
        let (program, args) = if self.network_denied()
            && self.config().network_isolation == NetworkIsolation::Unshare
        {
            let mut wrapped = vec!["-n".to_string(), "--".to_string(), program];
            wrapped.extend(args);
            ("unshare".to_string(), wrapped)
        } else {
            (program, args)
        };
        let mut command = Command::new(&program);
        command.args(&args).current_dir(&cwd);
        // A child never inherits the terminal: a model-driven command that waits
        // for input would otherwise hang until the deadline.
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // A shell command that starts its own children must be killed as a tree, or
        // `sh -c 'npm test'` would leave the real work running after a timeout.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        self.apply_environment(&mut command, request, &cwd);
        self.spawn_and_wait(command, &line, request, cancellation)
    }

    /// The program and arguments of the child, before any isolation wrapper.
    fn child_command(
        &self,
        request: &CommandRequest,
    ) -> Result<(String, Vec<String>), WorkspaceError> {
        match &self.config().sandbox {
            SandboxMode::Direct => {
                let program = self.resolve_program(&request.program)?;
                Ok((
                    program.to_string_lossy().into_owned(),
                    self.rewrite_arguments(&request.args)?,
                ))
            }
            SandboxMode::Proot { rootfs } => self.proot_command(rootfs, request),
        }
    }

    fn validate_request(&self, request: &CommandRequest) -> Result<(), WorkspaceError> {
        let program = request.program.trim();
        if program.is_empty() {
            return Err(WorkspaceError::invalid("`program` must be nonempty"));
        }
        if program.chars().any(char::is_control) {
            return Err(WorkspaceError::invalid(
                "`program` contains a control character",
            ));
        }
        if request.args.len() > 1024 {
            return Err(WorkspaceError::invalid(
                "`args` must contain at most 1024 entries",
            ));
        }
        for arg in &request.args {
            if arg.contains('\0') {
                return Err(WorkspaceError::invalid("an argument contains a NUL byte"));
            }
        }
        if request.env.len() > 64 {
            return Err(WorkspaceError::invalid(
                "`env` must contain at most 64 entries",
            ));
        }
        for (name, value) in &request.env {
            if name.is_empty()
                || name.contains('=')
                || name.chars().any(char::is_control)
                || value.contains('\0')
            {
                return Err(WorkspaceError::invalid("an environment entry is invalid"));
            }
        }
        Ok(())
    }

    /// Steps 2 and 3: the command rules and the offline posture.
    fn authorize_command(
        &self,
        request: &CommandRequest,
        line: &str,
    ) -> Result<(), WorkspaceError> {
        let config = self.config();
        let program = program_name(&request.program);
        if let Some(rule) = first_match(&config.deny, &request.program, line) {
            return Err(WorkspaceError::denied(refusal(rule)));
        }
        match config.command {
            CommandAccess::Deny => {
                return Err(WorkspaceError::denied(
                    "command execution is disabled by the tool safety policy",
                ))
            }
            CommandAccess::Allowlist => {
                if first_match(&config.allow, &request.program, line).is_none() {
                    return Err(WorkspaceError::denied(
                        "command is not in the tool safety allowlist",
                    ));
                }
            }
            CommandAccess::Allow => {}
        }
        if !self.network_denied() {
            return Ok(());
        }
        let Some(need) = network_need(&request.program, &request.args) else {
            return Ok(());
        };
        let allowed = config
            .allow_network_programs
            .iter()
            .any(|entry| entry.trim() == program);
        if allowed {
            return Ok(());
        }
        Err(WorkspaceError::denied(format!(
            "network access is denied in this workspace ({need}); \
             allow `{program}` in the tool safety module to permit it"
        )))
    }

    fn resolve_directory(&self, requested: &str) -> Result<PathBuf, WorkspaceError> {
        let path = self.resolve(requested)?;
        if !path.is_dir() {
            return Err(WorkspaceError::new(
                WorkspaceErrorKind::NotADirectory,
                "`cwd` is not a directory in the workspace",
            ));
        }
        Ok(path)
    }

    /// Resolve the program. A bare name goes through `PATH`; anything with a
    /// separator must name a file inside the workspace.
    fn resolve_program(&self, program: &str) -> Result<PathBuf, WorkspaceError> {
        let program = program.trim();
        if !program.contains(['/', '\\']) {
            return Ok(PathBuf::from(program));
        }
        let path = self.resolve(program)?;
        if !path.is_file() {
            return Err(WorkspaceError::new(
                WorkspaceErrorKind::NotFound,
                "the program is not a file in the workspace",
            ));
        }
        Ok(path)
    }

    /// Step 4: rewrite path-like arguments onto real workspace paths.
    pub(crate) fn rewrite_arguments(&self, args: &[String]) -> Result<Vec<String>, WorkspaceError> {
        let mut out = Vec::with_capacity(args.len());
        for arg in args {
            let Some(parts) = split_argument(arg) else {
                out.push(arg.clone());
                continue;
            };
            let value = parts.value;
            let absolute = value.starts_with('/') || value.starts_with("~/") || value == "~";
            let climbing = value.split(['/', '\\']).any(|component| component == "..");
            if !absolute && !climbing {
                out.push(arg.clone());
                continue;
            }
            if !self.masks() {
                // Unmasked means the model already speaks real paths, so only a
                // climb out of the root is refused.
                if climbing {
                    self.resolve(value)?;
                }
                out.push(arg.clone());
                continue;
            }
            let resolved = self.resolve(value)?;
            out.push(format!("{}{}", parts.prefix, resolved.to_string_lossy()));
        }
        Ok(out)
    }

    /// `proot -r ROOTFS -b WORKSPACE:/workspace -w GUEST_CWD -- PROGRAM ARGS`.
    ///
    /// The guest sees only the rootfs and the workspace; the host path is bound to
    /// `/workspace` so the same masked paths keep working inside the guest.
    fn proot_command(
        &self,
        rootfs: &Path,
        request: &CommandRequest,
    ) -> Result<(String, Vec<String>), WorkspaceError> {
        if !rootfs.is_dir() {
            return Err(WorkspaceError::new(
                WorkspaceErrorKind::InvalidRoot,
                "the proot rootfs is not a directory",
            ));
        }
        let mut args = vec![
            "-r".to_string(),
            rootfs.to_string_lossy().into_owned(),
            "-b".to_string(),
            format!("{}:/workspace", self.root().display()),
            "-w".to_string(),
            "/workspace".to_string(),
            "--".to_string(),
            request.program.trim().to_string(),
        ];
        args.extend(request.args.iter().cloned());
        Ok(("proot".to_string(), args))
    }

    fn apply_environment(&self, command: &mut Command, request: &CommandRequest, cwd: &Path) {
        command.env("PWD", cwd);
        if self.network_denied() {
            for (name, value) in blocked_network_env() {
                command.env(name, value);
            }
            // A tool that reads these directly must see the offline posture too.
            command.env("LLL_AGENT_NETWORK", "denied");
        }
        for (name, value) in &request.env {
            command.env(name, value);
        }
    }

    fn spawn_and_wait(
        &self,
        mut command: Command,
        line: &str,
        request: &CommandRequest,
        cancellation: Option<&CancellationToken>,
    ) -> Result<CommandOutcome, WorkspaceError> {
        let timeout = Duration::from_millis(
            request
                .timeout_ms
                .unwrap_or(self.max_command_millis())
                .min(self.max_command_millis()),
        );
        let limit = self.max_output_bytes();
        let started = Instant::now();
        let mut child = command
            .spawn()
            .map_err(|_| WorkspaceError::io("starting the command"))?;
        let (sender, receiver) = mpsc::channel();
        let readers = [
            child
                .stdout
                .take()
                .map(|stdout| Box::new(stdout) as Box<dyn Read + Send>),
            child
                .stderr
                .take()
                .map(|stderr| Box::new(stderr) as Box<dyn Read + Send>),
        ];
        for (index, reader) in readers.into_iter().flatten().enumerate() {
            let sender = sender.clone();
            std::thread::spawn(move || {
                let (bytes, truncated) = read_bounded(reader, limit);
                let _ = sender.send((index, bytes, truncated));
            });
        }
        drop(sender);
        let mut stdout = None;
        let mut stderr = None;
        let mut truncated = false;
        let mut timed_out = false;
        let mut status = None;
        loop {
            if let Ok(Some(exit)) = child.try_wait() {
                status = Some(exit);
                break;
            }
            let cancelled = cancellation.is_some_and(CancellationToken::is_cancelled);
            if cancelled || started.elapsed() >= timeout {
                timed_out = !cancelled;
                kill_tree(&mut child);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // Both readers finish once the pipes close; a killed child closes them.
        // The bound is short because a whole-tree kill closes every writer at once.
        for _ in 0..2 {
            match receiver.recv_timeout(Duration::from_millis(500)) {
                Ok((index, bytes, was_truncated)) => {
                    truncated |= was_truncated;
                    if index == 0 {
                        stdout = Some(bytes);
                    } else {
                        stderr = Some(bytes);
                    }
                }
                Err(_) => break,
            }
        }
        let render = |bytes: Option<Vec<u8>>| {
            let text = String::from_utf8_lossy(bytes.as_deref().unwrap_or_default()).into_owned();
            self.redact(&text)
        };
        let code = status.and_then(|status| status.code());
        Ok(CommandOutcome {
            command: self.redact(line),
            code,
            success: status.is_some_and(|status| status.success()),
            stdout: render(stdout),
            stderr: render(stderr),
            truncated,
            timed_out,
            duration_ms: started.elapsed().as_millis() as u64,
        })
    }
}

/// Kill the child and everything it started.
///
/// The child runs in its own process group, so signalling the group reaches the
/// grandchildren a shell command created. Without that, `sh -c 'sleep 5'` would
/// survive a timeout: killing the shell alone leaves `sleep` holding the pipe.
fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        // A negative PID addresses the process group. The group id is the child's
        // pid because the child was spawned with `process_group(0)`.
        if let Ok(pid) = i32::try_from(child.id()) {
            // SAFETY: `kill` is called with a negative pid, which the kernel reads
            // as a process group. A vanished group returns ESRCH, which is ignored.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Read at most `limit` bytes, then drain the rest so the child never blocks.
fn read_bounded(mut reader: Box<dyn Read + Send>, limit: usize) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut buffer = [0u8; 8192];
    let mut truncated = false;
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                let room = limit.saturating_sub(kept.len());
                if room == 0 {
                    truncated = true;
                    continue;
                }
                let take = read.min(room);
                kept.extend_from_slice(&buffer[..take]);
                if take < read {
                    truncated = true;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    (kept, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::policy::CommandRule;
    use crate::workspace::{MaskStyle, WorkspaceConfig};
    use std::fs;
    use std::sync::Arc;

    fn open(name: &str, strict: bool, config: WorkspaceConfig) -> (PathBuf, Arc<Workspace>) {
        let root = std::env::temp_dir().join(format!(
            "lll-workspace-run-{name}-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        fs::create_dir_all(root.join("sub")).expect("create fixture");
        fs::write(root.join("hello.txt"), "hello workspace\n").expect("write fixture");
        let workspace = Workspace::open(
            WorkspaceConfig {
                root: Some(root.clone()),
                mask: MaskStyle::Root,
                ..config
            },
            strict,
        )
        .expect("open");
        (root, workspace)
    }

    fn request(program: &str, args: &[&str]) -> CommandRequest {
        CommandRequest {
            program: program.into(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            ..CommandRequest::default()
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_masked_absolute_argument_reads_the_workspace_copy() {
        let (root, workspace) = open("masked-arg", true, WorkspaceConfig::default());
        let outcome = workspace
            .run(&request("cat", &["/hello.txt"]), None)
            .expect("run");
        assert!(outcome.success, "{outcome:?}");
        assert_eq!(outcome.stdout, "hello workspace\n");
        assert!(!outcome
            .command
            .contains(&root.to_string_lossy().to_string()));
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn a_host_path_argument_does_not_escape_through_the_rewrite() {
        let (root, workspace) = open("escape-arg", true, WorkspaceConfig::default());
        let outcome = workspace
            .run(&request("cat", &["/etc/passwd"]), None)
            .expect("run");
        assert!(!outcome.success, "the rewritten path must not exist");
        assert!(!outcome.stdout.contains("root:"));
        let error = workspace.run(&request("cat", &["../../etc/passwd"]), None);
        assert_eq!(
            error.unwrap_err().kind(),
            WorkspaceErrorKind::EscapesWorkspace
        );
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn the_working_directory_stays_inside_the_workspace() {
        let (root, workspace) = open("cwd", true, WorkspaceConfig::default());
        let outcome = workspace
            .run(
                &CommandRequest {
                    cwd: Some("/sub".into()),
                    ..request("pwd", &[])
                },
                None,
            )
            .expect("run");
        assert!(outcome.success);
        // `pwd` prints the real path; redaction turns it back into the mask.
        assert_eq!(outcome.stdout.trim(), "/sub");
        let error = workspace
            .run(
                &CommandRequest {
                    cwd: Some("/../".into()),
                    ..request("pwd", &[])
                },
                None,
            )
            .unwrap_err();
        assert_eq!(error.kind(), WorkspaceErrorKind::EscapesWorkspace);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn a_strict_workspace_refuses_network_programs() {
        let (root, workspace) = open("network", true, WorkspaceConfig::default());
        let error = workspace.run(&request("curl", &["https://example.com"]), None);
        let error = error.unwrap_err();
        assert_eq!(error.kind(), WorkspaceErrorKind::Denied);
        assert!(error.to_string().contains("network access is denied"));
        // A local program is unaffected.
        let outcome = workspace
            .run(&request("echo", &["fine"]), None)
            .expect("run");
        assert!(outcome.success);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn an_allowed_program_passes_the_network_gate() {
        let (root, workspace) = open(
            "network-allow",
            true,
            WorkspaceConfig {
                allow_network_programs: vec!["curl".into()],
                ..WorkspaceConfig::default()
            },
        );
        // The gate, not the host's copy of curl, is what this test pins: an allowed
        // program must not be refused for being a network program.
        if let Err(error) = workspace.run(&request("curl", &["--version"]), None) {
            assert!(
                !error.to_string().contains("network access is denied"),
                "{error}"
            );
        }
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn deny_rules_and_the_allowlist_gate_the_command() {
        let (root, workspace) = open(
            "rules",
            false,
            WorkspaceConfig {
                deny: vec![CommandRule::Program {
                    name: "rm".into(),
                    reason: Some("no deletions".into()),
                }],
                ..WorkspaceConfig::default()
            },
        );
        let error = workspace
            .run(&request("rm", &["-rf", "."]), None)
            .unwrap_err();
        assert_eq!(error.kind(), WorkspaceErrorKind::Denied);
        assert!(error.to_string().contains("no deletions"));
        let _ = fs::remove_dir_all(root);

        let (root, workspace) = open(
            "allowlist",
            false,
            WorkspaceConfig {
                command: CommandAccess::Allowlist,
                allow: vec![CommandRule::Program {
                    name: "echo".into(),
                    reason: None,
                }],
                ..WorkspaceConfig::default()
            },
        );
        assert!(workspace.run(&request("echo", &["ok"]), None).is_ok());
        let error = workspace.run(&request("true", &[]), None).unwrap_err();
        assert_eq!(error.kind(), WorkspaceErrorKind::Denied);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn output_is_bounded_and_a_timeout_kills_the_child() {
        let (root, workspace) = open(
            "limits",
            false,
            WorkspaceConfig {
                max_output_bytes: 16,
                max_command_millis: 200,
                ..WorkspaceConfig::default()
            },
        );
        let outcome = workspace
            .run(&request("sh", &["-c", "printf 'x%.0s' $(seq 1 100)"]), None)
            .expect("run");
        assert!(outcome.truncated);
        assert_eq!(outcome.stdout.len(), 16);

        let outcome = workspace
            .run(&request("sh", &["-c", "sleep 5"]), None)
            .expect("run");
        assert!(outcome.timed_out);
        assert!(!outcome.success);
        assert!(outcome.duration_ms < 5_000);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn cancellation_stops_a_running_command() {
        let (root, workspace) = open("cancel", false, WorkspaceConfig::default());
        let token = CancellationToken::default();
        let child = token.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            child.cancel();
        });
        let outcome = workspace
            .run(
                &CommandRequest {
                    timeout_ms: Some(30_000),
                    ..request("sh", &["-c", "sleep 5"])
                },
                Some(&token),
            )
            .expect("run");
        assert!(!outcome.success);
        assert!(!outcome.timed_out);
        assert!(outcome.duration_ms < 5_000);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn arguments_are_rewritten_only_when_masked() {
        let (root, workspace) = open("rewrite", true, WorkspaceConfig::default());
        let rewritten = workspace
            .rewrite_arguments(&[
                "/hello.txt".into(),
                "--out=/sub/x".into(),
                "plain".into(),
                "-f".into(),
                "https://example.com/a".into(),
            ])
            .expect("rewrite");
        assert_eq!(rewritten[0], root.join("hello.txt").to_string_lossy());
        assert!(rewritten[1].starts_with("--out="));
        assert!(rewritten[1].contains(&root.to_string_lossy().to_string()));
        assert_eq!(rewritten[2], "plain");
        assert_eq!(rewritten[3], "-f");
        assert_eq!(rewritten[4], "https://example.com/a");
        let _ = fs::remove_dir_all(root);

        let (root, relaxed) = open("rewrite-off", false, WorkspaceConfig::default());
        let rewritten = relaxed
            .rewrite_arguments(&["/hello.txt".into()])
            .expect("rewrite");
        assert_eq!(rewritten[0], "/hello.txt");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_program_path_must_exist_inside_the_workspace() {
        let (root, workspace) = open("program", true, WorkspaceConfig::default());
        let error = workspace
            .run(&request("/bin/sh", &["-c", "true"]), None)
            .unwrap_err();
        assert_eq!(error.kind(), WorkspaceErrorKind::NotFound);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn malformed_requests_are_rejected_before_any_child_starts() {
        let (root, workspace) = open("validate", false, WorkspaceConfig::default());
        assert!(workspace.run(&request("  ", &[]), None).is_err());
        assert!(workspace
            .run(
                &CommandRequest {
                    env: vec![("BAD=NAME".into(), "x".into())],
                    ..request("echo", &["x"])
                },
                None
            )
            .is_err());
        let _ = fs::remove_dir_all(root);
    }
}
