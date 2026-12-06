//! Explicit foreground daemon. Clients never construct or start a server.
#[cfg(unix)]
mod frames;
#[cfg(unix)]
mod socket;
#[cfg(unix)]
mod supervisor;
#[cfg(unix)]
mod unix;

use super::args::{ClientArgs, DaemonArgs};
use super::protocol::{Request, Response};
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

pub(super) fn run(args: DaemonArgs) -> Result<(), String> {
    #[cfg(unix)]
    {
        unix::run(args)
    }
    #[cfg(not(unix))]
    {
        let _ = args;
        Err("the local daemon is unsupported on this operating system (Unix required)".into())
    }
}
pub(super) fn client(args: ClientArgs, output: &mut impl Write) -> Result<(), String> {
    #[cfg(unix)]
    {
        unix::client(args, output)
    }
    #[cfg(not(unix))]
    {
        let _ = (args, output);
        Err("local daemon clients are unsupported on this operating system (Unix required)".into())
    }
}

/// Send one request if a daemon socket exists. Used by the task CLI, which falls back
/// to a local store only when no daemon is running.
pub(super) fn exchange_optional(
    socket: Option<PathBuf>,
    request: &Request,
    timeout: Duration,
) -> Result<Option<Response>, String> {
    #[cfg(unix)]
    {
        unix::exchange_optional(socket, request, timeout)
    }
    #[cfg(not(unix))]
    {
        let _ = (socket, request, timeout);
        Err("local daemon clients are unsupported on this operating system (Unix required)".into())
    }
}
