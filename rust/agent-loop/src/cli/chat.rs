//! Interactive chat: the TUI driver and its worker.
//!
//! The agent loop is blocking and owns the conversation state, so it lives on a
//! worker thread. The interface never touches it: it sends messages, decisions
//! and commands, and receives [`Update`] values.
//!
//! # Why the worker owns the agent
//!
//! `AgentLoop::run` takes `&mut self` and does not return until the turn ends.
//! Running it on the interface thread would freeze the screen for the whole
//! turn; running the interface on the worker would make every keypress wait
//! behind a model call. One thread each, channels between them.
//!
//! # Why the interface keeps a runtime clone
//!
//! `run_with_deltas` reports model text and nothing else: a tool that takes
//! twenty seconds would leave the screen blank. The runtime's inbox is shared
//! and cheap to clone, so the interface polls it for tool takes while the worker
//! is busy. That is how a tool line appears the moment the tool finishes rather
//! than when the whole turn does.
//!
//! # Why commands are messages
//!
//! `/model`, `/workspace` and `/new` mutate the agent, which only the worker may
//! do. Rather than share a lock around the loop, a command is queued like a
//! message and its answer arrives as [`Update::Report`]: one path, one thread
//! that owns the state, and no way for the interface to observe a half-applied
//! change. The answers are built from the agent's own configuration, so they
//! cannot describe a session that does not exist.
//!
//! # Approvals
//!
//! The loop asks through `ApprovalHandler` on the worker. The handler emits
//! [`Update::ApprovalRequested`] and blocks on a reply channel. Every failure
//! path denies: a write must never happen because a channel hiccuped.

use super::args::AgentSource;
use super::factory::{self, ReadyAgent};
use super::tui::files::{self, Attachment};
use super::tui::{Decision, Host, Invocation, Report, Update, World};
use lll_agent_loop::agent::GenericAgent;
use lll_agent_loop::tool::{ApprovalHandler, CancellationToken, ToolApproval};
use lll_agent_loop::workspace::{Workspace, WorkspaceConfig};
use lll_agent_loop::{AgentRuntime, RunStatus, TakeKind};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

/// The parts of the live conversation the interface reaches into.
///
/// `/new` replaces the agent, and with it the runtime and the cancellation token
/// the agent reports through. The interface is the side that drains tool results
/// and aborts a turn while the worker is blocked inside one, so it has to follow
/// the current pair rather than the pair the session started with.
struct Live {
    runtime: AgentRuntime,
    cancellation: CancellationToken,
}

/// One slot, shared by the interface and the worker.
///
/// The alternative — teaching the update channel to carry a runtime — would make
/// [`Update`] non-comparable and non-cloneable for the sake of one assignment
/// per conversation. The lock is taken once per frame and never contended.
type SharedLive = Arc<Mutex<Live>>;

/// Lock the live slot, ignoring poisoning.
///
/// A panicked holder leaves the value structurally valid — the runtime is
/// handles and channels — so refusing to read it would take the interface down
/// over a panic that has nothing to do with it.
fn lock_live(shared: &SharedLive) -> std::sync::MutexGuard<'_, Live> {
    match shared.lock() {
        Ok(live) => live,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// The worker's handle on the interface.
struct Bridge {
    updates: Sender<Update>,
    decisions: Mutex<Receiver<Decision>>,
}

/// What the interface sends to the worker.
enum WorkerMessage {
    Submit(String),
    Command(Invocation),
    Stop,
}

/// An approval handler that asks the user.
struct InteractiveApproval {
    bridge: Arc<Bridge>,
}

impl ApprovalHandler for InteractiveApproval {
    fn approve(&self, request: &ToolApproval) -> bool {
        if self
            .bridge
            .updates
            .send(Update::ApprovalRequested {
                name: request.tool_name.clone(),
            })
            .is_err()
        {
            return false;
        }
        let decisions = match self.bridge.decisions.lock() {
            Ok(decisions) => decisions,
            Err(_) => return false,
        };
        match decisions.recv() {
            Ok(Decision::Approve) => true,
            Ok(Decision::Deny(_)) => false,
            // The interface stopped: there is nobody left to ask.
            Err(_) => false,
        }
    }
}

/// A running interactive session.
pub struct Chat {
    /// The interface's side of the message channel.
    host: Box<dyn Host>,
    /// Progress from the worker.
    updates: Receiver<Update>,
    /// The runtime and cancellation token of the live conversation.
    live: SharedLive,
    session_id: String,
    agent_id: String,
    conversation: String,
    /// The worker thread, joined when the interface exits.
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Chat {
    /// Build the agent with the interactive approval handler and start the
    /// worker.
    ///
    /// The handler must be installed during construction: `GenericAgent` has no
    /// way to replace it later, and a handler installed after the first turn
    /// would leave that turn's tools auto-approved.
    pub fn start(source: &AgentSource) -> Result<Self, String> {
        let (update_tx, update_rx) = mpsc::channel::<Update>();
        let (decision_tx, decision_rx) = mpsc::channel::<Decision>();
        let (message_tx, message_rx) = mpsc::channel::<WorkerMessage>();

        let bridge = Arc::new(Bridge {
            updates: update_tx,
            decisions: Mutex::new(decision_rx),
        });
        let approval: Arc<dyn ApprovalHandler> = Arc::new(InteractiveApproval {
            bridge: Arc::clone(&bridge),
        });

        let ready = super::factory::build_with(source, Some(Arc::clone(&approval)))?;
        let session_id = ready.agent.agent().session_id().to_owned();
        let agent_id = ready.agent.agent().agent_id().to_owned();
        let conversation = ready.conversation.clone();
        // Taken before the move: `GenericAgent::abort` and its inbox need
        // `&self`, which the worker no longer shares.
        let live: SharedLive = Arc::new(Mutex::new(Live {
            runtime: ready.agent.runtime().clone(),
            cancellation: ready.agent.agent().cancellation_token(),
        }));

        let mut worker = Worker {
            files: Vec::new(),
            ready,
            source: source.clone(),
            approval,
            bridge: Arc::clone(&bridge),
            live: Arc::clone(&live),
        };
        worker.files = index_files(&worker.ready);

        let handle = std::thread::Builder::new()
            .name("agent-turn".into())
            .spawn(move || {
                // Publish before the first frame so the header and `@`
                // completion work from the first keystroke.
                worker.publish();
                while let Ok(message) = message_rx.recv() {
                    match message {
                        WorkerMessage::Submit(text) => worker.run(&text),
                        WorkerMessage::Command(invocation) => worker.command(invocation),
                        WorkerMessage::Stop => break,
                    }
                }
                // Leave no child agents running after the interface exits.
                worker.ready.agent.runtime().cancel_all_subagents();
            })
            .map_err(|error| format!("could not start the agent worker: {error}"))?;

        Ok(Self {
            host: Box::new(ChannelHost {
                messages: message_tx,
                decisions: decision_tx,
            }),
            updates: update_rx,
            live,
            session_id,
            agent_id,
            conversation,
            handle: Some(handle),
        })
    }

    /// The interface's handle on the worker.
    ///
    /// One stored object for the whole session: a fresh wrapper per call would
    /// rebuild the channels it forwards to.
    pub fn host(&mut self) -> &mut dyn Host {
        self.host.as_mut()
    }

    /// What the interface needs before the worker has said anything.
    ///
    /// This is a seed for the first frame, not the live view: the route here is
    /// the one the session started with, because the loop that can change it
    /// belongs to the worker. The workspace base and the file index are not
    /// reachable from the interface at all. All three arrive with
    /// [`Update::World`], which the worker publishes at startup and after every
    /// command.
    pub fn world(&self) -> World {
        // `routes` and `tools` are shared state, so they are live; only the
        // route name and the paths lag behind until the next publish.
        let live = lock_live(&self.live);
        World {
            model: live.runtime.config().model.clone(),
            routes: live.runtime.model().available_routes(),
            tools: live.runtime.tools().names(),
            workspace: None,
            session: self.session_id.clone(),
            agent: self.agent_id.clone(),
            conversation: self.conversation.clone(),
            files: Vec::new(),
        }
    }

    /// Progress from the worker.
    ///
    /// Returned by value because the interface holds it for the whole session
    /// while the `Chat` stays mutable for `poll_tools`.
    pub fn take_updates(&mut self) -> Receiver<Update> {
        // A receiver cannot be cloned, so the field is swapped for a closed
        // channel: a second call yields a channel that reports disconnect and
        // the interface exits, which is the right outcome for a second call.
        let (_dead_tx, dead_rx) = mpsc::channel();
        std::mem::replace(&mut self.updates, dead_rx)
    }

    /// Cancel the live turn.
    pub fn abort(&self) {
        lock_live(&self.live).cancellation.cancel();
    }

    /// Collect tool results the worker produced since the last call.
    ///
    /// Speech takes are skipped: the same text already arrived as deltas, and
    /// showing both would duplicate every answer.
    pub fn poll_tools(&self) -> Vec<Update> {
        let takes = {
            let live = lock_live(&self.live);
            live.runtime
                .inbox()
                .drain_takes_for(&self.session_id, &self.agent_id)
        };
        takes
            .into_iter()
            .filter(|take| take.kind == TakeKind::ToolResult)
            .filter_map(|take| {
                let name = take.tool?;
                // `render` prefixes the body with `OK:` or `ERROR:`, which is
                // how a failure is distinguishable here.
                let is_error = take.text.starts_with("ERROR:");
                Some(Update::ToolFinished {
                    name,
                    output: take.text,
                    is_error,
                })
            })
            .collect()
    }

    /// Ask the worker to stop after its current turn, then wait for it.
    ///
    /// Called after the interface exits so a half-written file is finished
    /// before the process goes away.
    pub fn shutdown(&mut self) {
        self.abort();
        if let Some(handle) = self.handle.take() {
            // The worker only leaves its receive loop once the sender is gone,
            // so the host is replaced before joining. `Drop` calls this again
            // for the early-return paths; `handle.take()` makes the second call
            // a no-op instead of a second join.
            self.host = Box::new(NullHost);
            let _ = handle.join();
        }
    }
}

impl Drop for Chat {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Everything one conversation owns, moved to the worker thread.
struct Worker {
    ready: ReadyAgent,
    /// Kept so `/new` and `/workspace` can rebuild through the same path that
    /// started the session, instead of mutating an agent in place.
    source: AgentSource,
    /// Held so a rebuilt agent installs the same interactive approval handler.
    approval: Arc<dyn ApprovalHandler>,
    bridge: Arc<Bridge>,
    /// The slot the interface reads; kept current across `/new`.
    live: SharedLive,
    /// Workspace-relative paths, for `@` completion and attachment lookup.
    files: Vec<String>,
}

impl Worker {
    /// The current state of the session, as the interface sees it.
    fn world(&self) -> World {
        // The loop owns the route it will actually request, not the runtime:
        // `set_model` writes the loop's copy, and the loop is what builds the
        // outgoing request. Reading the runtime here would report the route the
        // session started with for the rest of its life.
        World {
            model: self.ready.agent.agent().config().model.clone(),
            routes: self.ready.agent.runtime().model().available_routes(),
            tools: self.ready.agent.runtime().tools().names(),
            workspace: self
                .ready
                .workspace
                .as_ref()
                .map(|workspace| workspace.root().display().to_string()),
            session: self.ready.agent.agent().session_id().to_owned(),
            agent: self.ready.agent.agent().agent_id().to_owned(),
            conversation: self.ready.conversation.clone(),
            files: self.files.clone(),
        }
    }

    /// Point the interface at the agent that is now live.
    fn share_live(&self) {
        let runtime = self.ready.agent.runtime().clone();
        let cancellation = self.ready.agent.agent().cancellation_token();
        let mut live = match self.live.lock() {
            Ok(live) => live,
            Err(poisoned) => poisoned.into_inner(),
        };
        live.runtime = runtime;
        live.cancellation = cancellation;
    }

    fn publish(&self) {
        let _ = self.bridge.updates.send(Update::World(self.world()));
    }

    fn report(&self, report: Report) {
        let _ = self.bridge.updates.send(Update::Report(report));
    }

    /// Run one turn, expanding any `@` references into attachments first.
    fn run(&mut self, message: &str) {
        let expanded = self.expand(message);
        run_turn(&mut self.ready.agent, &expanded, &self.bridge);
    }

    /// Replace `@path` references with the file bodies they name.
    ///
    /// The transcript keeps what the user typed. Only the prompt carries the
    /// attachment, so a fifty-line file does not push the conversation off the
    /// screen, and a reference that cannot be read is reported rather than
    /// silently dropped: a model answering about a file it never saw is worse
    /// than a visible failure.
    fn expand(&self, message: &str) -> String {
        let references = files::references(message);
        if references.is_empty() {
            return message.to_owned();
        }
        let Some(workspace) = self.ready.workspace.as_ref() else {
            self.report(Report::failure(
                "this run has no workspace, so @ references are inactive",
            ));
            return message.to_owned();
        };
        let mut attachments: Vec<Attachment> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let mut budget = files::MAX_TOTAL_BYTES;
        for reference in references {
            match files::read(workspace, &reference, budget) {
                Ok(Some(attachment)) => {
                    budget = budget.saturating_sub(attachment.content.len());
                    attachments.push(attachment);
                }
                Ok(None) => notes.push(format!("@{reference}: not text, skipped")),
                Err(note) => notes.push(note),
            }
        }
        for note in notes {
            let _ = self.bridge.updates.send(Update::Notice(note));
        }
        files::render(message, &attachments)
    }

    /// Answer a `/` command.
    fn command(&mut self, invocation: Invocation) {
        match invocation.name.as_str() {
            "new" => self.new_conversation(),
            "model" => self.select_model(&invocation.argument),
            "workspace" => self.set_workspace(&invocation.argument),
            "refresh" => self.refresh(),
            "settings" => {
                let world = self.world();
                let config = self.ready.agent.agent().config();
                let report = settings_report(Facts {
                    model: world.model.as_str(),
                    endpoint: self.ready.endpoint.as_deref(),
                    streaming: self.ready.streaming,
                    strict: config.network.strict_security,
                    workspace: world.workspace.as_deref(),
                });
                self.report(report);
            }
            "providers" => {
                let report = providers_report(&self.world());
                self.report(report);
            }
            "tools" => {
                let report = tools_report(&self.world());
                self.report(report);
            }
            "session" => {
                let report = session_report(&self.world());
                self.report(report);
            }
            other => self.report(Report::failure(format!(
                "/{other} is not a command this session can run"
            ))),
        }
    }

    /// Start a fresh conversation in the same process.
    ///
    /// Rebuilding through the factory reuses the construction path that a real
    /// run takes, so a new conversation cannot end up with a half-reset agent:
    /// its message history, its task-list slot and its workspace are the ones a
    /// brand-new process would have.
    fn new_conversation(&mut self) {
        let mut source = self.source.clone();
        source.conversation = Some(format!("run-{:016x}", fastrand::u64(..)));
        self.ready.agent.runtime().cancel_all_subagents();
        match factory::build_with(&source, Some(Arc::clone(&self.approval))) {
            Ok(ready) => {
                self.source = source;
                self.ready = ready;
                self.share_live();
                self.files = index_files(&self.ready);
                let _ = self.bridge.updates.send(Update::ResetView);
                self.report(Report::info(format!(
                    "new conversation {}",
                    self.ready.conversation
                )));
                self.publish();
            }
            Err(error) => self.report(Report::failure(format!(
                "could not start a new conversation: {error}"
            ))),
        }
    }

    /// Show the routes, or switch to one.
    fn select_model(&mut self, argument: &str) {
        let world = self.world();
        if argument.is_empty() {
            self.report(model_report(&world));
            return;
        }
        if world.routes.is_empty() {
            self.report(Report::failure(format!(
                "this endpoint serves one fixed model ({})",
                world.model
            )));
            return;
        }
        // `set_model` refuses a name the client does not offer, so a typo cannot
        // silently send the next turn to the default route.
        if self.ready.agent.agent_mut().set_model(argument) {
            self.report(Report::info(format!("model route: {argument}")));
            self.publish();
            return;
        }
        let mut report = model_report(&world);
        report.title = format!("no route named {argument}");
        report.failed = true;
        self.report(report);
    }

    /// Show the workspace, or switch to another base.
    ///
    /// The tools hold their own handle on the workspace, so a switch re-registers
    /// the five of them against the new root. The old root stays open until the
    /// last tool that referenced it is replaced.
    fn set_workspace(&mut self, argument: &str) {
        let Some(current) = self.ready.workspace.clone() else {
            self.report(Report::failure(
                "this run has no workspace; start it without --no-workspace",
            ));
            return;
        };
        if argument.is_empty() {
            self.report(workspace_report(&current));
            return;
        }
        let mut source = self.source.clone();
        source.workspace = Some(Some(PathBuf::from(argument)));
        let strict = self.ready.agent.agent().config().network.strict_security;
        // The current policy is the base, so a switch keeps the deny rules, the
        // limits and the masking the session was started with.
        let base: WorkspaceConfig = current.config().clone();
        match factory::open_workspace(&source, strict, base) {
            Ok(Some(workspace)) => {
                lll_agent_loop::tools::register_workspace(
                    Arc::clone(&workspace),
                    self.ready.agent.runtime().tools(),
                );
                self.files = files::scan(workspace.root(), files::MAX_FILES);
                self.ready.workspace = Some(Arc::clone(&workspace));
                self.source = source;
                self.report(workspace_report(&workspace));
                self.publish();
            }
            Ok(None) => self.report(Report::failure("that run has no workspace")),
            Err(error) => self.report(Report::failure(error)),
        }
    }

    /// Rescan the workspace, for files created while the session was open.
    fn refresh(&mut self) {
        self.files = index_files(&self.ready);
        let count = self.files.len();
        self.publish();
        self.report(Report::info(format!("{count} files indexed")));
    }
}

/// Index the workspace of a run, or nothing when it has none.
fn index_files(ready: &ReadyAgent) -> Vec<String> {
    match ready.workspace.as_ref() {
        Some(workspace) => files::scan(workspace.root(), files::MAX_FILES),
        None => Vec::new(),
    }
}

/// Run one turn, reporting the outcome.
fn run_turn(agent: &mut GenericAgent, prompt: &str, bridge: &Bridge) {
    let updates = &bridge.updates;
    let result = agent.run_with_deltas(prompt, &mut |delta| {
        // A closed interface is not the model's problem: the turn finishes and
        // the transcript keeps the result.
        let _ = updates.send(Update::Delta(delta.to_owned()));
        Ok(())
    });
    let status = status_name(result.status);
    if status == "error" {
        let _ = updates.send(Update::Failed(
            result
                .error
                .unwrap_or_else(|| "the turn failed without a message".into()),
        ));
        return;
    }
    let _ = updates.send(Update::Finished {
        status: status.to_owned(),
        output: result.output,
    });
}

fn status_name(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Completed => "completed",
        RunStatus::MaxSteps => "max_steps",
        RunStatus::Aborted => "aborted",
        RunStatus::Error => "error",
    }
}

/// The settings a `/settings` report shows, gathered where they live.
///
/// A plain value rather than a handle on the agent: the report is then a pure
/// function of facts, and its formatting is testable without a provider.
struct Facts<'a> {
    model: &'a str,
    endpoint: Option<&'a str>,
    streaming: Option<(bool, bool)>,
    strict: bool,
    workspace: Option<&'a str>,
}

fn settings_report(facts: Facts<'_>) -> Report {
    let endpoint = match facts.endpoint {
        Some(url) => url.to_owned(),
        None => "provider routes".to_owned(),
    };
    let streaming = match facts.streaming {
        Some((request, response)) => {
            format!("request {}, response {}", on_off(request), on_off(response))
        }
        None => "per provider".to_owned(),
    };
    let workspace = match facts.workspace {
        Some(root) => root.to_owned(),
        None => "disabled".to_owned(),
    };
    Report::info("settings").with_lines(vec![
        format!("  model      {}", facts.model),
        format!("  endpoint   {endpoint}"),
        format!("  streaming  {streaming}"),
        format!("  strict     {}", on_off(facts.strict)),
        format!("  workspace  {workspace}"),
    ])
}

fn providers_report(world: &World) -> Report {
    if world.routes.is_empty() {
        return Report::failure(
            "this endpoint serves one fixed model; --providers configures routes",
        );
    }
    Report::info("routes").with_lines(route_lines(world))
}

fn model_report(world: &World) -> Report {
    let lines = if world.routes.is_empty() {
        vec!["  no route list: this endpoint serves one fixed model".to_owned()]
    } else {
        route_lines(world)
    };
    Report::info(format!("model · {}", world.model_name())).with_lines(lines)
}

fn route_lines(world: &World) -> Vec<String> {
    world
        .routes
        .iter()
        .map(|route| {
            if *route == world.model {
                format!("  {route}  ← current")
            } else {
                format!("  {route}")
            }
        })
        .collect()
}

fn tools_report(world: &World) -> Report {
    if world.tools.is_empty() {
        return Report::failure("no tools are registered");
    }
    Report::info(format!("{} tools", world.tools.len()))
        .with_lines(world.tools.iter().map(|tool| format!("  {tool}")).collect())
}

fn session_report(world: &World) -> Report {
    Report::info("session").with_lines(vec![
        format!("  session       {}", world.session),
        format!("  agent         {}", world.agent),
        format!("  conversation  {}", world.conversation),
    ])
}

fn workspace_report(workspace: &Workspace) -> Report {
    Report::info("workspace").with_lines(vec![
        format!("  root      {}", workspace.root().display()),
        format!("  strict    {}", on_off(workspace.strict())),
        format!("  masks     {}", on_off(workspace.masks())),
        format!(
            "  network   {}",
            if workspace.network_denied() {
                "denied"
            } else {
                "allowed"
            }
        ),
        format!("  read cap  {} bytes", workspace.max_read_bytes()),
    ])
}

fn on_off(value: bool) -> &'static str {
    if value {
        "on"
    } else {
        "off"
    }
}

/// The interface's side of the channels.
struct ChannelHost {
    messages: Sender<WorkerMessage>,
    decisions: Sender<Decision>,
}

impl Host for ChannelHost {
    fn submit(&mut self, message: String) {
        let _ = self.messages.send(WorkerMessage::Submit(message));
    }

    fn abort(&mut self) {
        // The worker is inside `run` and cannot read this until the turn ends,
        // so the cancellation token is the only path that stops it promptly.
        // `Chat::abort` covers that; this is the orderly stop for an idle worker.
        let _ = self.messages.send(WorkerMessage::Stop);
    }

    fn decide(&mut self, decision: Decision) {
        let _ = self.decisions.send(decision);
    }

    fn command(&mut self, invocation: Invocation) {
        let _ = self.messages.send(WorkerMessage::Command(invocation));
    }
}

/// A host that drops everything, used while shutting down.
struct NullHost;

impl Host for NullHost {
    fn submit(&mut self, _message: String) {}
    fn abort(&mut self) {}
    fn decide(&mut self, _decision: Decision) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world() -> World {
        World {
            model: "fast".into(),
            routes: vec!["fast".into(), "deep".into()],
            tools: vec!["calc".into(), "echo".into()],
            workspace: Some("/work/project".into()),
            session: "cli".into(),
            agent: "main".into(),
            conversation: "run-1".into(),
            files: Vec::new(),
        }
    }

    #[test]
    fn an_approval_is_forwarded_and_a_yes_is_honoured() {
        let (update_tx, update_rx) = mpsc::channel();
        let (decision_tx, decision_rx) = mpsc::channel();
        let handler = InteractiveApproval {
            bridge: Arc::new(Bridge {
                updates: update_tx,
                decisions: Mutex::new(decision_rx),
            }),
        };
        let worker = std::thread::spawn(move || handler.approve(&request()));
        let update = update_rx.recv().expect("an approval request");
        assert_eq!(
            update,
            Update::ApprovalRequested {
                name: "write_file".into()
            }
        );
        decision_tx.send(Decision::Approve).unwrap();
        assert!(worker.join().unwrap());
    }

    #[test]
    fn a_no_is_honoured() {
        let (update_tx, update_rx) = mpsc::channel();
        let (decision_tx, decision_rx) = mpsc::channel();
        let handler = InteractiveApproval {
            bridge: Arc::new(Bridge {
                updates: update_tx,
                decisions: Mutex::new(decision_rx),
            }),
        };
        let worker = std::thread::spawn(move || handler.approve(&request()));
        let _ = update_rx.recv();
        decision_tx.send(Decision::Deny("no".into())).unwrap();
        assert!(!worker.join().unwrap());
    }

    #[test]
    fn a_dropped_interface_denies_the_call() {
        let (update_tx, update_rx) = mpsc::channel();
        let (decision_tx, decision_rx) = mpsc::channel();
        let handler = InteractiveApproval {
            bridge: Arc::new(Bridge {
                updates: update_tx,
                decisions: Mutex::new(decision_rx),
            }),
        };
        let worker = std::thread::spawn(move || handler.approve(&request()));
        let _ = update_rx.recv();
        drop(decision_tx);
        assert!(!worker.join().unwrap());
    }

    #[test]
    fn a_closed_update_channel_denies_without_asking() {
        let (update_tx, update_rx) = mpsc::channel();
        drop(update_rx);
        let (_decision_tx, decision_rx) = mpsc::channel();
        let handler = InteractiveApproval {
            bridge: Arc::new(Bridge {
                updates: update_tx,
                decisions: Mutex::new(decision_rx),
            }),
        };
        assert!(!handler.approve(&request()));
    }

    #[test]
    fn a_status_maps_to_a_stable_name() {
        assert_eq!(status_name(RunStatus::Completed), "completed");
        assert_eq!(status_name(RunStatus::MaxSteps), "max_steps");
        assert_eq!(status_name(RunStatus::Aborted), "aborted");
        assert_eq!(status_name(RunStatus::Error), "error");
    }

    #[test]
    fn a_null_host_swallows_everything() {
        let mut host = NullHost;
        host.submit("x".into());
        host.abort();
        host.decide(Decision::Approve);
        host.command(Invocation {
            name: "help".into(),
            argument: String::new(),
        });
    }

    #[test]
    fn tools_are_listed_one_per_line() {
        let report = tools_report(&world());
        assert_eq!(report.title, "2 tools");
        assert_eq!(report.lines, vec!["  calc".to_owned(), "  echo".to_owned()]);
        assert!(!report.failed);
    }

    #[test]
    fn a_run_without_tools_says_so() {
        let report = tools_report(&World::default());
        assert!(report.failed);
    }

    #[test]
    fn the_current_route_is_marked() {
        let report = providers_report(&world());
        assert!(report.lines[0].contains("fast"));
        assert!(report.lines[0].contains("current"));
        assert!(!report.lines[1].contains("current"));
    }

    #[test]
    fn a_single_endpoint_is_not_mistaken_for_a_route_list() {
        let world = World {
            routes: Vec::new(),
            ..world()
        };
        assert!(providers_report(&world).failed);
        let model = model_report(&world);
        assert!(!model.failed);
        assert!(model.title.contains("fast"));
    }

    #[test]
    fn the_session_report_names_all_three_identifiers() {
        let report = session_report(&world());
        let joined = report.lines.join("\n");
        for value in ["cli", "main", "run-1"] {
            assert!(joined.contains(value), "{joined}");
        }
    }

    #[test]
    fn settings_report_shows_the_endpoint_and_the_switches() {
        let report = settings_report(Facts {
            model: "gpt",
            endpoint: Some("https://example.test/v1"),
            streaming: Some((true, false)),
            strict: true,
            workspace: Some("/work"),
        });
        let joined = report.lines.join("\n");
        assert!(joined.contains("https://example.test/v1"), "{joined}");
        assert!(joined.contains("request on, response off"), "{joined}");
        assert!(joined.contains("strict     on"), "{joined}");
        assert!(joined.contains("/work"), "{joined}");
    }

    #[test]
    fn settings_report_marks_a_missing_workspace_and_route_list() {
        let report = settings_report(Facts {
            model: "gpt",
            endpoint: None,
            streaming: None,
            strict: false,
            workspace: None,
        });
        let joined = report.lines.join("\n");
        assert!(joined.contains("provider routes"), "{joined}");
        assert!(joined.contains("per provider"), "{joined}");
        assert!(joined.contains("disabled"), "{joined}");
    }

    fn request() -> ToolApproval {
        ToolApproval {
            session_id: "s".into(),
            agent_id: "a".into(),
            depth: 0,
            tool_name: "write_file".into(),
            arguments: serde_json::json!({}),
        }
    }
}
