//! The interactive terminal interface.
//!
//! One scrolling conversation log, one input box, one status line. Everything
//! above the terminal layer is pure: [`editor`], [`wrap`], [`key`] and
//! [`transcript`] take data and return data, so the whole interface is testable
//! without a pseudo-terminal.
//!
//! # Layout
//!
//! ```text
//! ┌───────────────────────────────────────────┐
//! │ model · workspace root         conversation│
//! ├───────────────────────────────────────────┤
//! │ conversation, scrolled to the newest line │
//! │ …                                         │
//! │ ┌───────────────────────────────────────┐ │
//! │ │ completion popup, overlaid on the log  │ │
//! │ └───────────────────────────────────────┘ │
//! ├───────────────────────────────────────────┤
//! │ the message being typed                   │
//! ├───────────────────────────────────────────┤
//! │ status / approval prompt / scroll hint     │
//! └───────────────────────────────────────────┘
//! ```
//!
//! # Completion and commands
//!
//! [`completion`] holds the candidate list and the popup; [`commands`] is the one
//! table of `/` commands; [`files`] indexes the workspace for `@` references.
//! [`world`] is the snapshot both of them read.
//!
//! # Why it is not a dashboard
//!
//! A chat log is a stream, not a set of panes. The alternate screen is used so a
//! repaint never leaves debris in the shell history, but the content is linear:
//! no focus model, no key bindings to memorise. That is also what makes it work
//! over a slow link and inside `tmux`.
//!
//! # Testing
//!
//! [`Session`] owns the whole event loop except the terminal itself: it takes
//! keys and updates and returns a [`Control`] value. [`run`] is a thin driver
//! around it, so the loop's behaviour is covered by ordinary unit tests with a
//! recording host and no pseudo-terminal.
//!
//! # Why dead code is allowed here
//!
//! This module is a binary crate's private library: `lll-agent` has no external
//! consumer, so every accessor that only the tests drive — `Session::app`,
//! `App::status`, `Editor::cursor_column`, `Terminal::move_to` — reads as dead
//! code to rustc. They are the vocabulary the tests are written in, and the
//! alternative is annotating twenty items with `cfg(test)` twins of themselves.
//! The allow covers this module only; the rest of the crate keeps the lint.
#![allow(dead_code)]

pub mod app;
pub mod commands;
pub mod completion;
pub mod editor;
pub mod files;
pub mod key;
pub mod render;
pub mod term;
pub mod transcript;
pub mod world;
pub mod wrap;

pub use app::{draw, Action, App, Decision, Frame, Update};
pub use commands::Invocation;
pub use key::{decode, Key};
pub use term::{Size, Terminal};
pub use world::{Report, World};

use std::io::BufRead;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::time::Duration;

/// How long the input loop waits for a key before redrawing.
///
/// A tick is also what lets a worker update reach the screen while the user is
/// not typing, so it must be short enough to feel immediate and long enough not
/// to spin: 30 ms is under two frames at 60 Hz.
const TICK: Duration = Duration::from_millis(30);

/// What the interface asks the caller to do.
///
/// The interface never calls the agent itself: it reports intent and the caller
/// owns the turn, which keeps the TUI independent of the loop's threading.
pub trait Host {
    /// Start a turn for this message. Returns immediately; progress arrives
    /// through the channel the host was given.
    fn submit(&mut self, message: String);
    /// Stop the running turn.
    fn abort(&mut self);
    /// Answer a pending approval.
    fn decide(&mut self, decision: Decision);

    /// Collect anything the worker produced outside the update channel.
    ///
    /// The loop reports model text through deltas but says nothing about tools,
    /// so a tool that takes twenty seconds would leave the screen blank. The
    /// driver calls this every frame; the default is empty, which is what a test
    /// double and a worker that reports everything inline both want.
    fn poll(&mut self) -> Vec<Update> {
        Vec::new()
    }

    /// Run a `/` command the session has to answer.
    ///
    /// The interface decides nothing about the session: it forwards the
    /// invocation and the answer arrives as [`Update::Report`], which keeps one
    /// path for both a command and a turn.
    fn command(&mut self, invocation: Invocation) {
        let _ = invocation;
    }

    /// What the session is, for completion and the header.
    ///
    /// A default empty world is correct for a test double: completion finds
    /// nothing, and the header says so instead of inventing a model name.
    fn world(&mut self) -> World {
        World::default()
    }
}

/// What the driver should do after handling input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// Keep going.
    Continue,
    /// Leave the interface.
    Quit,
}

/// The event loop, minus the terminal.
pub struct Session<H: Host> {
    app: App,
    host: H,
    size: Size,
}

impl<H: Host> Session<H> {
    pub fn new(mut host: H, size: Size) -> Self {
        let mut app = App::new(size.columns, size.transcript_rows());
        app.set_world(host.world());
        Self { app, host, size }
    }

    pub fn app(&self) -> &App {
        &self.app
    }

    /// Turn rich rendering on or off for the whole session.
    pub fn set_rich(&mut self, rich: bool) {
        self.app.set_rich(rich);
    }

    /// Apply one update directly, bypassing the channel.
    ///
    /// Used by the driver after draining, and by tests that need a specific
    /// state without a worker.
    pub fn apply(&mut self, update: Update) {
        self.app.apply(update);
    }

    pub fn host(&self) -> &H {
        &self.host
    }

    /// Apply a new terminal size.
    pub fn resize(&mut self, size: Size) {
        self.size = size;
        self.app.resize(size.columns, size.transcript_rows());
    }

    pub fn size(&self) -> Size {
        self.size
    }

    /// Handle one key, dispatching the resulting intent to the host.
    pub fn key(&mut self, key: Key) -> Control {
        match self.app.handle(key) {
            Action::None => Control::Continue,
            Action::Submit(message) => {
                self.app.remember(&message);
                self.host.submit(message);
                Control::Continue
            }
            Action::Decide(decision) => {
                self.host.decide(decision);
                Control::Continue
            }
            Action::Command(invocation) => {
                self.host.command(invocation);
                Control::Continue
            }
            Action::Abort => {
                self.host.abort();
                Control::Continue
            }
            Action::Quit => Control::Quit,
        }
    }

    /// Apply every update that has arrived.
    ///
    /// Draining fully rather than one per frame keeps a fast model from building
    /// a backlog that makes the log appear to lag behind the network.
    pub fn drain(&mut self, updates: &Receiver<Update>) -> usize {
        let mut applied = 0;
        loop {
            match updates.try_recv() {
                Ok(update) => {
                    self.app.apply(update);
                    applied += 1;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        applied
    }

    /// Let the host hand over anything it collected outside the channel.
    pub fn poll_host(&mut self) {
        for update in self.host.poll() {
            self.app.apply(update);
        }
    }

    pub fn frame(&self) -> Frame {
        self.app.frame()
    }
}

/// Run the interactive interface until the user leaves.
///
/// `updates` carries progress from the worker; `host` receives the user's
/// intent. The input reader is spawned here so the driver can block on a single
/// queue: two blocking reads would need a `poll` on a raw descriptor and would
/// not work for a test double.
pub fn run(
    host: impl Host,
    updates: Receiver<Update>,
    input: impl BufRead + Send + 'static,
) -> std::io::Result<()> {
    let terminal = Terminal::enter()?;
    let mut session = Session::new(host, terminal.size());
    // `LLL_AGENT_RENDER=plain` is the way out for a terminal that cannot do
    // italics or whose palette fights the syntax colours. `/render` says the
    // same thing from inside the interface.
    session.set_rich(render::rich_from_env());

    let (key_tx, key_rx) = mpsc::channel::<Key>();
    let mut reader = input;
    std::thread::Builder::new()
        .name("tui-input".into())
        .spawn(move || {
            let mut pending: Vec<u8> = Vec::new();
            let mut buffer = [0u8; 1024];
            loop {
                let count = match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => count,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                pending.extend_from_slice(&buffer[..count]);
                // Only the decoded prefix is consumed: a sequence split across
                // two reads stays buffered for the next one.
                let decoded = decode(&pending);
                pending.drain(..decoded.consumed);
                for key in decoded.keys {
                    if key_tx.send(key).is_err() {
                        return;
                    }
                }
            }
        })
        .ok();

    let mut stdout = std::io::stdout();
    loop {
        // Block for exactly one key or one tick. Everything else happens after,
        // so a keypress never waits behind a redraw.
        let timed_out = match key_rx.recv_timeout(TICK) {
            Ok(key) => {
                if session.key(key) == Control::Quit {
                    return Ok(());
                }
                false
            }
            Err(RecvTimeoutError::Timeout) => true,
            // The reader ended, which means stdin closed.
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };

        // Drain any keys that arrived during the redraw, then the worker's
        // updates, then draw once.
        while let Ok(key) = key_rx.try_recv() {
            if session.key(key) == Control::Quit {
                return Ok(());
            }
        }
        session.drain(&updates);
        session.poll_host();

        let size = terminal.size();
        if size != session.size() {
            session.resize(size);
        }
        if timed_out {
            // Nothing happened; the screen is already correct.
            continue;
        }
        let frame = session.frame();
        draw(&mut stdout, &frame, size)?;
    }
}

#[cfg(test)]
mod tests {
    use super::transcript::Entry;
    use super::*;
    use std::sync::mpsc;

    /// Records what the interface asked for, and nothing else.
    #[derive(Default)]
    struct Recorder {
        submitted: Vec<String>,
        aborts: usize,
        decisions: Vec<Decision>,
        commands: Vec<Invocation>,
        world: World,
    }

    impl Host for Recorder {
        fn submit(&mut self, message: String) {
            self.submitted.push(message);
        }

        fn abort(&mut self) {
            self.aborts += 1;
        }

        fn decide(&mut self, decision: Decision) {
            self.decisions.push(decision);
        }

        fn command(&mut self, invocation: Invocation) {
            self.commands.push(invocation);
        }

        fn world(&mut self) -> World {
            self.world.clone()
        }
    }

    fn session() -> Session<Recorder> {
        Session::new(
            Recorder::default(),
            Size {
                columns: 40,
                rows: 20,
            },
        )
    }

    fn type_text(session: &mut Session<Recorder>, text: &str) {
        for character in text.chars() {
            assert_eq!(session.key(Key::Char(character)), Control::Continue);
        }
    }

    #[test]
    fn a_submitted_message_reaches_the_host_once() {
        let mut session = session();
        type_text(&mut session, "hello");
        assert_eq!(session.key(Key::Enter), Control::Continue);
        assert_eq!(session.host().submitted, vec!["hello".to_owned()]);
    }

    #[test]
    fn a_submitted_message_is_remembered_for_history() {
        let mut session = session();
        type_text(&mut session, "hello");
        session.key(Key::Enter);
        session.key(Key::Up);
        assert_eq!(session.app().editor().text(), "hello");
    }

    #[test]
    fn an_abort_reaches_the_host() {
        let mut session = session();
        type_text(&mut session, "x");
        session.key(Key::Enter);
        session.key(Key::Interrupt);
        assert_eq!(session.host().aborts, 1);
    }

    #[test]
    fn an_approval_decision_reaches_the_host() {
        let mut session = session();
        session.apply(Update::ToolStarted {
            name: "write_file".into(),
            arguments: "{}".into(),
        });
        session.apply(Update::ApprovalRequested {
            name: "write_file".into(),
        });
        session.key(Key::Char('y'));
        assert_eq!(session.host().decisions, vec![Decision::Approve]);
    }

    #[test]
    fn quitting_is_reported_as_control_quit() {
        let mut session = session();
        assert_eq!(session.key(Key::Interrupt), Control::Quit);
    }

    #[test]
    fn updates_are_drained_in_order() {
        let mut session = session();
        let (tx, rx) = mpsc::channel();
        tx.send(Update::Delta("a".into())).unwrap();
        tx.send(Update::Delta("b".into())).unwrap();
        assert_eq!(session.drain(&rx), 2);
        assert_eq!(
            session.app().transcript().entries()[0],
            Entry::Assistant("ab".into())
        );
    }

    #[test]
    fn draining_an_empty_channel_does_nothing() {
        let mut session = session();
        let (_tx, rx) = mpsc::channel::<Update>();
        assert_eq!(session.drain(&rx), 0);
    }

    #[test]
    fn a_disconnected_channel_stops_the_drain_without_panicking() {
        let mut session = session();
        let (tx, rx) = mpsc::channel();
        drop(tx);
        assert_eq!(session.drain(&rx), 0);
    }

    #[test]
    fn a_resize_keeps_one_transcript_row_at_minimum() {
        let mut session = session();
        session.resize(Size {
            columns: 10,
            rows: 1,
        });
        assert_eq!(session.size().transcript_rows(), 1);
        assert_eq!(session.app().frame().lines.len(), 0);
    }

    #[test]
    fn a_command_reaches_the_host_without_starting_a_turn() {
        let mut session = session();
        type_text(&mut session, "/tools");
        assert_eq!(session.key(Key::Enter), Control::Continue);
        assert_eq!(
            session.host().commands,
            vec![Invocation {
                name: "tools".into(),
                argument: String::new(),
            }]
        );
        assert!(session.host().submitted.is_empty());
    }

    #[test]
    fn a_session_starts_from_the_world_the_host_reports() {
        let host = Recorder {
            world: World {
                model: "fast".into(),
                ..World::default()
            },
            ..Recorder::default()
        };
        let session = Session::new(
            host,
            Size {
                columns: 40,
                rows: 20,
            },
        );
        assert_eq!(session.app().world().model, "fast");
    }

    #[test]
    fn the_tick_is_short_enough_to_feel_immediate() {
        // Under two frames at 60 Hz: longer and typing feels laggy, shorter and
        // the loop spins on an idle terminal.
        assert!(TICK <= Duration::from_millis(50));
        assert!(TICK >= Duration::from_millis(16));
    }
}
