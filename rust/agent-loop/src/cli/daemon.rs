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
use std::io::Write;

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
