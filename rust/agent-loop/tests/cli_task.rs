//! `lll-agent task` and `conversation reroll` against a live daemon and the local store.
//!
//! The daemon is the only writer while it runs; the local pass at the end only proves the
//! same files are readable without IPC. Model traffic is never exercised here.
#![cfg(unix)]

#[path = "support/network_server.rs"]
mod network_server;

use network_server::{MockServer, Reply};
use serde_json::{json, Value};
use std::fs::{self, DirBuilder};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const RESPONSE_LIMIT: usize = 4 * 1024 * 1024;
const WAIT: Duration = Duration::from_secs(15);

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        let path = fs::canonicalize("/tmp")
            .unwrap()
            .join(format!("lll-task-{:016x}", fastrand::u64(..)));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn socket(&self) -> PathBuf {
        self.0.join("agent.sock")
    }

    fn state(&self) -> PathBuf {
        self.0.join("state")
    }

    fn config(&self, server: &MockServer) -> PathBuf {
        let path = self.0.join("endpoint.json");
        let value = json!({
            "base_url": server.url("/v1"),
            "model": "test-model",
            "api_key_env": null,
            "network": {"trusted_http_hosts": ["127.0.0.1"]}
        });
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        path
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_lll-agent"))
}

fn bounded_output(mut command: Command) -> Output {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + WAIT;
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("CLI subprocess exceeded its test deadline");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn task(sandbox: &Sandbox, args: &[&str]) -> Output {
    let mut command = cli();
    command
        .arg("task")
        .args(args)
        .arg("--socket")
        .arg(sandbox.socket())
        .arg("--json");
    bounded_output(command)
}

fn json(output: Output) -> Value {
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).unwrap()
}

fn raw(path: &Path, value: Value) -> Value {
    let mut bytes = serde_json::to_vec(&value).unwrap();
    bytes.push(b'\n');
    let mut stream = UnixStream::connect(path).unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream.write_all(&bytes).unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let mut frame = Vec::new();
    BufReader::new(stream)
        .take((RESPONSE_LIMIT + 1) as u64)
        .read_until(b'\n', &mut frame)
        .unwrap();
    assert_eq!(frame.last(), Some(&b'\n'));
    serde_json::from_slice(&frame).unwrap()
}

struct Daemon {
    child: Child,
    path: PathBuf,
}

impl Daemon {
    fn start(sandbox: &Sandbox, config: &Path) -> Self {
        let path = sandbox.socket();
        let child = cli()
            .arg("daemon")
            .arg("--config")
            .arg(config)
            .arg("--socket")
            .arg(&path)
            .arg("--state-dir")
            .arg(sandbox.state())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut daemon = Self { child, path };
        let deadline = Instant::now() + WAIT;
        loop {
            assert!(
                daemon.child.try_wait().unwrap().is_none(),
                "daemon exited during startup"
            );
            if daemon.path.exists() {
                let reply = raw(&daemon.path, json!({"operation":"status"}));
                if reply["ok"] == true {
                    break;
                }
            }
            assert!(Instant::now() < deadline, "daemon startup timed out");
            thread::sleep(Duration::from_millis(20));
        }
        daemon
    }

    fn stop(mut self) {
        let reply = raw(&self.path, json!({"operation":"shutdown"}));
        assert_eq!(reply["ok"], true);
        let deadline = Instant::now() + WAIT;
        loop {
            if self.child.try_wait().unwrap().is_some() {
                break;
            }
            assert!(Instant::now() < deadline, "daemon did not stop");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn a_running_daemon_owns_the_task_list_and_persists_it() {
    let server = MockServer::spawn(|_, _| {
        Reply::with_headers(
            200,
            &[("content-type", "application/json")],
            br#"{"choices":[{"message":{"content":"unused"}}]}"#,
        )
    });
    let sandbox = Sandbox::new();
    let config = sandbox.config(&server);
    let daemon = Daemon::start(&sandbox, &config);

    let empty = json(task(&sandbox, &["list", "--conversation", "chat-main"]));
    assert_eq!(empty["conversation"], "chat-main");
    assert_eq!(empty["generation"], 0);
    assert_eq!(empty["revision"], 0);
    assert!(empty["tasks"].as_array().unwrap().is_empty());

    let added = json(task(
        &sandbox,
        &[
            "add",
            "--conversation",
            "chat-main",
            "--id",
            "ship",
            "--content",
            "ship the release",
            "--status",
            "in_progress",
        ],
    ));
    assert_eq!(added["revision"], 1);
    assert_eq!(added["tasks"][0]["id"], "ship");
    assert_eq!(added["tasks"][0]["status"], "in_progress");
    assert_eq!(added["counts"]["in_progress"], 1);

    let updated = json(task(
        &sandbox,
        &[
            "status",
            "--conversation",
            "chat-main",
            "ship",
            "completed",
        ],
    ));
    assert_eq!(updated["revision"], 2);
    assert_eq!(updated["counts"]["completed"], 1);
    assert_eq!(updated["counts"]["in_progress"], 0);

    let reminded = json(task(
        &sandbox,
        &["remind", "--conversation", "chat-main", "off"],
    ));
    assert_eq!(reminded["reminder_every_rounds"], 0);

    let rerolled = json(bounded_output({
        let mut command = cli();
        command
            .arg("conversation")
            .arg("reroll")
            .arg("--conversation")
            .arg("chat-main")
            .arg("--socket")
            .arg(sandbox.socket())
            .arg("--json");
        command
    }));
    assert_eq!(rerolled["conversation"], "chat-main");
    assert_eq!(rerolled["generation"], 1);

    let fresh = json(task(&sandbox, &["list", "--conversation", "chat-main"]));
    assert_eq!(fresh["generation"], 1);
    assert_eq!(fresh["revision"], 0);
    assert!(fresh["tasks"].as_array().unwrap().is_empty());

    // A different conversation is untouched by the reroll.
    let other = json(task(&sandbox, &["list", "--conversation", "chat-other"]));
    assert_eq!(other["generation"], 0);
    assert_eq!(other["revision"], 0);

    daemon.stop();

    // The same files remain readable without a daemon; no IPC listener is needed.
    let local = json(bounded_output({
        let mut command = cli();
        command
            .arg("task")
            .arg("list")
            .arg("--conversation")
            .arg("chat-main")
            .arg("--state-dir")
            .arg(sandbox.state())
            .arg("--local")
            .arg("--json");
        command
    }));
    assert_eq!(local["generation"], 1);
    assert_eq!(local["revision"], 0);
    assert!(local["tasks"].as_array().unwrap().is_empty());
}
