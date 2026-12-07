# LLL-Agent CLI 0.1.0-preview.3

This preview makes the CLI's application home explicit and safe: diagnostics and approval demos now use `~/.lllwa` consistently, preserve existing user data, and clean up only their own scratch directories. It also carries the verified publication gates from Preview.2, including GitHub-safe Termux attachment names and exact draft asset verification.

**Native installation preview:** run offline diagnostics and exercise real hierarchical tool approval without installing Rust, Java, Node, or a compiler.

## Available commands

- `lll-agent --version`
- `lll-agent doctor` — check storage under `~/.lllwa`, SQLite, and inbox delivery.
- `lll-agent demo` — demonstrate direct-parent approval with a harmless echo tool.
- `lll-agent demo --route fallback --decision deny --json` — inspect the user-fallback and refusal path.

This is **not a model-chat release**. Provider configuration, model calls, streaming chat, and the complete agent runtime are not yet implemented. The preview does not ask for API keys or contact a model service. Demo decisions do not grant persistent tool permissions.

## Configuration and resource-data home

The application home is always **`~/.lllwa`** under the current user's home directory, on Linux, macOS, Windows, and Termux. Both `config_dir` and `data_dir` resolve to this root; resources live in `~/.lllwa/resources`. XDG config/data variables and the current working directory do not relocate application data. Executable installation locations below are unchanged.

`doctor --json` reports `app_home`, `config_dir`, `data_dir`, `resources_dir`, and `temp_dir`. Doctor and demo SQLite/inbox scratch files now use isolated directories under `~/.lllwa/tmp`, removed when the command finishes. New directories are owner-only (`0700`) on Unix; existing permissions and user files are left unchanged. If the home is missing or an application path is blocked, the command fails instead of writing elsewhere.

The preview still has no provider configuration format or persistent conversation store: these paths establish their common root without pretending those features already exist. No old config/data directories are automatically migrated or deleted. `--help` and `--version` do not create the application home.

## Install on Linux / macOS / Termux

Run the pinned installer directly over HTTPS (or download it to a fresh file and inspect it first):

```sh
curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL https://github.com/AndyerNotFound/LLL-Agent/releases/download/cli-v0.1.0-preview.3/install.sh | sh
```

Linux and macOS install per user, without `sudo`. Bash, Zsh and POSIX profile PATH setup is supported; open a new terminal after installation. Use `--no-modify-path` to manage PATH yourself. An existing foreign or modified binary is never overwritten. Rerun with `--version VERSION` to select a release. The installer validates SHA256 and executes the verified binary's version check before replacement.

**Termux uses APT**, not a Linux executable. The convenience installer downloads and verifies the Android/Bionic DEB, then runs `apt install`. To install a downloaded package directly:

```sh
apt install ./lll-agent_0.1.0-preview.3_aarch64.deb
```

Termux requirements: Android 7+, aarch64 userspace, standard `com.termux` prefix, and the APT package manager. Custom Termux forks, 32-bit userspace, and Pacman bootstraps are not supported in this preview. There is no APT repository yet: download a new DEB to upgrade; `apt upgrade` alone will not discover these GitHub releases.

## Install on Windows x64

Run the downloaded PowerShell script, without changing machine execution policy permanently:

```powershell
& ([scriptblock]::Create((Invoke-WebRequest -UseBasicParsing -ErrorAction Stop https://github.com/AndyerNotFound/LLL-Agent/releases/download/cli-v0.1.0-preview.3/install.ps1).Content))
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
- MSI uses Windows' three-part numeric product version; prerelease labels remain in CLI `--version`. This first preview should not be used to validate prerelease ordering in Windows Installer.
