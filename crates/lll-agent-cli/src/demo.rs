use crate::{
    args::{Decision, Route},
    paths::AppPaths,
};
use agent_inbox::{
    AgentAddress, AgentInbox, ApprovalDecision, ApprovalInbox, ApprovalPolicy, ApprovalRoute,
    ApprovalTimeouts, InboxConfig, MessageKind, ReplyStatus, SqliteHistory, ToolDispatcher,
    ToolInvocation, ToolMode, ToolOutcome, ToolRegistry, ToolRejection, ToolRequest,
};
use serde::Serialize;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

const WAIT: Duration = Duration::from_secs(5);

#[derive(Serialize)]
pub struct Report {
    pub schema: u32,
    pub success: bool,
    pub preview: bool,
    pub version: &'static str,
    pub approval_route: &'static str,
    pub reply_status: &'static str,
    pub handler_executions: usize,
    pub history_events: usize,
    pub network_used: bool,
}

/// Only this fixed, harmless handler is exposed. --decision is a demonstration
/// input, not a persistent grant or a shortcut for real agent tool approvals.
pub fn exercise(decision: Decision, route: Route) -> Result<Report, &'static str> {
    let paths = AppPaths::discover().map_err(|_| "agent home directory unavailable")?;
    exercise_in(decision, route, &paths)
}

fn exercise_in(decision: Decision, route: Route, paths: &AppPaths) -> Result<Report, &'static str> {
    let temp = paths
        .scratch("demo-")
        .map_err(|_| "agent home storage unavailable")?;
    let config = InboxConfig::default();
    let mut parent = AgentInbox::new_in(
        AgentAddress::new("demo", "main").map_err(|_| "invalid demo address")?,
        config,
        temp.path(),
    )
    .map_err(|_| "could not create parent inbox")?;
    let mut active = match route {
        Route::Root => AgentInbox::new_in(
            AgentAddress::new("demo", "root").map_err(|_| "invalid demo address")?,
            config,
            temp.path(),
        ),
        Route::Parent | Route::Fallback => {
            parent
                .child_factory()
                .create_in("child", config, temp.path())
        }
    }
    .map_err(|_| "could not create caller inbox")?;
    let user = ApprovalInbox::new();
    let receiver = match route {
        Route::Parent => parent.approval_receiver(),
        Route::Root | Route::Fallback => user.receiver(),
    };
    if matches!(route, Route::Fallback) {
        parent.close();
    }
    let runs = Arc::new(AtomicUsize::new(0));
    let executed = Arc::clone(&runs);
    let mut registry = ToolRegistry::new();
    registry
        .register("demo_echo", ApprovalPolicy::Required, move |_| {
            executed.fetch_add(1, Ordering::SeqCst);
            Ok("offline approval demonstration".to_owned())
        })
        .map_err(|_| "could not register demo handler")?;
    let dispatcher = ToolDispatcher::new(
        registry,
        &user,
        ApprovalTimeouts {
            parent: Duration::from_secs(1),
            user: Duration::from_secs(3),
        },
    );
    active
        .begin_generation()
        .map_err(|_| "could not begin demo step")?;
    let invocation = ToolInvocation {
        request: ToolRequest {
            provider_call_id: "demo-call",
            mode: ToolMode::Blocking { reply_bytes: 128 },
            timeout: Duration::from_secs(4),
        },
        name: "demo_echo",
        arguments: Arc::from("{}"),
    };
    let mut jobs = dispatcher
        .prepare_batch(&mut active, &[invocation])
        .map_err(|_| "could not reserve demo call")?;
    active
        .finish_step()
        .map_err(|_| "could not finish demo dispatch")?;
    let job = jobs.pop().ok_or("demo handler was not prepared")?;
    let shutdown = active.shutdown_handle();
    let (completed, done) = mpsc::sync_channel(1);
    let worker = thread::Builder::new()
        .name("lll-agent-demo".to_owned())
        .spawn(move || {
            let _ = completed.send(job.run());
        })
        .map_err(|_| "could not start demo worker")?;
    let prompt = match receiver.receive_timeout(WAIT) {
        Ok(Some(prompt)) => prompt,
        _ => {
            shutdown.close();
            let _ = worker.join();
            return Err("demo approval prompt unavailable");
        }
    };
    let actual_route = match prompt.route() {
        ApprovalRoute::Parent => "parent",
        ApprovalRoute::User => "user",
        ApprovalRoute::UserFallback => "user_fallback",
    };
    let choice = match decision {
        Decision::Approve => ApprovalDecision::Approve,
        Decision::Deny => ApprovalDecision::Deny,
        Decision::Unavailable => ApprovalDecision::Unavailable,
    };
    if prompt.respond(choice).is_err() {
        shutdown.close();
        let _ = worker.join();
        return Err("demo approval expired");
    }
    // A parent's Unavailable decision must create a separate user-fallback prompt.
    let actual_route =
        if matches!(route, Route::Parent) && matches!(decision, Decision::Unavailable) {
            let fallback = match user.receiver().receive_timeout(WAIT) {
                Ok(Some(prompt)) => prompt,
                _ => {
                    shutdown.close();
                    let _ = worker.join();
                    return Err("demo fallback prompt unavailable");
                }
            };
            if fallback.route() != ApprovalRoute::UserFallback
                || fallback.respond(ApprovalDecision::Unavailable).is_err()
            {
                shutdown.close();
                let _ = worker.join();
                return Err("invalid demo fallback");
            }
            "user_fallback"
        } else {
            actual_route
        };
    let outcome = done.recv_timeout(WAIT);
    shutdown_on_failure(&shutdown, &outcome);
    worker.join().map_err(|_| "demo worker failed")?;
    outcome
        .map_err(|_| "demo worker timed out")?
        .map_err(|_| "demo result delivery failed")?;
    let mut history = SqliteHistory::open(temp.path().join("demo.sqlite"))
        .map_err(|_| "demo history unavailable")?;
    let delivery = active
        .try_receive()
        .map_err(|_| "demo reply unavailable")?
        .ok_or("demo reply missing")?;
    let events = delivery
        .commit(&mut history)
        .map_err(|_| "demo history commit failed")?;
    let expected = match decision {
        Decision::Approve => ReplyStatus::Completed(ToolOutcome::Succeeded),
        Decision::Deny => ReplyStatus::Rejected(ToolRejection::ApprovalDenied),
        Decision::Unavailable => ReplyStatus::Rejected(ToolRejection::ApprovalUnavailable),
    };
    let reply_ok = events.len() == 1
        && matches!(&events[0].kind, MessageKind::ToolReply { status, .. } if *status == expected);
    let history_events = history
        .read_after(active.address(), 0, 16)
        .map_err(|_| "demo history read failed")?
        .len();
    let handler_executions = runs.load(Ordering::SeqCst);
    let expected_runs = usize::from(matches!(decision, Decision::Approve));
    Ok(Report {
        schema: 1,
        success: reply_ok && history_events == 1 && handler_executions == expected_runs,
        preview: true,
        version: env!("CARGO_PKG_VERSION"),
        approval_route: actual_route,
        reply_status: match decision {
            Decision::Approve => "succeeded",
            Decision::Deny => "approval_denied",
            Decision::Unavailable => "approval_unavailable",
        },
        handler_executions,
        history_events,
        network_used: false,
    })
}

fn shutdown_on_failure(
    shutdown: &agent_inbox::InboxShutdown,
    result: &Result<Result<(), agent_inbox::InboxError>, mpsc::RecvTimeoutError>,
) {
    if !matches!(result, Ok(Ok(()))) {
        shutdown.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn every_demo_route_uses_home_storage_and_removes_only_its_scratch() {
        let home = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_home(home.path()).unwrap();
        fs::create_dir(paths.root()).unwrap();
        let sentinel = paths.root().join("existing-resource");
        fs::write(&sentinel, b"preserve").unwrap();
        for route in [Route::Root, Route::Parent, Route::Fallback] {
            let report = exercise_in(Decision::Approve, route, &paths).unwrap();
            assert!(report.success);
            assert_eq!(fs::read_dir(paths.temp_dir()).unwrap().count(), 0);
            assert_eq!(fs::read(&sentinel).unwrap(), b"preserve");
        }
    }

    #[test]
    fn demo_does_not_write_elsewhere_if_resources_path_is_blocked() {
        let home = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_home(home.path()).unwrap();
        fs::create_dir(paths.root()).unwrap();
        fs::write(paths.resources_dir(), b"blocked-resource-path").unwrap();
        assert!(exercise_in(Decision::Approve, Route::Parent, &paths).is_err());
        assert_eq!(
            fs::read(paths.resources_dir()).unwrap(),
            b"blocked-resource-path"
        );
        assert!(!paths.temp_dir().exists());
    }
}
