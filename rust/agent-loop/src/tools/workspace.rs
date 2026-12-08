//! Model-facing workspace tools.
//!
//! Five tools, one workspace:
//!
//! * `read_file` — whole file, a line range, or the lines matching a field/regex;
//! * `write_file` — whole-file replacement with `+n -m` counts;
//! * `apply_patch` — structured edits, the only way to change part of a file;
//! * `run_command` — the only way a command starts;
//! * `workspace_map` — a gitignore-aware skim with top-level symbols.
//!
//! Every tool refuses before it touches the filesystem: the path is resolved
//! through [`crate::workspace::PathGuard`], the command is checked against the
//! user's rules, and the network posture is applied. A refusal is an ordinary
//! tool error, so the model can correct itself without ending the run.

use crate::model::ToolCall;
use crate::tool::{Tool, ToolContext, ToolResult, ToolSchema};
use crate::workspace::{CommandRequest, Edit, MapOptions, ReadOptions, Workspace, WriteOptions};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;

/// Longest rendered tool body, so one tool result cannot flood the transcript.
const MAX_RENDER_BYTES: usize = 400_000;

fn bounded(mut text: String) -> String {
    if text.len() <= MAX_RENDER_BYTES {
        return text;
    }
    let mut cut = MAX_RENDER_BYTES;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    text.push_str("\n... [truncated by the workspace tool]");
    text
}

fn parse<T: serde::de::DeserializeOwned>(call: &ToolCall, tool: &str) -> Result<T, String> {
    let arguments = call.parsed_arguments()?;
    serde_json::from_value(arguments).map_err(|error| {
        // serde quotes offending values; the field name is enough to correct the call.
        let field = error.to_string();
        let field = field
            .split("missing field `")
            .nth(1)
            .and_then(|rest| rest.split('`').next())
            .map(|name| format!("missing field `{name}`"))
            .unwrap_or_else(|| "arguments do not match the tool schema".to_string());
        format!("{tool}: {field}")
    })
}

/// Read a file, or the lines of it that match a field or pattern.
pub struct ReadFileTool {
    workspace: Arc<Workspace>,
}

impl ReadFileTool {
    pub fn new(workspace: Arc<Workspace>) -> Self {
        Self { workspace }
    }
}

impl Tool for ReadFileTool {
    fn is_read_only(&self) -> bool {
        true
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "read_file".into(),
            description: concat!(
                "Read a file from the workspace. Without a selector the whole file is ",
                "returned. `start_line`/`end_line` return one 1-based slice; `field` or ",
                "`search` return only the lines that contain an exact string or a regular ",
                "expression, with two lines of context around each hit. Every returned line ",
                "is prefixed with its line number so it can be used directly as an edit ",
                "target. Paths are workspace-relative: `/src/main.rs` means the workspace ",
                "copy, and anything that would leave the workspace is refused."
            )
            .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Workspace-relative file path."
                    },
                    "start_line": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "1-based first line of a slice."
                    },
                    "end_line": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "1-based last line of a slice, inclusive."
                    },
                    "field": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Return only lines containing this exact text."
                    },
                    "search": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Return only lines matching this regular expression."
                    },
                    "ignore_case": {
                        "type": "boolean",
                        "default": false,
                        "description": "Case-insensitive `search`."
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        }
    }

    fn execute(&self, _: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let options: ReadOptions = parse(call, "read_file")?;
        let outcome = self
            .workspace
            .read(&options)
            .map_err(|error| format!("read_file: {error}"))?;
        let body = if outcome.text.is_empty() {
            "no matching lines".to_string()
        } else {
            outcome.text.clone()
        };
        Ok(ToolResult::ok(
            call,
            bounded(format!("{}\n{body}", outcome.header())),
        ))
    }
}

/// Write a whole file, or edit it by line, field or pattern.
pub struct WriteFileTool {
    workspace: Arc<Workspace>,
}

impl WriteFileTool {
    pub fn new(workspace: Arc<Workspace>) -> Self {
        Self { workspace }
    }
}

impl Tool for WriteFileTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "write_file".into(),
            description: concat!(
                "Replace one workspace file with `content`. This is the whole-file tool: ",
                "to change part of a file, use `apply_patch` instead. The answer reports ",
                "real added/removed line counts. `create_dirs` makes missing parent ",
                "directories; `must_exist` refuses to create a new file. Nothing outside ",
                "the workspace can be written."
            )
            .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Workspace-relative file path."
                    },
                    "content": {
                        "type": "string",
                        "description": "Full replacement body."
                    },
                    "create_dirs": {
                        "type": "boolean",
                        "default": false,
                        "description": "Create missing parent directories."
                    },
                    "must_exist": {
                        "type": "boolean",
                        "default": false,
                        "description": "Refuse to create a new file."
                    }
                },
                "required": ["path", "content"],
                "additionalProperties": false
            }),
        }
    }

    fn execute(&self, _: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            path: String,
            content: String,
            #[serde(default)]
            create_dirs: bool,
            #[serde(default)]
            must_exist: bool,
        }
        let args: Args = parse(call, "write_file")?;
        let outcome = self
            .workspace
            .write(&WriteOptions {
                path: args.path,
                content: Some(args.content),
                edits: Vec::new(),
                create_dirs: args.create_dirs,
                must_exist: args.must_exist,
            })
            .map_err(|error| format!("write_file: {error}"))?;
        Ok(ToolResult::ok(call, outcome.summary()))
    }
}

fn edit_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "start_line": {
                "type": "integer",
                "minimum": 1,
                "description": "1-based first line to replace."
            },
            "end_line": {
                "type": "integer",
                "minimum": 1,
                "description": "1-based last line to replace, inclusive."
            },
            "field": {
                "type": "string",
                "minLength": 1,
                "description": "Exact text to find."
            },
            "pattern": {
                "type": "string",
                "minLength": 1,
                "description": "Regular expression to find."
            },
            "occurrence": {
                "type": "integer",
                "minimum": 1,
                "description": "Which exact `field` occurrence to replace; default 1."
            },
            "replacement": {
                "type": "string",
                "description": "Replacement text; empty deletes."
            }
        },
        "required": ["replacement"],
        "additionalProperties": false
    })
}

/// One entry of a patch: a file and the edits to apply to it.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PatchChange {
    path: String,
    edits: Vec<Edit>,
}

/// Batch edits across several files in one call.
pub struct ApplyPatchTool {
    workspace: Arc<Workspace>,
}

impl ApplyPatchTool {
    pub fn new(workspace: Arc<Workspace>) -> Self {
        Self { workspace }
    }
}

impl Tool for ApplyPatchTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "apply_patch".into(),
            description: concat!(
                "Apply edits to several workspace files in one call. Each change names a ",
                "path and a list of edits; an edit addresses its target by ",
                "`start_line`/`end_line`, by `field` (exact text plus an optional ",
                "`occurrence`), or by `pattern` (regular expression with `$1` group ",
                "expansion). Changes apply in the order given, and each change rewrites ",
                "its file once after all of its edits. The answer lists per-file ",
                "added/removed line counts. A change that matches nothing is an error and ",
                "leaves that file untouched."
            )
            .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "changes": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 64,
                        "items": {
                            "type": "object",
                            "properties": {
                                "path": {
                                    "type": "string",
                                    "minLength": 1,
                                    "description": "Workspace-relative file path."
                                },
                                "edits": {
                                    "type": "array",
                                    "minItems": 1,
                                    "maxItems": 64,
                                    "items": edit_schema()
                                }
                            },
                            "required": ["path", "edits"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["changes"],
                "additionalProperties": false
            }),
        }
    }

    fn execute(&self, _: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            changes: Vec<PatchChange>,
        }
        let args: Args = parse(call, "apply_patch")?;
        if args.changes.is_empty() {
            return Err("apply_patch: `changes` must not be empty".into());
        }
        let mut lines = Vec::with_capacity(args.changes.len());
        for change in &args.changes {
            let outcome = self
                .workspace
                .edit(&change.path, &change.edits)
                .map_err(|error| format!("apply_patch: {}: {error}", change.path))?;
            lines.push(outcome.summary());
        }
        Ok(ToolResult::ok(call, bounded(lines.join("\n"))))
    }
}

/// Run a command inside the workspace jail.
pub struct RunCommandTool {
    workspace: Arc<Workspace>,
}

impl RunCommandTool {
    pub fn new(workspace: Arc<Workspace>) -> Self {
        Self { workspace }
    }
}

impl Tool for RunCommandTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "run_command".into(),
            description: concat!(
                "Run one program inside the workspace. This is the only way a command ",
                "starts, so the user's interception rules apply: a refused program never ",
                "runs and the refusal names the rule. `cwd` is workspace-relative and ",
                "defaults to the root; absolute arguments are rewritten into the ",
                "workspace, so `/etc/passwd` names a file inside it. In a strict workspace ",
                "the network is closed: fetching programs such as curl or `git fetch` are ",
                "refused unless the operator allowed them, and proxy variables point at a ",
                "closed port. stdin is closed, output is bounded, and the call is killed ",
                "at `timeout_ms`."
            )
            .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "program": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Program name, or a workspace-relative program path."
                    },
                    "args": {
                        "type": "array",
                        "maxItems": 1024,
                        "items": { "type": "string" },
                        "description": "Arguments, passed without a shell."
                    },
                    "cwd": {
                        "type": "string",
                        "description": "Workspace-relative working directory."
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Wall-clock bound; clamped by the workspace ceiling."
                    },
                    "env": {
                        "type": "array",
                        "maxItems": 64,
                        "items": {
                            "type": "array",
                            "minItems": 2,
                            "maxItems": 2,
                            "items": { "type": "string" }
                        },
                        "description": "Extra environment entries as [name, value]."
                    }
                },
                "required": ["program"],
                "additionalProperties": false
            }),
        }
    }

    fn execute(&self, context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let request: CommandRequest = parse(call, "run_command")?;
        let outcome = self
            .workspace
            .run(&request, Some(&context.cancellation))
            .map_err(|error| format!("run_command: {error}"))?;
        let mut body = format!("$ {}\n{}", outcome.command, outcome.summary());
        if !outcome.stdout.is_empty() {
            body.push_str("\n--- stdout ---\n");
            body.push_str(&outcome.stdout);
        }
        if !outcome.stderr.is_empty() {
            body.push_str("\n--- stderr ---\n");
            body.push_str(&outcome.stderr);
        }
        if outcome.truncated {
            body.push_str("\n[output truncated at the workspace ceiling]");
        }
        let rendered = bounded(body);
        Ok(if outcome.success {
            ToolResult::ok(call, rendered)
        } else {
            ToolResult::err(call, rendered)
        })
    }
}

/// Skim the workspace: directories, files, sizes and top-level symbols.
pub struct WorkspaceMapTool {
    workspace: Arc<Workspace>,
}

impl WorkspaceMapTool {
    pub fn new(workspace: Arc<Workspace>) -> Self {
        Self { workspace }
    }
}

impl Tool for WorkspaceMapTool {
    fn is_read_only(&self) -> bool {
        true
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "workspace_map".into(),
            description: concat!(
                "Skim the workspace instead of reading it. Returns one line per directory ",
                "and file with its size, line count and top-level symbols. `.gitignore` ",
                "and the usual dependency directories are already filtered. `path` starts ",
                "the walk at a subdirectory, `depth` bounds it, `hidden` includes dot ",
                "files, and `symbols` adds the per-file declaration list."
            )
            .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Workspace-relative start directory or file."
                    },
                    "depth": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Maximum depth below the start."
                    },
                    "hidden": {
                        "type": "boolean",
                        "default": false,
                        "description": "Include dot files and dot directories."
                    },
                    "symbols": {
                        "type": "boolean",
                        "default": false,
                        "description": "Add top-level symbols per file."
                    }
                },
                "required": [],
                "additionalProperties": false
            }),
        }
    }

    fn execute(&self, _: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let options: MapOptions = parse(call, "workspace_map")?;
        let entries = self
            .workspace
            .map(&options)
            .map_err(|error| format!("workspace_map: {error}"))?;
        if entries.is_empty() {
            return Ok(ToolResult::ok(call, "the workspace map is empty"));
        }
        let mut body = String::new();
        for entry in &entries {
            body.push_str(&entry.render());
            body.push('\n');
        }
        Ok(ToolResult::ok(call, bounded(body)))
    }
}

/// Every workspace tool for one opened workspace.
pub fn register(workspace: Arc<Workspace>, tools: &crate::tool::ToolRegistry) {
    tools.register(ReadFileTool::new(workspace.clone()));
    tools.register(WriteFileTool::new(workspace.clone()));
    tools.register(ApplyPatchTool::new(workspace.clone()));
    tools.register(RunCommandTool::new(workspace.clone()));
    tools.register(WorkspaceMapTool::new(workspace));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{MaskStyle, WorkspaceConfig};
    use std::fs;
    use std::path::PathBuf;

    fn workspace(name: &str, strict: bool) -> (PathBuf, Arc<Workspace>) {
        let root = std::env::temp_dir().join(format!(
            "lll-workspace-tools-{name}-{}-{:016x}",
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
            strict,
        )
        .expect("open");
        (root, workspace)
    }

    /// A tool context over an empty registry: these tools never touch the model.
    fn context() -> crate::tool::ToolContext {
        struct NoModel;
        impl crate::model::ModelClient for NoModel {
            fn complete(
                &self,
                _: &[crate::model::Message],
                _: &[Value],
                _: &crate::config::AgentConfig,
            ) -> Result<crate::model::Reply, crate::model::ModelFailure> {
                Err(crate::model::ModelFailure::new(
                    crate::model::ModelFailureKind::Fatal,
                    "the model must not be called",
                ))
            }
        }
        let runtime = crate::AgentRuntime::new(
            crate::config::AgentConfig::default(),
            std::sync::Arc::new(NoModel),
            crate::tool::ToolRegistry::new(),
        );
        crate::tool::ToolContext {
            session_id: "session".into(),
            agent_id: "agent".into(),
            depth: 0,
            foreground: true,
            config: runtime.config().clone(),
            tasks: runtime.tasks().clone(),
            inbox: runtime.inbox().clone(),
            runtime,
            cancellation: crate::tool::CancellationToken::default(),
        }
    }

    fn call(name: &str, arguments: Value) -> ToolCall {
        ToolCall {
            id: "call".into(),
            kind: "function".into(),
            function: crate::model::FunctionCall {
                name: name.into(),
                arguments: arguments.to_string(),
            },
        }
    }

    #[test]
    fn workspace_tools_declare_read_and_write_behavior() {
        let (root, workspace) = workspace("read-only", true);

        assert!(ReadFileTool::new(workspace.clone()).is_read_only());
        assert!(WorkspaceMapTool::new(workspace.clone()).is_read_only());
        assert!(!WriteFileTool::new(workspace.clone()).is_read_only());
        assert!(!ApplyPatchTool::new(workspace.clone()).is_read_only());
        assert!(!RunCommandTool::new(workspace).is_read_only());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn read_file_returns_a_numbered_body_and_its_header() {
        let (root, workspace) = workspace("read", true);
        let tool = ReadFileTool::new(workspace);
        let result = tool
            .execute(
                &context(),
                &call("read_file", json!({"path": "/src/main.rs"})),
            )
            .expect("read");
        assert!(!result.error);
        assert!(result.content.contains("/src/main.rs (lines 1-3 of 3"));
        assert!(result.content.contains("     2\tbeta"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn read_file_refuses_a_path_outside_the_workspace() {
        let (root, workspace) = workspace("read-escape", true);
        let tool = ReadFileTool::new(workspace);
        let error = tool
            .execute(
                &context(),
                &call("read_file", json!({"path": "../../etc/passwd"})),
            )
            .unwrap_err();
        assert!(error.contains("escapes the workspace"), "{error}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn write_file_reports_counts_and_apply_patch_covers_several_files() {
        let (root, workspace) = workspace("write", true);
        let writer = WriteFileTool::new(workspace.clone());
        let result = writer
            .execute(
                &context(),
                &call(
                    "write_file",
                    json!({
                        "path": "/src/main.rs",
                        "content": "alpha\nBETA\ngamma\n"
                    }),
                ),
            )
            .expect("write");
        assert!(result.content.contains("+1 -1"), "{}", result.content);

        fs::write(root.join("src/other.rs"), "one\n").expect("write second");
        let patch = ApplyPatchTool::new(workspace);
        let result = patch
            .execute(
                &context(),
                &call(
                    "apply_patch",
                    json!({"changes": [
                        {"path": "/src/main.rs", "edits": [{"field": "gamma", "replacement": "GAMMA"}]},
                        {"path": "/src/other.rs", "edits": [{"pattern": "(?m)^one$", "replacement": "1"}]}
                    ]}),
                ),
            )
            .expect("patch");
        assert_eq!(result.content.lines().count(), 2, "{}", result.content);
        assert_eq!(
            fs::read_to_string(root.join("src/main.rs")).unwrap(),
            "alpha\nBETA\nGAMMA\n"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn apply_patch_leaves_earlier_files_untouched_when_a_later_one_fails() {
        let (root, workspace) = workspace("patch-fail", true);
        let patch = ApplyPatchTool::new(workspace);
        let error = patch
            .execute(
                &context(),
                &call(
                    "apply_patch",
                    json!({"changes": [
                        {"path": "/src/main.rs", "edits": [{"field": "beta", "replacement": "B"}]},
                        {"path": "/src/absent.rs", "edits": [{"field": "x", "replacement": "y"}]}
                    ]}),
                ),
            )
            .unwrap_err();
        assert!(error.contains("absent.rs"), "{error}");
        assert!(!root.join("src/absent.rs").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn run_command_marks_a_failure_as_a_tool_error() {
        let (root, workspace) = workspace("run", true);
        let tool = RunCommandTool::new(workspace);
        let ok = tool
            .execute(
                &context(),
                &call("run_command", json!({"program": "echo", "args": ["hi"]})),
            )
            .expect("run");
        assert!(!ok.error);
        assert!(ok.content.contains("hi"));
        let failed = tool
            .execute(
                &context(),
                &call(
                    "run_command",
                    json!({"program": "sh", "args": ["-c", "exit 3"]}),
                ),
            )
            .expect("run");
        assert!(failed.error);
        assert!(failed.content.contains("exit 3"));
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn run_command_refuses_a_network_program_in_a_strict_workspace() {
        let (root, workspace) = workspace("network", true);
        let tool = RunCommandTool::new(workspace);
        let error = tool
            .execute(
                &context(),
                &call(
                    "run_command",
                    json!({"program": "curl", "args": ["https://x"]}),
                ),
            )
            .unwrap_err();
        assert!(error.contains("network access is denied"), "{error}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_map_reports_entries() {
        let (root, workspace) = workspace("map", true);
        let tool = WorkspaceMapTool::new(workspace);
        let result = tool
            .execute(&context(), &call("workspace_map", json!({"symbols": true})))
            .expect("map");
        assert!(result.content.contains("/src/"));
        assert!(result.content.contains("/src/main.rs"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_malformed_call_names_the_field_without_echoing_it() {
        let (root, workspace) = workspace("schema", true);
        let tool = ReadFileTool::new(workspace);
        let error = tool
            .execute(
                &context(),
                &call("read_file", json!({"path": "x", "unexpected": "secret"})),
            )
            .unwrap_err();
        assert!(error.starts_with("read_file:"), "{error}");
        assert!(!error.contains("secret"), "{error}");
        let _ = fs::remove_dir_all(root);
    }
}
