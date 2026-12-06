//! Source-only in the residual CLI round: do not run locally without approval.
//! Real subprocesses and Unix IPC, with only loopback HTTP model fixtures.
#![cfg(unix)]

#[path = "support/network_server.rs"]
mod network_server;

use network_server::{MockServer, RecordedRequest, Reply};
use serde_json::{json, Value};
use std::fs::{self, DirBuilder};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::{symlink, DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const REQUEST_LIMIT: usize = 1024 * 1024;
const RESPONSE_LIMIT: usize = 4 * 1024 * 1024;
const WAIT: Duration = Duration::from_secs(10);

struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Self {
        // Keep sockaddr_un paths short on macOS, whose default TMPDIR can be long.
        let path = fs::canonicalize("/tmp")
            .unwrap()
            .join(format!("lll-ipc-{:016x}", fastrand::u64(..)));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
    fn socket(&self) -> PathBuf {
        self.0.join("agent.sock")
    }
    fn config(&self, server: &MockServer, providers: bool) -> PathBuf {
        let path = self.0.join(if providers {
            "providers.json"
        } else {
            "endpoint.json"
        });
        let value = if providers {
            json!({
                "default_route":"fixture",
                "providers":[{"id":"p","protocol":"openai_chat","base_url":server.url("/v1"),
                    "keys":[{"id":"k","secret":{"source":"none"}}]}],
                "routes":{"fixture":{"candidates":[{"provider":"p","model":"test-model"}]}},
                "network":{"strict_security":true,"trusted_http_hosts":["127.0.0.1"]}
            })
        } else {
            json!({"base_url":server.url("/v1"),"model":"test-model","api_key_env":null,
                "network":{"trusted_http_hosts":["127.0.0.1"],
                    "limits":{"request_timeout_millis":5000,"total_timeout_millis":5000}}})
        };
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

fn invoke(path: &Path, args: &[&str]) -> Output {
    let mut command = cli();
    command.args(args).arg("--socket").arg(path);
    bounded_output(command)
}

fn json_output(output: Output) -> Value {
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["ok"], true);
    value
}

fn raw(path: &Path, bytes: &[u8]) -> Value {
    let mut stream = UnixStream::connect(path).unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    // An oversized request may be rejected while its tail is still being written.
    let _ = stream.write_all(bytes);
    let _ = stream.shutdown(Shutdown::Write);
    let mut frame = Vec::new();
    BufReader::new(stream)
        .take((RESPONSE_LIMIT + 1) as u64)
        .read_until(b'\n', &mut frame)
        .unwrap();
    assert!(frame.len() <= RESPONSE_LIMIT);
    assert_eq!(frame.last(), Some(&b'\n'));
    serde_json::from_slice(&frame).unwrap()
}

fn request(path: &Path, value: Value) -> Value {
    let mut bytes = serde_json::to_vec(&value).unwrap();
    bytes.push(b'\n');
    raw(path, &bytes)
}

struct Daemon {
    child: Option<Child>,
    path: PathBuf,
}
impl Daemon {
    fn start(config: &Path, path: PathBuf, providers: bool) -> Self {
        let mut command = cli();
        command
            .arg("daemon")
            .arg(if providers { "--providers" } else { "--config" })
            .arg(config)
            .arg("--socket")
            .arg(&path)
            .arg("--state-dir")
            .arg(path.parent().unwrap().join("state"));
        Self::spawn(command, path)
    }
    fn spawn(mut command: Command, path: PathBuf) -> Self {
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut daemon = Self {
            child: Some(child),
            path,
        };
        let deadline = Instant::now() + WAIT;
        loop {
            assert!(
                daemon.child.as_mut().unwrap().try_wait().unwrap().is_none(),
                "daemon exited during startup"
            );
            if daemon.path.exists() {
                let reply = request(&daemon.path, json!({"operation":"status"}));
                if reply["ok"] == true {
                    break;
                }
            }
            assert!(Instant::now() < deadline, "daemon startup timed out");
            thread::sleep(Duration::from_millis(20));
        }
        daemon
    }
    fn stop(mut self) -> Output {
        let result = json_output(invoke(&self.path, &["daemon", "shutdown"]));
        assert_eq!(result["result"]["state"], "stopping");
        let deadline = Instant::now() + WAIT;
        while self.child.as_mut().unwrap().try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "daemon did not exit after shutdown"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let output = self.child.take().unwrap().wait_with_output().unwrap();
        assert!(output.status.success());
        assert!(
            output.stdout.is_empty(),
            "daemon must not log task or model text"
        );
        assert!(
            output.stderr.is_empty(),
            "daemon must not log errors or credentials"
        );
        assert!(!self.path.exists());
        assert!(self.path.with_file_name("agent.sock.lock").is_file());
        output
    }
}
impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // Failure/panic cleanup must never leave an orphan test daemon.
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn answer(text: &str) -> Reply {
    let bytes = serde_json::to_vec(&json!({"choices":[{"message":{"role":"assistant","content":text},"finish_reason":"stop"}]})).unwrap();
    Reply::with_headers(200, &[("content-type", "application/json")], &bytes)
}

fn body(recorded: &RecordedRequest) -> Value {
    serde_json::from_slice(&recorded.body).unwrap()
}
fn delegated(body: &Value) -> bool {
    body["messages"].as_array().unwrap().iter().any(|message| {
        message["role"] == "system"
            && message["content"]
                .as_str()
                .unwrap_or("")
                .contains("delegated sub-agent")
    })
}

fn wait_completed(path: &Path, uid: &str, round: u64) -> Value {
    let deadline = Instant::now() + WAIT;
    loop {
        let reply = request(path, json!({"operation":"query","uid":uid}));
        assert_eq!(reply["ok"], true);
        let child = &reply["result"];
        if child["status"] == "Completed" && child["round"].as_u64().unwrap() >= round {
            return child.clone();
        }
        assert!(Instant::now() < deadline, "child did not complete: {reply}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn real_dispatch_query_send_reuses_uid_and_both_modes_expose_all_tools() {
    for providers in [false, true] {
        let server = MockServer::spawn(|recorded, _| {
            let value = body(recorded);
            if delegated(&value) {
                let continued = value["messages"].as_array().unwrap().iter().any(|message| {
                    message["content"]
                        .as_str()
                        .unwrap_or("")
                        .contains("subagent.message")
                });
                answer(if continued {
                    "child continued"
                } else {
                    "child first"
                })
            } else {
                answer("root observed the result")
            }
        });
        let dir = Sandbox::new();
        let config = dir.config(&server, providers);
        let path = dir.socket();
        let daemon = Daemon::start(&config, path.clone(), providers);
        assert_eq!(fs::symlink_metadata(&dir.0).unwrap().mode() & 0o777, 0o700);
        let socket = fs::symlink_metadata(&path).unwrap();
        assert!(socket.file_type().is_socket());
        assert_eq!(socket.mode() & 0o777, 0o600);
        assert_eq!(socket.uid(), fs::metadata(&config).unwrap().uid());
        let mut args = vec![
            "subagent",
            "dispatch",
            "--foreground",
            "--task",
            "first task",
        ];
        if providers {
            args.extend(["--model", "fixture"]);
        }
        let dispatched = json_output(invoke(&path, &args));
        let uid = dispatched["result"]["uid"].as_str().unwrap();
        let first = wait_completed(&path, uid, 1);
        assert_eq!(first["output"], "child first");
        assert_eq!(first["parent_uid"], "main");
        assert_eq!(first["session_id"], "cli");
        assert_eq!(first["approver"], json!({"kind":"agent","uid":"main"}));
        let before = first["task_uids"].as_array().unwrap().len();
        json_output(invoke(
            &path,
            &[
                "subagent",
                "control",
                "--uid",
                uid,
                "--action",
                "send_message",
                "--message",
                "next task",
            ],
        ));
        let continued = wait_completed(&path, uid, 2);
        assert_eq!(continued["uid"], uid);
        assert_eq!(continued["output"], "child continued");
        assert_eq!(continued["task_uids"].as_array().unwrap().len(), before + 1);
        // Completed children must be continued with a message, never rerolled.
        let refused = invoke(
            &path,
            &["subagent", "control", "--uid", uid, "--action", "reroll"],
        );
        assert!(!refused.status.success());
        let refused: Value = serde_json::from_slice(&refused.stdout).unwrap();
        assert!(refused["result"][0]["error"]
            .as_str()
            .unwrap()
            .contains("Completed sub-agents cannot be rerolled"));
        let queried = json_output(invoke(&path, &["subagent", "query", "--uid", uid]));
        assert_eq!(queried["result"]["uid"], uid);
        let status = json_output(invoke(&path, &["daemon", "status"]));
        let names = status["result"]["tools"].as_array().unwrap();
        for name in [
            "calc",
            "echo",
            "dispatch_sub_agent",
            "query_sub_agent",
            "control_sub_agent",
        ] {
            assert!(names.iter().any(|value| value == name));
        }
        assert!(!names.iter().any(|value| value == "query_task"));
        let deadline = Instant::now() + WAIT;
        loop {
            let records = server.requests();
            let parent: Vec<_> = records
                .iter()
                .map(body)
                .filter(|value| !delegated(value))
                .collect();
            if parent.iter().any(|value| {
                value["messages"]
                    .to_string()
                    .contains(continued["task_uid"].as_str().unwrap())
            }) {
                // Native terminal messages are delivered once per internal task,
                // not once per query, UID, or status poll.
                for value in parent {
                    let mut task_headers = std::collections::HashSet::new();
                    for message in value["messages"].as_array().unwrap() {
                        if let Some(content) = message["content"].as_str() {
                            if content.starts_with("[background task finished]") {
                                let header = content.lines().next().unwrap();
                                assert!(
                                    task_headers.insert(header.to_owned()),
                                    "duplicate terminal delivery"
                                );
                            }
                        }
                    }
                }
                break;
            }
            assert!(
                Instant::now() < deadline,
                "root did not resume for the terminal result"
            );
            thread::sleep(Duration::from_millis(20));
        }
        let records = server.requests();
        for record in records {
            let value = body(&record);
            let names: Vec<_> = value["tools"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|tool| tool.pointer("/function/name").and_then(Value::as_str))
                .collect();
            assert!(names.contains(&"dispatch_sub_agent"));
            assert!(names.contains(&"query_sub_agent"));
            assert!(names.contains(&"control_sub_agent"));
            assert!(!names.contains(&"query_task"));
        }
        daemon.stop();
        assert!(!invoke(&path, &["daemon", "status"]).status.success());
    }
}

#[test]
fn refuses_duplicate_servers_stale_sockets_files_and_symlinks_without_removal() {
    let server = MockServer::spawn(|_, _| answer("unused"));
    let dir = Sandbox::new();
    let config = dir.config(&server, false);
    let path = dir.socket();
    let daemon = Daemon::start(&config, path.clone(), false);
    let identity = fs::symlink_metadata(&path).unwrap().ino();
    let mut duplicate = cli();
    duplicate
        .arg("daemon")
        .arg("--config")
        .arg(&config)
        .arg("--socket")
        .arg(&path);
    assert!(!bounded_output(duplicate).status.success());
    assert_eq!(fs::symlink_metadata(&path).unwrap().ino(), identity);
    assert_eq!(request(&path, json!({"operation":"status"}))["ok"], true);
    daemon.stop();
    for kind in ["regular", "symlink", "stale_socket"] {
        let target = dir.0.join("target");
        fs::write(&target, b"untouched").unwrap();
        match kind {
            "regular" => fs::write(&path, b"do not remove").unwrap(),
            "symlink" => symlink(&target, &path).unwrap(),
            _ => {
                drop(UnixListener::bind(&path).unwrap());
            }
        }
        let ino = fs::symlink_metadata(&path).unwrap().ino();
        let mut command = cli();
        command
            .arg("daemon")
            .arg("--config")
            .arg(&config)
            .arg("--socket")
            .arg(&path);
        assert!(
            !bounded_output(command).status.success(),
            "must refuse {kind}"
        );
        assert!(
            !invoke(&path, &["daemon", "status"]).status.success(),
            "client must refuse {kind}"
        );
        assert_eq!(fs::symlink_metadata(&path).unwrap().ino(), ino);
        assert_eq!(fs::read(&target).unwrap(), b"untouched");
        fs::remove_file(&path).unwrap();
    }
}

#[test]
fn refuses_unsafe_parent_parent_symlink_and_symlink_or_hardlinked_lock() {
    let server = MockServer::spawn(|_, _| answer("unused"));
    let dir = Sandbox::new();
    let config = dir.config(&server, false);
    let unsafe_dir = dir.0.join("unsafe");
    fs::create_dir(&unsafe_dir).unwrap();
    fs::set_permissions(&unsafe_dir, fs::Permissions::from_mode(0o755)).unwrap();
    let alias = dir.0.join("alias");
    symlink(&dir.0, &alias).unwrap();
    for path in [unsafe_dir.join("agent.sock"), alias.join("agent.sock")] {
        let mut command = cli();
        command
            .arg("daemon")
            .arg("--config")
            .arg(&config)
            .arg("--socket")
            .arg(&path);
        assert!(!bounded_output(command).status.success());
        assert!(!path.exists());
    }
    let path = dir.socket();
    let lock = dir.0.join("agent.sock.lock");
    let target = dir.0.join("target");
    fs::write(&target, b"lock target").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    for hardlink in [false, true] {
        if hardlink {
            fs::hard_link(&target, &lock).unwrap();
        } else {
            symlink(&target, &lock).unwrap();
        }
        let mut command = cli();
        command
            .arg("daemon")
            .arg("--config")
            .arg(&config)
            .arg("--socket")
            .arg(&path);
        assert!(!bounded_output(command).status.success());
        assert!(!path.exists());
        assert_eq!(fs::read(&target).unwrap(), b"lock target");
        fs::remove_file(&lock).unwrap();
    }
}

#[test]
fn invalid_incomplete_oversized_and_actor_override_frames_get_generic_json_errors() {
    let server = MockServer::spawn(|_, _| answer("unused"));
    let dir = Sandbox::new();
    let config = dir.config(&server, false);
    let path = dir.socket();
    let daemon = Daemon::start(&config, path.clone(), false);
    for bytes in [
        b"not-json-private-canary\n".to_vec(),
        b"{\"operation\":\"status\"}".to_vec(),
        b"\xff\n".to_vec(),
        b"{\"operation\":\"query\",\"parent\":\"main\"}\n".to_vec(),
        b"{\"operation\":\"status\",\"operation\":\"shutdown\"}\n".to_vec(),
        b"{\"operation\":\"dispatch\",\"request\":{\"task\":\"a\",\"task\":\"b\"}}\n".to_vec(),
        vec![b'x'; REQUEST_LIMIT + 1],
    ] {
        let reply = raw(&path, &bytes);
        assert_eq!(reply["ok"], false);
        assert!(reply["error"].is_string());
        assert!(!reply.to_string().contains("private-canary"));
        assert!(reply.get("result").is_none());
    }
    let unknown = request(&path, json!({"operation":"query","uid":"private-canary"}));
    assert_eq!(unknown["ok"], false);
    assert!(!unknown.to_string().contains("private-canary"));
    let task = request(
        &path,
        json!({"operation":"dispatch","request":{"task":"x".repeat(256 * 1024 + 1)}}),
    );
    assert_eq!(task["ok"], false);
    assert_eq!(server.hits(), 0);
    assert_eq!(request(&path, json!({"operation":"status"}))["ok"], true);
    daemon.stop();
}

#[test]
fn clients_never_autostart_and_xdg_default_is_an_owned_private_subdirectory() {
    let dir = Sandbox::new();
    let mut status = cli();
    status
        .args(["daemon", "status"])
        .env("XDG_RUNTIME_DIR", &dir.0);
    assert!(!bounded_output(status).status.success());
    assert!(!dir.0.join("lll-agent").exists());
    assert!(!dir.socket().exists());
    let server = MockServer::spawn(|_, _| answer("unused"));
    let config = dir.config(&server, false);
    let mut command = cli();
    command
        .arg("daemon")
        .arg("--config")
        .arg(&config)
        .env("XDG_RUNTIME_DIR", &dir.0);
    let daemon = Daemon::spawn(command, dir.0.join("lll-agent/agent.sock"));
    assert_eq!(
        fs::metadata(dir.0.join("lll-agent")).unwrap().mode() & 0o777,
        0o700
    );
    daemon.stop();
}

#[test]
fn default_fallback_uses_the_effective_uid_and_clients_refuse_unsafe_xdg() {
    let server = MockServer::spawn(|_, _| answer("unused"));
    let dir = Sandbox::new();
    let config = dir.config(&server, false);
    let uid = fs::metadata(&config).unwrap().uid();
    let expected = dir.0.join(format!("lll-agent-{uid}/agent.sock"));
    let mut command = cli();
    command
        .arg("daemon")
        .arg("--config")
        .arg(&config)
        .env_remove("XDG_RUNTIME_DIR")
        .env("TMPDIR", &dir.0);
    let daemon = Daemon::spawn(command, expected);
    daemon.stop();
    let unsafe_dir = dir.0.join("unsafe-xdg");
    fs::create_dir(&unsafe_dir).unwrap();
    fs::set_permissions(&unsafe_dir, fs::Permissions::from_mode(0o755)).unwrap();
    for base in [unsafe_dir.as_os_str(), std::ffi::OsStr::new("relative-xdg")] {
        let mut command = cli();
        command
            .args(["daemon", "status"])
            .env("XDG_RUNTIME_DIR", base);
        assert!(!bounded_output(command).status.success());
    }
    assert!(!unsafe_dir.join("lll-agent").exists());
}

#[test]
fn client_rejects_malformed_and_oversized_response_frames() {
    for bytes in [
        b"{\"ok\":true,\"private-canary\":1}\n".to_vec(),
        vec![b'x'; RESPONSE_LIMIT + 1],
    ] {
        let dir = Sandbox::new();
        let path = dir.socket();
        let listener = UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let peer = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        stream
                            .set_write_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let mut input = Vec::new();
                        let _ = BufReader::new(stream.try_clone().unwrap())
                            .take(1024)
                            .read_until(b'\n', &mut input);
                        let _ = stream.write_all(&bytes);
                        return;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if Instant::now() >= deadline {
                            return;
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return,
                }
            }
        });
        let output = invoke(&path, &["daemon", "status"]);
        peer.join().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private-canary"));
    }
}

#[test]
fn slow_child_does_not_block_control_accept_or_shutdown_and_leaves_no_daemon() {
    let (release, gate) = mpsc::channel();
    let gate = Arc::new(Mutex::new(gate));
    let server = MockServer::spawn(move |_, _| {
        Reply::gated(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            b"data: [DONE]\n\n",
            gate.clone(),
        )
    });
    let dir = Sandbox::new();
    let config = dir.config(&server, false);
    let path = dir.socket();
    let daemon = Daemon::start(&config, path.clone(), false);
    let dispatched = json_output(invoke(
        &path,
        &["subagent", "dispatch", "--task", "private slow task"],
    ));
    let uid = dispatched["result"]["uid"].as_str().unwrap();
    assert_eq!(server.wait_for_hits(1, Duration::from_secs(3)), 1);
    let now = Instant::now();
    json_output(invoke(&path, &["daemon", "status"]));
    let control = json_output(invoke(
        &path,
        &["subagent", "control", "--uid", uid, "--action", "cancel"],
    ));
    assert_eq!(control["result"][0]["status"], "Canceled");
    daemon.stop();
    assert!(now.elapsed() < Duration::from_secs(5));
    let _ = release.send(());
    assert!(!invoke(&path, &["subagent", "query"]).status.success());
}

#[test]
fn shutdown_cancels_live_children_and_closes_a_waiting_foreground_client() {
    let (release, gate) = mpsc::channel();
    let gate = Arc::new(Mutex::new(gate));
    let server = MockServer::spawn(move |_, _| {
        Reply::gated(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            b"data: [DONE]\n\n",
            gate.clone(),
        )
    });
    let dir = Sandbox::new();
    let config = dir.config(&server, false);
    let path = dir.socket();
    let daemon = Daemon::start(&config, path.clone(), false);
    let foreground_path = path.clone();
    let foreground = thread::spawn(move || {
        invoke(
            &foreground_path,
            &[
                "subagent",
                "dispatch",
                "--foreground",
                "--task",
                "cancel this live work",
            ],
        )
    });
    assert_eq!(server.wait_for_hits(1, Duration::from_secs(3)), 1);
    let start = Instant::now();
    daemon.stop();
    let output = foreground.join().unwrap();
    assert!(start.elapsed() < Duration::from_secs(5));
    if !output.stdout.is_empty() {
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            reply["ok"] == false
                || reply["result"]["status"] == "Canceled"
                || reply["result"]["status"] == "Failure"
        );
    } else {
        assert!(!output.status.success());
    }
    let _ = release.send(());
    assert!(!path.exists());
}

#[test]
fn root_model_io_is_on_its_own_thread_and_cannot_block_status_or_shutdown() {
    let (release, gate) = mpsc::channel();
    let gate = Arc::new(Mutex::new(gate));
    let server = MockServer::spawn(move |recorded, _| {
        if delegated(&body(recorded)) {
            answer("child finished")
        } else {
            Reply::gated(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                b"data: [DONE]\n\n",
                gate.clone(),
            )
        }
    });
    let dir = Sandbox::new();
    let config = dir.config(&server, false);
    let path = dir.socket();
    let daemon = Daemon::start(&config, path.clone(), false);
    json_output(invoke(
        &path,
        &["subagent", "dispatch", "--task", "finish then wake root"],
    ));
    assert_eq!(server.wait_for_hits(2, Duration::from_secs(4)), 2);
    let status = json_output(invoke(&path, &["daemon", "status"]));
    assert_eq!(status["result"]["root_running"], true);
    let start = Instant::now();
    daemon.stop();
    assert!(start.elapsed() < Duration::from_secs(4));
    let _ = release.send(());
}

#[test]
fn silent_clients_are_bounded_and_deadlines_restore_service() {
    let server = MockServer::spawn(|_, _| answer("unused"));
    let dir = Sandbox::new();
    let config = dir.config(&server, false);
    let path = dir.socket();
    let daemon = Daemon::start(&config, path.clone(), false);
    let silent: Vec<_> = (0..8)
        .map(|_| UnixStream::connect(&path).unwrap())
        .collect();
    thread::sleep(Duration::from_millis(150));
    let mut overflow = UnixStream::connect(&path).unwrap();
    overflow
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let _ = overflow.write_all(b"{\"operation\":\"status\"}\n");
    let mut first = [0u8; 1];
    match overflow.read(&mut first) {
        Ok(0) => {} // excess connection is closed, never queued
        Err(error) => assert!(matches!(
            error.kind(),
            std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::BrokenPipe
        )),
        Ok(_) => panic!("a ninth silent client slot must not be admitted"),
    }
    drop((overflow, silent));
    thread::sleep(Duration::from_millis(100));
    assert_eq!(request(&path, json!({"operation":"status"}))["ok"], true);
    daemon.stop();
}

#[test]
fn response_frame_limit_returns_an_error_instead_of_truncating_json() {
    let huge = "x".repeat(RESPONSE_LIMIT + 1024);
    let server = MockServer::spawn(move |recorded, _| {
        if delegated(&body(recorded)) {
            answer(&huge)
        } else {
            answer("observed")
        }
    });
    let dir = Sandbox::new();
    let config = dir.config(&server, false);
    let path = dir.socket();
    let daemon = Daemon::start(&config, path.clone(), false);
    let reply = request(
        &path,
        json!({"operation":"dispatch","request":{"task":"large reply","background":false}}),
    );
    assert_eq!(reply["ok"], false);
    assert!(reply["error"]
        .as_str()
        .unwrap()
        .contains("response exceeds"));
    assert_eq!(request(&path, json!({"operation":"status"}))["ok"], true);
    daemon.stop();
}

#[test]
fn provider_error_details_do_not_escape_daemon_json_or_logs() {
    let server = MockServer::spawn(|_, _| {
        Reply::with_headers(
            400,
            &[("content-type", "application/json")],
            br#"{"error":{"message":"provider-private-canary"}}"#,
        )
    });
    let dir = Sandbox::new();
    let config = dir.config(&server, false);
    let path = dir.socket();
    let daemon = Daemon::start(&config, path.clone(), false);
    let reply = request(
        &path,
        json!({"operation":"dispatch","request":{"task":"private task","background":false}}),
    );
    assert!(!reply.to_string().contains("provider-private-canary"));
    let queried = request(&path, json!({"operation":"query"}));
    assert!(!queried.to_string().contains("provider-private-canary"));
    daemon.stop();
}
