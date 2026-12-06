//! Command interception and network policy for the workspace.
//!
//! Two independent gates live here:
//!
//! * **commands** — user rules decide which programs may start at all;
//! * **network** — under the host's strict security mode the workspace cannot
//!   reach the network by any route, except for programs or tools the operator
//!   explicitly allowed.
//!
//! The network gate has two layers on purpose. The first is cooperative: a
//! command that is known to fetch or push is refused unless allowed. The second
//! is environmental: the child gets a cleared environment whose proxy variables
//! point at a closed local port, so a proxy-aware client cannot silently reach
//! out. Neither layer is a kernel sandbox; a statically linked binary that dials
//! a socket directly still needs a network namespace, which
//! [`NetworkIsolation::Unshare`] requests when the host provides `unshare`.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Default deny posture for outbound traffic inside the workspace.
///
/// The default is permissive so an embedding that never mentions the network is
/// unaffected. Strict security mode forces [`NetworkAccess::Deny`] regardless.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkAccess {
    #[default]
    Allow,
    Deny,
}

/// Which commands may start at all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandAccess {
    /// Everything runs unless a deny rule matches.
    #[default]
    Allow,
    /// Nothing runs; the deny rules are informational.
    Deny,
    /// Only commands matching an allow rule run.
    Allowlist,
}

/// One interception rule. Exactly one shape is chosen by `kind`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CommandRule {
    /// Exact program name as written in the call (`git`, `/usr/bin/git`).
    Program {
        name: String,
        #[serde(default)]
        reason: Option<String>,
    },
    /// Case-sensitive substring of the rendered command line.
    Contains {
        text: String,
        #[serde(default)]
        reason: Option<String>,
    },
    /// Regular expression over the rendered command line.
    Regex {
        pattern: String,
        #[serde(default)]
        reason: Option<String>,
    },
}

impl CommandRule {
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Program { reason, .. }
            | Self::Contains { reason, .. }
            | Self::Regex { reason, .. } => reason.as_deref(),
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Program { name, .. } => format!("program {name}"),
            Self::Contains { text, .. } => format!("command containing `{text}`"),
            Self::Regex { pattern, .. } => format!("command matching `{pattern}`"),
        }
    }

    /// Check a rule against one call. `line` is the rendered command line.
    pub fn matches(&self, program: &str, line: &str) -> bool {
        match self {
            Self::Program { name, .. } => {
                let name = name.trim();
                !name.is_empty()
                    && (program == name
                        || program
                            .rsplit(['/', '\\'])
                            .next()
                            .is_some_and(|base| base == name))
            }
            Self::Contains { text, .. } => !text.is_empty() && line.contains(text.as_str()),
            Self::Regex { pattern, .. } => {
                regex::Regex::new(pattern).is_ok_and(|regex| regex.is_match(line))
            }
        }
    }
}

/// How the child process is confined on disk.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum SandboxMode {
    /// Run in place: the working directory is the jail, and every path argument
    /// is checked lexically before the child starts.
    #[default]
    Direct,
    /// Run under `proot` with `rootfs` as the guest root and the workspace bound
    /// at `/workspace`.
    Proot { rootfs: PathBuf },
}

/// How outbound traffic is blocked for a child process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkIsolation {
    /// Refuse known network programs and poison proxy variables.
    #[default]
    Deny,
    /// Additionally start the child inside `unshare -n` when the host has it.
    Unshare,
}

/// Programs that always reach the network when they run.
const NETWORK_PROGRAMS: &[&str] = &[
    "curl",
    "wget",
    "aria2c",
    "http",
    "https",
    "nc",
    "ncat",
    "netcat",
    "socat",
    "ssh",
    "scp",
    "sftp",
    "ftp",
    "telnet",
    "ping",
    "ping6",
    "dig",
    "nslookup",
    "host",
    "traceroute",
    "tracepath",
    "rsync",
    "smbclient",
    "mail",
    "sendmail",
];

/// `(program, subcommands that hit the network)` for tools that only sometimes
/// fetch. A program whose subcommand is not listed stays offline.
const NETWORK_SUBCOMMANDS: &[(&str, &[&str])] = &[
    ("pip", &["install", "download", "wheel"]),
    ("pip3", &["install", "download", "wheel"]),
    (
        "npm",
        &["install", "i", "ci", "add", "update", "publish", "audit"],
    ),
    ("pnpm", &["install", "i", "add", "update", "publish"]),
    ("yarn", &["install", "add", "upgrade", "publish"]),
    ("bun", &["install", "add", "update"]),
    (
        "cargo",
        &[
            "fetch", "install", "update", "add", "publish", "login", "search",
        ],
    ),
    ("go", &["get", "install", "mod", "list"]),
    ("gem", &["install", "update", "fetch", "push"]),
    ("composer", &["install", "update", "require"]),
    ("apt", &["install", "update", "upgrade", "dist-upgrade"]),
    ("apt-get", &["install", "update", "upgrade", "dist-upgrade"]),
    ("dnf", &["install", "update", "upgrade"]),
    ("apk", &["add", "update", "upgrade"]),
    ("docker", &["pull", "push", "login", "build", "run"]),
    ("podman", &["pull", "push", "login", "build", "run"]),
    (
        "git",
        &[
            "clone",
            "fetch",
            "pull",
            "push",
            "submodule",
            "ls-remote",
            "remote",
        ],
    ),
    (
        "gh",
        &["clone", "api", "pr", "issue", "repo", "release", "auth"],
    ),
    ("nix", &["build", "install", "develop", "flake", "search"]),
];

/// Program basename, so `/usr/bin/curl` and `curl` classify the same way.
pub fn program_name(program: &str) -> &str {
    let trimmed = program.trim();
    trimmed
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(trimmed)
}

/// Flags whose next argument is a value rather than a subcommand, so
/// `git -C repo fetch` still classifies as a fetch.
const VALUE_FLAGS: &[&str] = &[
    "-C",
    "-c",
    "-d",
    "-p",
    "--dir",
    "--prefix",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--config",
    "--target",
    "--manifest-path",
    "--package",
    "--features",
    "--root",
    "--registry",
    "--index-url",
    "--source",
];

/// Why `program` would need the network, or `None` when it is offline-safe.
///
/// The answer is a short token so a refusal message can stay path-free and
/// predictable: `"network program"` or `"network subcommand"`.
pub fn network_need(program: &str, args: &[String]) -> Option<&'static str> {
    let name = program_name(program);
    if NETWORK_PROGRAMS.contains(&name) {
        return Some("network program");
    }
    let subcommands = NETWORK_SUBCOMMANDS
        .iter()
        .find(|(candidate, _)| *candidate == name)
        .map(|(_, subcommands)| *subcommands)?;
    // Skip flags, and the value of a flag that takes one, so the first remaining
    // token is the subcommand.
    let mut skip_value = false;
    for arg in args {
        if skip_value {
            skip_value = false;
            continue;
        }
        if arg.starts_with('-') {
            skip_value = VALUE_FLAGS.contains(&arg.as_str());
            continue;
        }
        return subcommands
            .contains(&arg.as_str())
            .then_some("network subcommand");
    }
    None
}

/// Environment that closes the proxy routes a child could otherwise inherit.
pub fn blocked_network_env() -> Vec<(String, String)> {
    const CLOSED: &str = "http://127.0.0.1:9";
    [
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
    ]
    .into_iter()
    .map(|name| (name.to_string(), CLOSED.to_string()))
    .chain(std::iter::once(("NO_PROXY".to_string(), String::new())))
    .chain(std::iter::once(("no_proxy".to_string(), String::new())))
    .collect()
}

/// Rendered command line used by `Contains` / `Regex` rules.
pub fn command_line(program: &str, args: &[String]) -> String {
    let mut line = String::with_capacity(program.len() + 8);
    line.push_str(program);
    for arg in args {
        line.push(' ');
        // Quote only when needed so a rule can match the visible text.
        if arg.is_empty()
            || arg
                .chars()
                .any(|c| c.is_whitespace() || c == '"' || c == '\'')
        {
            line.push('"');
            line.push_str(&arg.replace('"', "\\\""));
            line.push('"');
        } else {
            line.push_str(arg);
        }
    }
    line
}

/// First matching rule with its reason, for a refusal message.
pub fn first_match<'a>(
    rules: &'a [CommandRule],
    program: &str,
    line: &str,
) -> Option<&'a CommandRule> {
    rules.iter().find(|rule| rule.matches(program, line))
}

/// Message for a refused command. The rule is named, the command line is not
/// echoed back, so a blocked secret stays out of the transcript.
pub fn refusal(rule: &CommandRule) -> String {
    match rule.reason() {
        Some(reason) => format!(
            "command blocked by the tool safety module ({}): {reason}",
            rule.describe()
        ),
        None => format!(
            "command blocked by the tool safety policy ({})",
            rule.describe()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(name: &str) -> CommandRule {
        CommandRule::Program {
            name: name.into(),
            reason: None,
        }
    }

    #[test]
    fn program_rules_match_by_basename_only() {
        let rule = CommandRule::Program {
            name: "curl".into(),
            reason: Some("no downloads".into()),
        };
        assert!(rule.matches("curl", "curl https://example.com"));
        assert!(rule.matches("/usr/bin/curl", "/usr/bin/curl https://example.com"));
        assert!(!rule.matches("curlie", "curlie https://example.com"));
        assert!(refusal(&rule).contains("no downloads"));
        assert!(!refusal(&rule).contains("example.com"));
        assert!(program("git").matches("/usr/bin/git", "/usr/bin/git status"));
        assert_eq!(program("git").reason(), None);
    }

    #[test]
    fn contains_and_regex_rules_scan_the_rendered_line() {
        let contains = CommandRule::Contains {
            text: "rm -rf".into(),
            reason: None,
        };
        assert!(contains.matches("sh", "sh -c rm -rf /"));
        assert!(!contains.matches("sh", "sh -c rm -r /"));

        let regex = CommandRule::Regex {
            pattern: r"^(rm|dd|mkfs)\b".into(),
            reason: None,
        };
        assert!(regex.matches("rm", "rm -rf x"));
        assert!(!regex.matches("echo", "echo rm"));
        // A malformed pattern must never match.
        let broken = CommandRule::Regex {
            pattern: "(".into(),
            reason: None,
        };
        assert!(!broken.matches("rm", "rm"));
        assert_eq!(program("program").reason(), None);
    }

    #[test]
    fn network_programs_and_subcommands_are_classified() {
        assert_eq!(network_need("curl", &[]), Some("network program"));
        assert_eq!(network_need("/usr/bin/wget", &[]), Some("network program"));
        assert_eq!(
            network_need("git", &["fetch".into(), "origin".into()]),
            Some("network subcommand")
        );
        assert_eq!(
            network_need("git", &["-C".into(), "repo".into(), "fetch".into()]),
            Some("network subcommand")
        );
        assert_eq!(network_need("git", &["status".into()]), None);
        assert_eq!(network_need("cargo", &["build".into()]), None);
        assert_eq!(network_need("ls", &["-la".into()]), None);
    }

    #[test]
    fn blocked_environment_points_proxies_at_a_closed_port() {
        let env = blocked_network_env();
        assert!(env
            .iter()
            .any(|(name, value)| name == "https_proxy" && value.contains("127.0.0.1:9")));
        assert!(env.iter().any(|(name, _)| name == "NO_PROXY"));
    }

    #[test]
    fn a_rendered_line_quotes_only_when_it_must() {
        assert_eq!(
            command_line("git", &["status".into(), "--short".into()]),
            "git status --short"
        );
        assert_eq!(
            command_line("sh", &["-c".into(), "echo hi".into()]),
            "sh -c \"echo hi\""
        );
    }
}
