//! The `/` command table.
//!
//! One table serves three readers: the completion popup, `/help`, and the
//! worker's dispatch. A command that exists in one and not the others is a bug
//! nobody can see, so there is exactly one list and everything derives from it.
//!
//! # Who runs a command
//!
//! `help`, `clear`, `render` and `quit` are local: they change the view or the
//! process and need nothing from the agent. Everything else is an
//! [`Invocation`] forwarded to the worker, because the answer lives with the
//! session — the model route, the workspace, the tool registry — and a copy in
//! the interface would be a second truth that drifts.

use super::completion::{Candidate, Kind};
use super::world::Report;
use super::wrap;

/// What a command accepts after its name, for argument completion.
///
/// Only arguments that change what the command does are listed. `/tools` reads
/// no argument, so it offers none: a completion that fills in a word the command
/// ignores is a promise the command does not keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Argument {
    None,
    /// A provider route, as `/model <route>`.
    Route,
    /// `on` or `off`, as `/render on`.
    Toggle,
}

/// One entry of the table.
pub struct Command {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    /// How the command is written, including its argument, for `/help`.
    pub usage: &'static str,
    pub summary: &'static str,
    pub argument: Argument,
    /// Whether the command changes the session. A mutating command is refused
    /// while a turn runs, because re-registering tools or switching a route
    /// under a live request is a race the user did not ask for.
    pub mutates: bool,
}

/// Every command, in the order `/help` lists them.
pub const COMMANDS: &[Command] = &[
    Command {
        name: "help",
        aliases: &["?"],
        usage: "/help",
        summary: "list the commands",
        argument: Argument::None,
        mutates: false,
    },
    Command {
        name: "new",
        aliases: &[],
        usage: "/new",
        summary: "start a new conversation",
        argument: Argument::None,
        mutates: true,
    },
    Command {
        name: "clear",
        aliases: &[],
        usage: "/clear",
        summary: "clear this view; the model keeps its history",
        argument: Argument::None,
        mutates: false,
    },
    Command {
        name: "model",
        aliases: &[],
        usage: "/model [route]",
        summary: "show or switch the model route",
        argument: Argument::Route,
        mutates: true,
    },
    Command {
        name: "providers",
        aliases: &[],
        usage: "/providers",
        summary: "list the routes this session can use",
        argument: Argument::None,
        mutates: false,
    },
    Command {
        name: "settings",
        aliases: &[],
        usage: "/settings",
        summary: "show the effective endpoint settings",
        argument: Argument::None,
        mutates: false,
    },
    Command {
        name: "workspace",
        aliases: &[],
        usage: "/workspace [path]",
        summary: "show or change the workspace root",
        argument: Argument::None,
        mutates: true,
    },
    Command {
        name: "tools",
        aliases: &[],
        usage: "/tools",
        summary: "list the registered tools",
        argument: Argument::None,
        mutates: false,
    },
    Command {
        name: "session",
        aliases: &[],
        usage: "/session",
        summary: "show the session identifiers",
        argument: Argument::None,
        mutates: false,
    },
    Command {
        name: "refresh",
        aliases: &[],
        usage: "/refresh",
        summary: "rescan the workspace for @ references",
        argument: Argument::None,
        mutates: false,
    },
    Command {
        name: "render",
        aliases: &[],
        usage: "/render [on|off]",
        summary: "turn rich rendering on or off",
        argument: Argument::Toggle,
        mutates: false,
    },
    Command {
        name: "quit",
        aliases: &["exit"],
        usage: "/quit",
        summary: "leave the interface",
        argument: Argument::None,
        mutates: false,
    },
];

/// A command the interface asks the session to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invocation {
    /// The canonical name, with aliases already resolved.
    pub name: String,
    /// Everything after the name, trimmed. Empty when the command has no
    /// argument.
    pub argument: String,
}

/// Resolve a typed name, including an alias.
pub fn find(name: &str) -> Option<&'static Command> {
    COMMANDS
        .iter()
        .find(|command| command.name == name || command.aliases.contains(&name))
}

/// Split a draft that starts with `/` into a name and an argument.
///
/// Returns `None` for anything that is not a command line, which is what keeps
/// a message such as `/usr/local is missing` a message.
pub fn parse(text: &str) -> Option<(String, String)> {
    let rest = text.trim().strip_prefix('/')?;
    let (name, argument) = match rest.find(char::is_whitespace) {
        Some(index) => (&rest[..index], rest[index..].trim()),
        None => (rest, ""),
    };
    Some((name.to_owned(), argument.to_owned()))
}

/// Every command, as completion candidates.
///
/// A name is inserted exactly as written, with no trailing space. Adding one
/// would end the word the list is completing, so cycling past a command that
/// takes an argument would dump the user into argument completion and the rest
/// of the list would be unreachable. The space is the user's to type, which is
/// also what a Minecraft prompt does.
pub fn candidates() -> Vec<Candidate> {
    COMMANDS
        .iter()
        .map(|command| Candidate::new(format!("/{}", command.name), command.summary, Kind::Command))
        .collect()
}

/// The candidates for a command's argument, given what the session knows.
pub fn argument_candidates(command: &str, routes: &[String]) -> Vec<Candidate> {
    let Some(command) = find(command) else {
        return Vec::new();
    };
    match command.argument {
        Argument::None => Vec::new(),
        Argument::Route => routes
            .iter()
            .map(|route| Candidate::new(route.clone(), "route", Kind::Argument))
            .collect(),
        Argument::Toggle => vec![
            Candidate::new("on", "rich text", Kind::Argument),
            Candidate::new("off", "plain text", Kind::Argument),
        ],
    }
}

/// The `/help` block.
///
/// The usage column is padded so the summaries line up, which is the whole point
/// of a table: a list of names and prose in ragged columns is harder to scan
/// than no list at all.
pub fn help_report() -> Report {
    let width = COMMANDS
        .iter()
        .map(|command| wrap::width(command.usage))
        .max()
        .unwrap_or(0);
    let lines = COMMANDS
        .iter()
        .map(|command| {
            format!(
                "  {:width$}  {}",
                command.usage,
                command.summary,
                width = width
            )
        })
        .collect();
    Report::info("commands").with_lines(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_named_command_is_findable() {
        for command in COMMANDS {
            assert_eq!(
                find(command.name).map(|found| found.name),
                Some(command.name)
            );
        }
    }

    #[test]
    fn aliases_resolve_to_the_canonical_name() {
        assert_eq!(find("?").map(|command| command.name), Some("help"));
        assert_eq!(find("exit").map(|command| command.name), Some("quit"));
        assert!(find("nope").is_none());
    }

    #[test]
    fn a_command_line_is_split_into_a_name_and_an_argument() {
        assert_eq!(parse("/model fast"), Some(("model".into(), "fast".into())));
        assert_eq!(
            parse("/workspace  /tmp/x "),
            Some(("workspace".into(), "/tmp/x".into()))
        );
        assert_eq!(parse("/tools"), Some(("tools".into(), String::new())));
    }

    #[test]
    fn a_message_that_merely_starts_with_a_slash_is_not_a_command() {
        // The first word is `usr/local`, so no command matches it and the
        // remaining words make it a message rather than a typo.
        assert_eq!(
            parse("/usr/local is missing"),
            Some(("usr/local".into(), "is missing".into()))
        );
        assert_eq!(parse("hello"), None);
        assert_eq!(parse(" /help"), Some(("help".into(), String::new())));
    }

    #[test]
    fn a_command_with_no_name_parses_to_an_empty_name() {
        assert_eq!(parse("/"), Some((String::new(), String::new())));
    }

    #[test]
    fn completion_lists_every_command_with_a_summary() {
        let candidates = candidates();
        assert_eq!(candidates.len(), COMMANDS.len());
        assert_eq!(candidates[0].display, "/help");
        assert!(candidates
            .iter()
            .all(|candidate| !candidate.detail.is_empty()));
    }

    #[test]
    fn only_commands_that_take_an_argument_offer_candidates() {
        let routes = vec!["fast".to_owned(), "deep".to_owned()];
        assert!(argument_candidates("help", &routes).is_empty());
        assert_eq!(argument_candidates("model", &routes).len(), 2);
        assert!(argument_candidates("tools", &routes).is_empty());
        assert!(argument_candidates("nope", &routes).is_empty());
    }

    #[test]
    fn the_render_command_offers_the_two_states_it_accepts() {
        let candidates = argument_candidates("render", &[]);
        assert_eq!(
            candidates
                .iter()
                .map(|candidate| candidate.insert.as_str())
                .collect::<Vec<_>>(),
            vec!["on", "off"]
        );
    }

    #[test]
    fn the_help_block_aligns_its_usage_column() {
        let report = help_report();
        assert_eq!(report.title, "commands");
        assert_eq!(report.lines.len(), COMMANDS.len());
        assert!(!report.failed);
        // Every summary starts at the same column because the usage column is
        // padded to the widest entry: two spaces of indent, the usage, two
        // spaces of gap.
        let width = COMMANDS
            .iter()
            .map(|command| command.usage.len())
            .max()
            .unwrap_or(0);
        for (line, command) in report.lines.iter().zip(COMMANDS) {
            assert!(line.starts_with("  "), "{line}");
            assert!(
                line[2 + width + 2..].starts_with(command.summary),
                "{line} does not carry {:?} at the summary column",
                command.summary
            );
        }
    }

    #[test]
    fn the_only_mutating_commands_are_the_ones_that_change_the_session() {
        let mutating = COMMANDS
            .iter()
            .filter(|command| command.mutates)
            .map(|command| command.name)
            .collect::<Vec<_>>();
        assert_eq!(mutating, vec!["new", "model", "workspace"]);
    }
}
