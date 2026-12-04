#![forbid(unsafe_code)]

mod args;
mod demo;
mod doctor;

use clap::Parser;
use serde::Serialize;
use std::{
    io::{self, Write},
    process::ExitCode,
};

fn emit<T: Serialize>(value: &T, json: bool, text: &str) -> Result<(), &'static str> {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    if json {
        serde_json::to_writer_pretty(&mut out, value).map_err(|_| "could not write JSON output")?;
        writeln!(out).map_err(|_| "could not write output")?;
    } else {
        writeln!(out, "{text}").map_err(|_| "could not write output")?;
    }
    Ok(())
}

fn run(args: args::Args) -> Result<bool, &'static str> {
    match args.command {
        args::Command::Doctor { json } => {
            let report = doctor::inspect();
            let text = format!(
                "LLL-Agent {} (preview, offline)\nTarget: {}\nTermux: {}\nStorage/inbox/SQLite: {}\nNo model configured or contacted. No credentials read.",
                report.version,
                report.target,
                report.termux,
                if report.success { "PASS" } else { "FAIL" }
            );
            emit(&report, json, &text)?;
            Ok(report.success)
        }
        args::Command::Demo {
            decision,
            route,
            json,
        } => {
            let report = demo::exercise(decision, route)?;
            let text = format!(
                "LLL-Agent approval demo (preview, offline)\nApproval route: {}\nReply: {}\nHandler executions: {}\nCommitted history events: {}\nOnly a harmless echo handler was registered.",
                report.approval_route,
                report.reply_status,
                report.handler_executions,
                report.history_events
            );
            emit(&report, json, &text)?;
            Ok(report.success)
        }
    }
}

fn main() -> ExitCode {
    match run(args::Args::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(message) => {
            // Errors are fixed, non-sensitive messages; never dump environment/arguments.
            eprintln!("lll-agent: {message}");
            ExitCode::FAILURE
        }
    }
}
