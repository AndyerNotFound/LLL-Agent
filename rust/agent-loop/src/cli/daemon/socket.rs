//! Filesystem-authorized, same-UID local IPC without unsafe code or new deps.
use fs2::FileExt;
use std::env;
use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::thread;

use super::frames::IO_TIMEOUT;

#[derive(Clone, Copy)]
struct Identity {
    dev: u64,
    ino: u64,
    uid: u32,
}

impl Identity {
    fn of(metadata: &Metadata) -> Self {
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            uid: metadata.uid(),
        }
    }
    fn matches(self, metadata: &Metadata) -> bool {
        self.dev == metadata.dev() && self.ino == metadata.ino() && self.uid == metadata.uid()
    }
}

/// A create_new marker's owner is the process's effective UID, including on
/// macOS where /proc is unavailable. No environment UID or PATH helper is trusted.
pub(super) fn effective_uid() -> Result<u32, String> {
    let directory = fs::canonicalize(env::temp_dir())
        .map_err(|_| "could not inspect the temporary directory")?;
    for _ in 0..16 {
        let path = directory.join(format!(
            ".lll-agent-uid-{}-{:016x}{:016x}",
            std::process::id(),
            fastrand::u64(..),
            fastrand::u64(..)
        ));
        let file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err("could not determine the effective user safely".into()),
        };
        let metadata = file
            .metadata()
            .map_err(|_| "could not inspect the user marker")?;
        let identity = Identity::of(&metadata);
        // Remove only the exact regular file created by this invocation.
        if fs::symlink_metadata(&path)
            .is_ok_and(|current| current.file_type().is_file() && identity.matches(&current))
        {
            fs::remove_file(&path).map_err(|_| "could not remove the user marker")?;
            return Ok(metadata.uid());
        }
        return Err("the user marker changed unexpectedly".into());
    }
    Err("could not create a private user marker".into())
}

pub(super) fn resolve(path: Option<PathBuf>, uid: u32) -> Result<PathBuf, String> {
    let path = if let Some(path) = path {
        path
    } else if let Some(runtime) = env::var_os("XDG_RUNTIME_DIR") {
        if runtime.is_empty() || !Path::new(&runtime).is_absolute() {
            return Err("XDG_RUNTIME_DIR must be an absolute private directory".into());
        }
        let base = absolute(Path::new(&runtime))?;
        // XDG's base itself must be private; do not fall back on an unsafe value.
        private_directory(&base, uid)?;
        base.join("lll-agent/agent.sock")
    } else {
        // Resolve the OS temp alias once (e.g. /var -> /private/var on macOS).
        fs::canonicalize(env::temp_dir())
            .map_err(|_| "could not resolve the temporary directory")?
            .join(format!("lll-agent-{uid}/agent.sock"))
    };
    let path = absolute(&path)?;
    if path.file_name().is_none() {
        return Err("socket path must name a file".into());
    }
    Ok(path)
}

fn absolute(path: &Path) -> Result<PathBuf, String> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .map_err(|_| "could not resolve the socket directory")?
            .join(path)
    };
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::RootDir | Component::Normal(_) => clean.push(component.as_os_str()),
            Component::CurDir => {}
            _ => return Err("socket paths must not contain parent-directory components".into()),
        }
    }
    Ok(clean)
}

/// Reject symlink components and ancestors another untrusted user could rename.
/// Root-owned sticky temp ancestors are allowed; the leaf still must be 0700.
fn ancestors(path: &Path, uid: u32) -> Result<(), String> {
    let mut current = PathBuf::new();
    for part in path.components() {
        current.push(part.as_os_str());
        let metadata =
            fs::symlink_metadata(&current).map_err(|_| "socket ancestor is unavailable")?;
        let mode = metadata.mode();
        if !metadata.file_type().is_dir()
            || (metadata.uid() != uid && metadata.uid() != 0)
            || (mode & 0o022 != 0 && !(metadata.uid() == 0 && mode & 0o1000 != 0))
        {
            return Err("socket ancestors must be trusted directories, not symlinks".into());
        }
    }
    Ok(())
}

fn private_directory(path: &Path, uid: u32) -> Result<Identity, String> {
    ancestors(path, uid)?;
    let metadata = fs::symlink_metadata(path).map_err(|_| "socket parent is unavailable")?;
    if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o7777 != 0o700 {
        return Err("socket parent must be owned by the effective user with mode 0700".into());
    }
    Ok(Identity::of(&metadata))
}

fn inspect_socket(path: &Path, uid: u32) -> Result<Identity, String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| "daemon socket is unavailable; start the foreground daemon explicitly")?;
    if !metadata.file_type().is_socket()
        || metadata.uid() != uid
        || metadata.mode() & 0o7777 != 0o600
    {
        return Err("daemon socket must be an owned mode-0600 Unix socket, not a symlink".into());
    }
    Ok(Identity::of(&metadata))
}

pub(super) struct Lease {
    path: PathBuf,
    parent: Identity,
    socket: Option<Identity>,
    // Never unlink this file: replacing its inode could allow two lock holders.
    _lock: File,
}

impl Lease {
    pub(super) fn bind(path: &Path, uid: u32) -> Result<(UnixListener, Self), String> {
        let parent = path.parent().ok_or("socket path has no parent")?;
        if let Some(ancestor) = parent.parent() {
            ancestors(ancestor, uid)?;
        }
        match DirBuilder::new().mode(0o700).create(parent) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err("could not create the private socket parent".into()),
        }
        let parent_identity = private_directory(parent, uid)?;
        let mut lock_name: OsString = path
            .file_name()
            .ok_or("socket path has no filename")?
            .to_os_string();
        lock_name.push(".lock");
        let lock_path = parent.join(lock_name);
        let existing = match fs::symlink_metadata(&lock_path) {
            Ok(metadata) => {
                validate_lock(&metadata, uid)?;
                Some(Identity::of(&metadata))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return Err("could not inspect the daemon lock".into()),
        };
        let mut options = OpenOptions::new();
        options.read(true).write(true).mode(0o600);
        if existing.is_none() {
            options.create_new(true);
        }
        let lock = options
            .open(&lock_path)
            .map_err(|_| "could not open the daemon lock safely")?;
        let metadata = lock
            .metadata()
            .map_err(|_| "could not inspect the daemon lock")?;
        validate_lock(&metadata, uid)?;
        let lock_identity = Identity::of(&metadata);
        if existing.is_some_and(|identity| !identity.matches(&metadata))
            || !fs::symlink_metadata(&lock_path).is_ok_and(|current| {
                current.file_type().is_file() && lock_identity.matches(&current)
            })
        {
            return Err("daemon lock changed unexpectedly".into());
        }
        lock.try_lock_exclusive()
            .map_err(|_| "another daemon holds this socket lock")?;
        if !parent_identity
            .matches(&fs::symlink_metadata(parent).map_err(|_| "socket parent changed")?)
        {
            return Err("socket parent changed unexpectedly".into());
        }
        match fs::symlink_metadata(path) {
            Ok(_) => {
                return Err(
                    "socket path already exists; stale sockets are never removed automatically"
                        .into(),
                )
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err("could not inspect the socket path".into()),
        }
        let listener = UnixListener::bind(path).map_err(|_| "could not bind the daemon socket")?;
        let metadata =
            fs::symlink_metadata(path).map_err(|_| "could not inspect the bound socket")?;
        if !metadata.file_type().is_socket() || metadata.uid() != uid {
            return Err("bound socket changed unexpectedly".into());
        }
        let socket_identity = Identity::of(&metadata);
        let lease = Self {
            path: path.to_path_buf(),
            parent: parent_identity,
            socket: Some(socket_identity),
            _lock: lock,
        };
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|_| "could not protect the daemon socket")?;
        if !socket_identity
            .matches(&fs::symlink_metadata(path).map_err(|_| "bound socket changed")?)
        {
            return Err("bound socket changed unexpectedly".into());
        }
        listener
            .set_nonblocking(true)
            .map_err(|_| "could not configure the daemon listener")?;
        Ok((listener, lease))
    }
}

fn validate_lock(metadata: &Metadata, uid: u32) -> Result<(), String> {
    if !metadata.file_type().is_file()
        || metadata.uid() != uid
        || metadata.nlink() != 1
        || metadata.mode() & 0o7777 != 0o600
    {
        return Err("daemon lock must be an owned single-link mode-0600 regular file".into());
    }
    Ok(())
}

impl Lease {
    pub(super) fn cleanup(&mut self) {
        // At most one unlink attempt. A second cleanup after the old inode was
        // freed could mistake an inode-reused replacement for the original.
        let Some(socket) = self.socket.take() else {
            return;
        };
        let Some(parent) = self.path.parent() else {
            return;
        };
        let same_parent = fs::symlink_metadata(parent)
            .is_ok_and(|metadata| metadata.file_type().is_dir() && self.parent.matches(&metadata));
        if same_parent
            && fs::symlink_metadata(&self.path)
                .is_ok_and(|metadata| metadata.file_type().is_socket() && socket.matches(&metadata))
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.cleanup();
    }
}

/// Like [`connect`], but a missing socket means "no daemon" instead of an error.
/// An existing but unsafe or refusing endpoint is still an error: falling back to a
/// local store after a partial IPC attempt could split one conversation across writers.
pub(super) fn connect_optional(path: PathBuf, uid: u32) -> Result<Option<UnixStream>, String> {
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("daemon socket is unavailable; start it explicitly".into()),
        Ok(_) => connect(path, uid).map(Some),
    }
}

pub(super) fn connect(path: PathBuf, uid: u32) -> Result<UnixStream, String> {
    let parent = path.parent().ok_or("socket path has no parent")?;
    let parent_identity = private_directory(parent, uid)?;
    let socket_identity = inspect_socket(&path, uid)?;
    let (send, receive) = mpsc::sync_channel(1);
    let connect_path = path.clone();
    // std has no UnixStream::connect_timeout. A single detached attempt bounds
    // the foreground client even when a same-UID server fills its listen backlog.
    thread::Builder::new()
        .name("lll-ipc-connect".into())
        .spawn(move || {
            let _ = send.send(UnixStream::connect(connect_path));
        })
        .map_err(|_| "could not start the local connection")?;
    let stream = receive
        .recv_timeout(IO_TIMEOUT)
        .map_err(|_| "daemon connection timed out")?
        .map_err(|_| "daemon is unavailable; start it explicitly")?;
    if !parent_identity.matches(&fs::symlink_metadata(parent).map_err(|_| "socket parent changed")?)
        || !socket_identity.matches(&fs::symlink_metadata(&path).map_err(|_| "socket changed")?)
    {
        return Err("daemon socket changed during connection".into());
    }
    inspect_socket(&path, uid)?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_never_removes_a_replacement_socket_or_regular_file() {
        let base = fs::canonicalize("/tmp")
            .unwrap()
            .join(format!("lll-lease-{:016x}", fastrand::u64(..)));
        let path = base.join("agent.sock");
        let uid = effective_uid().unwrap();
        let (listener, lease) = Lease::bind(&path, uid).unwrap();
        fs::remove_file(&path).unwrap();
        let replacement = UnixListener::bind(&path).unwrap();
        drop(lease);
        assert!(path.exists());
        drop((listener, replacement));
        fs::remove_file(&path).unwrap();
        let (listener, lease) = Lease::bind(&path, uid).unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"replacement").unwrap();
        drop((listener, lease));
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
        fs::remove_file(&path).unwrap();
        let (listener, mut lease) = Lease::bind(&path, uid).unwrap();
        assert!(private_directory(&base, uid.wrapping_add(1)).is_err());
        assert!(inspect_socket(&path, uid.wrapping_add(1)).is_err());
        lease.cleanup();
        assert!(
            lease.socket.is_none(),
            "cleanup must consume its unlink authority"
        );
        let replacement = UnixListener::bind(&path).unwrap();
        drop((listener, lease));
        assert!(path.exists(), "Drop must not repeat a completed cleanup");
        drop(replacement);
        fs::remove_dir_all(base).unwrap();
    }
}
