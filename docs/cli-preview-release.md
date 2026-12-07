# LLL-Agent CLI 0.1.0-preview.4

This cut puts the release line back on the merged agent-loop history. The installed binary is **unchanged from Preview.3** except for the version it reports: `lll-agent --version` says `0.1.0-preview.4`, `doctor` and `demo` behave exactly as before, and no dependency, path or flag moved. Preview.4 exists so that the tag, the installer defaults and the merged tree name the same thing.

**Native installation preview:** run offline diagnostics and exercise real hierarchical tool approval without installing Rust, Java, Node, or a compiler.

## What landed since Preview.3

The work below is in the repository and in the agent loop's own binary. It is **not** in the `lll-agent` binary these installers download — that binary has not grown a single feature since Preview.3.

- **A full-screen terminal interface.** `lll-agent` with no prompt and a terminal on stdin owns the alternate screen: a title bar with the route, the workspace and the conversation id, the conversation view, the input box and a status line. `--plain`, an initial prompt or piped stdin keep the line-oriented mode, and a Windows terminal still reports unsupported.
- **Completion and file references.** Tab filters and then cycles `/commands`, `/model <route>` and `@path`; Enter sends what is on screen. `@path` attaches a file body to the message as a delimited block, resolved through the workspace jail, capped at 32 KiB per file and 96 KiB per message, with a refused or unreadable reference reported rather than dropped.
- **Rich rendering.** Markdown is drawn as Markdown — headings, emphasis, inline code, lists, quotes, tables, rules and links — with fenced blocks syntax-highlighted, a tool call drawn as a bold title over its output in a `│` gutter, reasoning dimmed and quoted as an aside, and maths left as LaTeX source because a terminal cannot typeset it. Every colour is quantised to the sixteen ANSI slots so the terminal keeps deciding what "red" means. `/render off` and `LLL_AGENT_RENDER=plain` fall back to the plain wrapper, which is the renderer the interface had before, so the two cannot drift. Rendering is memoised per entry by revision, width and mode; reparsing Markdown on every 30 ms tick is not the same cost as wrapping a string.
- **A smaller tool surface.** 15 tool definitions became 12, and the default CLI surface 13 became 11. `query_task`, `query_sub_agent` and `wait_task` are one `inspect` call, where `wait_ms` turns the same call into a bounded wait; `write_file` lost its duplicate `edits` field so `apply_patch` is the only partial edit; the demo-only tools left the product registry.
- **A compiling suite again.** Three breaks that predated the interface — a `Debug` bound demanded of a completion type that deliberately has none, and two `mut` bindings that were never mutated — had kept `cargo check --all-targets` from compiling and left `main`'s CI red. They are fixed, and the pinned `rustfmt` output is in the tree rather than in an artifact.

## Available commands

- `lll-agent --version`
- `lll-agent doctor` — check storage under `~/.lllwa`, SQLite, and inbox delivery.
- `lll-agent demo` — demonstrate direct-parent approval with a harmless echo tool.
- `lll-agent demo --route fallback --decision deny --json` — inspect the user-fallback and refusal path.

**This installer is not a model-chat release.** The binary it installs has no provider configuration format, makes no model call and reads no credential. The preview does not ask for API keys or contact a model service. Demo decisions do not grant persistent tool permissions.

## Configuration and resource-data home

The application home is always **`~/.lllwa`** under the current user's home directory, on Linux, macOS, Windows, and Termux. Both `config_dir` and `data_dir` resolve to this root; resources live in `~/.lllwa/resources`. XDG config/data variables and the current working directory do not relocate application data. Executable installation locations below are unchanged.

`doctor --json` reports `app_home`, `config_dir`, `data_dir`, `resources_dir`, and `temp_dir`. Doctor and demo SQLite/inbox scratch files use isolated directories under `~/.lllwa/tmp`, removed when the command finishes. New directories are owner-only (`0700`) on Unix; existing permissions and user files are left unchanged. If the home is missing or an application path is blocked, the command fails instead of writing elsewhere.

This binary has no provider configuration format and no persistent conversation store of its own: these paths establish their common root without pretending those features already exist here. No old config/data directories are automatically migrated or deleted. `--help` and `--version` do not create the application home.

## Install on Linux / macOS / Termux

Run the pinned installer directly over HTTPS (or download it to a fresh file and inspect it first):

```sh
curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL https://github.com/AndyerNotFound/LLL-Agent/releases/download/cli-v0.1.0-preview.4/install.sh | sh
```

Linux and macOS install per user, without `sudo`. Bash, Zsh and POSIX profile PATH setup is supported; open a new terminal after installation. Use `--no-modify-path` to manage PATH yourself. An existing foreign or modified binary is never overwritten. Rerun with `--version VERSION` to select a release. The installer validates SHA256 and executes the verified binary's version check before replacement.

**Termux uses APT**, not a Linux executable. The convenience installer downloads and verifies the Android/Bionic DEB, then runs `apt install`. To install a downloaded package directly:

```sh
apt install ./lll-agent_0.1.0-preview.4_aarch64.deb
```

Termux requirements: Android 7+, aarch64 userspace, standard `com.termux` prefix, and the APT package manager. Custom Termux forks, 32-bit userspace, and Pacman bootstraps are not supported in this preview. There is no APT repository yet: download a new DEB to upgrade; `apt upgrade` alone will not discover these GitHub releases.

## Install on Windows x64

Run the downloaded PowerShell script, without changing machine execution policy permanently:

```powershell
& ([scriptblock]::Create((Invoke-WebRequest -UseBasicParsing -ErrorAction Stop https://github.com/AndyerNotFound/LLL-Agent/releases/download/cli-v0.1.0-preview.4/install.ps1).Content))
```

The ZIP installer uses `%LOCALAPPDATA%\LLL-Agent\bin`. The optional per-user MSI uses a **separate** `%LOCALAPPDATA%\LLL-Agent-MSI\bin` directory and is managed through Windows Installed Apps. Do not mix channels; the script will not adopt an MSI installation.

## Uninstall and data retention

- Linux/macOS script install: `sh install.sh --uninstall` (repeat `--install-dir` if customized).
- Windows script install: `powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -Uninstall`.
- Termux: `apt remove lll-agent`.
- MSI: Windows Installed Apps.

Uninstall never deletes configuration or conversation history. There are no background services, scheduled tasks or telemetry added by these installers.

## Verification and known limits

- Every attachment is listed in `SHA256SUMS`. Release artifacts also receive GitHub OIDC provenance; with a recent GitHub CLI, use `gh attestation verify <file> --repo AndyerNotFound/LLL-Agent`.
- SHA256 from the same HTTPS release detects corruption but is not an independent publisher signature. The initial installer and HTTPS GitHub account remain trust roots.
- This preview has **no Apple Developer ID notarization or Windows Authenticode signature**. Gatekeeper / SmartScreen warnings can occur. Do not disable those security protections to install it.
- CI runs native desktop tests and actual archive installation checks. The Termux job cross-compiles with the Android NDK and validates the DEB's ABI and contents; it does **not** substitute for a physical-device Termux installation test.
- MSI uses Windows' three-part numeric product version; prerelease labels remain in CLI `--version`. This preview should not be used to validate prerelease ordering in Windows Installer.
