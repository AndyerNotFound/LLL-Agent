#!/bin/sh
# Standalone verified installer. Never sources receipts or invokes a compiler.
set -eu
VERSION=0.1.0-preview.1
SHELL=${SHELL:-}
OWNER=AndyerNotFound/LLL-Agent
DIR=
BASE=
LOCAL=0
UNINSTALL=0
MODIFY_PATH=1
STAGE=
LOCK=
OLD=0
CHANGED=0
COMMITTED=0
PROFILE=
PROFILE_CHANGED=0
fail() { printf 'lll-agent installer: %s\n' "$*" >&2; exit 1; }
usage() {
    printf '%s\n' 'Usage: sh install.sh [--version VERSION] [--install-dir DIR] [--no-modify-path] [--uninstall]' \
        'Offline tests only: --allow-local-source --download-base DIRECTORY' \
        'Termux uses APT-managed Android/Bionic DEBs, never Linux archives.'
}
while [ "$#" -gt 0 ]; do
    case "$1" in
        --version|--install-dir|--download-base)
            [ "$#" -ge 2 ] || fail 'missing option value'
            case "$1" in --version) VERSION=$2;; --install-dir) DIR=$2;; --download-base) BASE=$2;; esac
            shift 2;;
        --allow-local-source) LOCAL=1; shift;;
        --uninstall) UNINSTALL=1; shift;;
        --no-modify-path) MODIFY_PATH=0; shift;;
        --help|-h) usage; exit 0;;
        *) fail 'unknown option (see --help)';;
    esac
done
printf '%s\n' "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[A-Za-z0-9]+([.-][A-Za-z0-9]+)*)?$' || fail 'invalid version'
if [ "$LOCAL" -eq 1 ]; then
    case "$BASE" in /*) [ -d "$BASE" ] || fail 'local source not found';; *) fail 'local source must be an absolute directory';; esac
else
    [ -z "$BASE" ] || fail 'custom downloads require explicit --allow-local-source'
    BASE=https://github.com/AndyerNotFound/LLL-Agent/releases/download
fi
OS=$(uname -s)
ARCH=$(uname -m)
TERMUX=0
if [ -n "${TERMUX_VERSION:-}" ] || [ "${PREFIX:-}" = /data/data/com.termux/files/usr ] || [ "$(uname -o 2>/dev/null || :)" = Android ]; then TERMUX=1; fi
if [ "$TERMUX" -eq 1 ]; then
    [ "${PREFIX:-}" = /data/data/com.termux/files/usr ] || fail 'DEBs require the standard com.termux prefix; custom forks are not supported'
    [ -z "$DIR" ] || [ "$DIR" = "$PREFIX/bin" ] || fail 'APT controls the Termux installation directory'
    [ "$(dpkg --print-architecture)" = aarch64 ] || fail 'Termux preview requires aarch64 userspace'
    DIR=$PREFIX/bin
    TARGET=aarch64-linux-android
    if [ "$UNINSTALL" -eq 1 ]; then exec apt remove lll-agent; fi
else
    if [ "$OS" = Linux ]; then
        [ "$(getconf LONG_BIT)" = 64 ] || fail 'Linux preview requires 64-bit userspace'
    fi
    case "$OS:$ARCH" in
        Linux:x86_64) TARGET=x86_64-unknown-linux-musl;;
        Linux:aarch64|Linux:arm64) TARGET=aarch64-unknown-linux-musl;;
        Darwin:x86_64) TARGET=x86_64-apple-darwin;;
        Darwin:arm64|Darwin:aarch64) TARGET=aarch64-apple-darwin;;
        *) fail 'unsupported platform; no files were installed';;
    esac
    [ -n "$DIR" ] || DIR=${HOME:?HOME is required}/.local/bin
fi
case "$DIR" in /*) :;; *) fail 'installation directory must be absolute';; esac
# Receipt/profile formats are line-oriented. Shell metacharacters are quoted.
case "$DIR$BASE${HOME:-}" in *'
'*|*''*) fail 'control characters in paths are unsupported';; esac
DIR=${DIR%/}
[ -n "$DIR" ] && [ "$DIR" != / ] || fail 'unsafe installation directory'
check_path() {
    check=$1
    while [ "$check" != / ] && [ -n "$check" ]; do
        [ ! -L "$check" ] || fail 'refusing a symlink in an installation/profile path'
        check=${check%/*}; [ -n "$check" ] || check=/
    done
}
check_path "$DIR"
mkdir -p "$DIR"
LOCK=$DIR/.lll-agent-install.lock
mkdir "$LOCK" 2>/dev/null || fail 'another install is active, or a previous lock needs manual inspection'
cleanup() {
    status=$?
    recovery_failed=0
    trap - EXIT HUP INT TERM
    if [ "$COMMITTED" -eq 0 ] && [ "$CHANGED" -eq 1 ]; then
        if [ "$OLD" -eq 1 ]; then
            mv -f "$STAGE/old-bin" "$DIR/lll-agent" || recovery_failed=1
            mv -f "$STAGE/old-receipt" "$DIR/.lll-agent-receipt" || recovery_failed=1
        else
            rm -f "$DIR/lll-agent" "$DIR/.lll-agent-receipt"
        fi
    fi
    if [ "$PROFILE_CHANGED" -eq 1 ] && [ "$COMMITTED" -eq 0 ]; then
        if [ -f "$STAGE/old-profile" ]; then cp -p "$STAGE/old-profile" "$PROFILE"; else rm -f "$PROFILE"; fi
    fi
    if [ "$recovery_failed" -eq 1 ]; then
        printf 'Rollback incomplete. Recovery files and lock preserved at: %s\n' "$STAGE" >&2
        exit 1
    fi
    if [ -n "$STAGE" ]; then
        rm -f "$STAGE/archive" "$STAGE/SHA256SUMS" "$STAGE/new-bin" "$STAGE/new-receipt" "$STAGE/old-bin" "$STAGE/old-receipt" "$STAGE/version" "$STAGE/old-profile" "$STAGE/profile" "$STAGE/block" "$STAGE/package.deb"
        rmdir "$STAGE" 2>/dev/null || :
    fi
    rmdir "$LOCK" 2>/dev/null || :
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' HUP TERM
STAGE=$(mktemp -d "$DIR/.lll-agent-stage.XXXXXXXX")
umask 077
hash() {
    if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d ' ' -f 1
    elif command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | cut -d ' ' -f 1
    else fail 'sha256sum or shasum is required'; fi
}
fetch() {
    if [ "$LOCAL" -eq 1 ]; then cp "$BASE/cli-v$VERSION/$1" "$2"
    else curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL --retry 2 --connect-timeout 15 --max-time 180 --max-filesize 104857600 "$BASE/cli-v$VERSION/$1" -o "$2"; fi
}
verify_download() {
    expected=$(awk -v asset="$1" '$2 == asset { n++; h=$1 } END { if(n!=1 || length(h)!=64 || h ~ /[^0-9a-fA-F]/) exit 1; print tolower(h) }' "$STAGE/SHA256SUMS") || fail 'missing, duplicate or invalid checksum'
    [ "$(hash "$2")" = "$expected" ] || fail 'SHA256 mismatch; old installation unchanged'
}
# Package manager owns all Termux lifecycle operations and dependencies.
if [ "$TERMUX" -eq 1 ]; then
    [ ! -e "$DIR/.lll-agent-receipt" ] || fail 'remove the older script-managed install before switching to APT'
    if [ -e "$DIR/lll-agent" ] || [ -L "$DIR/lll-agent" ]; then
        dpkg-query -S "$DIR/lll-agent" 2>/dev/null | grep -q '^lll-agent:' || fail 'foreign binary would be overwritten by APT'
    fi
    DEB_VERSION=$(printf '%s' "$VERSION" | sed 's/-/~/')
    ASSET=lll-agent_${DEB_VERSION}_aarch64.deb
    fetch SHA256SUMS "$STAGE/SHA256SUMS"
    fetch "$ASSET" "$STAGE/package.deb"
    verify_download "$ASSET" "$STAGE/package.deb"
    apt install -y "$STAGE/package.deb" || fail 'APT installation failed'
    [ "$("$DIR/lll-agent" --version)" = "lll-agent $VERSION" ] || fail 'installed APT version did not match'
    printf '%s\n' 'Installed using APT. Uninstall: apt remove lll-agent. Configuration/history are retained.'
    COMMITTED=1
    exit 0
fi
BIN=$DIR/lll-agent
RECEIPT=$DIR/.lll-agent-receipt
PROFILE_OWNED=
if [ -e "$BIN" ] || [ -L "$BIN" ] || [ -e "$RECEIPT" ] || [ -L "$RECEIPT" ]; then
    [ -f "$BIN" ] && [ ! -L "$BIN" ] && [ -f "$RECEIPT" ] && [ ! -L "$RECEIPT" ] || fail 'refusing a foreign or incomplete installation'
    awk -F= 'NF<2 {exit 1} {if(seen[$1]++) exit 1; if($1!="schema" && $1!="owner" && $1!="version" && $1!="target" && $1!="sha256" && $1!="profile") exit 1} END {if(NR!=6) exit 1}' "$RECEIPT" || fail 'invalid receipt'
    get() { sed -n "s/^$1=//p" "$RECEIPT"; }
    [ "$(get schema)" = 1 ] && [ "$(get owner)" = "$OWNER" ] && [ "$(get target)" = "$TARGET" ] || fail 'unrecognized installation owner/target'
    [ "$(get sha256)" = "$(hash "$BIN")" ] || fail 'installed binary was modified; refusing to overwrite/delete it'
    PROFILE_OWNED=$(get profile)
    case "$PROFILE_OWNED" in ''|"${HOME:-}/.profile"|"${HOME:-}/.bashrc"|"${HOME:-}/.bash_profile"|"${HOME:-}/.zshrc") :;; *) fail 'invalid managed profile';; esac
    OLD=1
fi
quote() { printf "'"; printf '%s' "$1" | sed "s/'/'\\\\''/g"; printf "'"; }
if [ "$UNINSTALL" -eq 1 ]; then
    [ "$OLD" -eq 1 ] || fail 'no script-owned installation found'
    PROFILE=$PROFILE_OWNED
else
    PROFILE=$PROFILE_OWNED
    if [ -z "$PROFILE" ] && [ "$MODIFY_PATH" -eq 1 ]; then
        case ":${PATH:-}:" in *":$DIR:"*) :;; *)
            case "${SHELL##*/}" in
                zsh) PROFILE=${HOME:?}/.zshrc;;
                bash) if [ "$OS" = Darwin ]; then PROFILE=${HOME:?}/.bash_profile; else PROFILE=${HOME:?}/.bashrc; fi;;
                sh|dash|'') PROFILE=${HOME:?}/.profile;;
                *) printf '%s\n' 'Shell PATH automation unavailable; use --no-modify-path and configure PATH manually.' >&2; fail 'unsupported shell for PATH modification';;
            esac;;
        esac
    fi
fi
if [ -n "$PROFILE" ]; then
    check_path "$PROFILE"
    [ ! -e "$PROFILE" ] || [ -f "$PROFILE" ] || fail 'profile is not a regular file'
    {
        printf '%s\n' '# >>> LLL-Agent managed PATH >>>'
        printf 'export PATH='; quote "$DIR"; printf ':"$PATH"\n'
        printf '%s\n' '# <<< LLL-Agent managed PATH <<<'
    } > "$STAGE/block"
    if [ -f "$PROFILE" ]; then cp -p "$PROFILE" "$STAGE/old-profile"; else : > "$STAGE/old-profile"; fi
    # A marker we do not own, or a changed block, must not be edited silently.
    if grep -qF '# >>> LLL-Agent managed PATH >>>' "$STAGE/old-profile"; then
        [ -n "$PROFILE_OWNED" ] || fail 'foreign PATH block present'
        awk '/^# >>> LLL-Agent managed PATH >>>$/ {p=1} p {print} /^# <<< LLL-Agent managed PATH <<<$/{p=0}' "$STAGE/old-profile" > "$STAGE/profile"
        cmp -s "$STAGE/profile" "$STAGE/block" || fail 'managed PATH block was modified; refusing profile edits'
        if [ "$UNINSTALL" -eq 1 ]; then
            awk '/^# >>> LLL-Agent managed PATH >>>$/ {p=1; next} /^# <<< LLL-Agent managed PATH <<<$/{p=0; next} !p {print}' "$STAGE/old-profile" > "$STAGE/profile"
        else
            cp "$STAGE/old-profile" "$STAGE/profile"
        fi
    else
        cp "$STAGE/old-profile" "$STAGE/profile"
        if [ "$UNINSTALL" -eq 0 ]; then printf '\n' >> "$STAGE/profile"; cat "$STAGE/block" >> "$STAGE/profile"; fi
    fi
fi
if [ "$UNINSTALL" -eq 0 ]; then
    ASSET=lll-agent-$TARGET.tar.gz
    fetch SHA256SUMS "$STAGE/SHA256SUMS"
    fetch "$ASSET" "$STAGE/archive"
    verify_download "$ASSET" "$STAGE/archive"
    MEMBER=lll-agent-$TARGET/lll-agent
    tar -tzf "$STAGE/archive" | awk -v member="$MEMBER" '$0==member {n++} END {exit n!=1}' || fail 'archive binary missing or duplicated'
    type=$(tar -tvzf "$STAGE/archive" "$MEMBER" | cut -c 1)
    [ "$type" = - ] || fail 'archive binary is not a regular file'
    tar -xOzf "$STAGE/archive" "$MEMBER" > "$STAGE/new-bin"
    chmod 755 "$STAGE/new-bin"
    # Execute only the verified artifact, with a hard upper bound and exact PID.
    "$STAGE/new-bin" --version > "$STAGE/version" 2>&1 &
    probe=$!
    (sleep 10; kill -TERM "$probe" 2>/dev/null || :) >/dev/null 2>&1 &
    timer=$!
    if wait "$probe"; then rc=0; else rc=$?; fi
    kill "$timer" 2>/dev/null || :
    wait "$timer" 2>/dev/null || :
    [ "$rc" -eq 0 ] && [ "$(cat "$STAGE/version")" = "lll-agent $VERSION" ] || fail 'artifact could not run or returned the wrong version'
    printf 'schema=1\nowner=%s\nversion=%s\ntarget=%s\nsha256=%s\nprofile=%s\n' "$OWNER" "$VERSION" "$TARGET" "$(hash "$STAGE/new-bin")" "$PROFILE" > "$STAGE/new-receipt"
fi
if [ "$OLD" -eq 1 ]; then cp -p "$BIN" "$STAGE/old-bin"; cp -p "$RECEIPT" "$STAGE/old-receipt"; fi
CHANGED=1
if [ "$UNINSTALL" -eq 1 ]; then rm "$BIN" "$RECEIPT"
else mv -f "$STAGE/new-bin" "$BIN"; mv -f "$STAGE/new-receipt" "$RECEIPT"; fi
if [ -n "$PROFILE" ]; then
    PROFILE_CHANGED=1
    # Copy back preserves the profile's existing permissions.
    cat "$STAGE/profile" > "$PROFILE"
fi
COMMITTED=1
if [ "$UNINSTALL" -eq 1 ]; then printf '%s\n' 'Removed script-owned binary and PATH block. Configuration/history retained.'
else printf 'Installed lll-agent %s at %s\nOpen a new terminal to refresh PATH. Run: lll-agent doctor\n' "$VERSION" "$BIN"; fi
