use super::*;

#[test]
fn hostile_field_names_and_debug_views_do_not_echo_credentials() {
    let canary = "canary-do-not-echo";
    let duplicate = format!("{{\"{canary}\":1,\"{canary}\":2}}");
    let error = parse_value_bytes(Some(ConfigFormat::Json), duplicate.as_bytes()).unwrap_err();
    assert!(!error.to_string().contains(canary));
    let invalid = format!("{{\"{canary}\":true}}");
    let error = parse_config_bytes(ConfigFormat::Json, invalid.as_bytes()).unwrap_err();
    assert!(!error.to_string().contains(canary));
    let expectation = Expectation::Replace(canary.as_bytes().to_vec());
    assert!(!format!("{expectation:?}").contains(canary));
    let document = ConfigDocument {
        path: PathBuf::from("config.json"),
        format: ConfigFormat::Json,
        bytes: canary.as_bytes().to_vec(),
    };
    assert!(!format!("{document:?}").contains(canary));
    let mut header = serde_json::json!({"headers":{"user-agent":canary}});
    redact_value(&mut header);
    assert!(!header.to_string().contains(canary));
}

struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "lll-store-security-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn settings() -> ProvidersConfig {
    serde_json::from_value(
        serde_json::json!({"providers":[{"id":"p","protocol":"openai_chat","keys":[
        {"id":"k","secret":{"source":"none"}}
    ]}],"routes":{"default":{"candidates":[{"provider":"p","model":"fixture"}]}}}),
    )
    .unwrap()
}

#[test]
fn concurrent_stale_writers_cannot_both_publish() {
    let dir = Sandbox::new();
    let path = dir.0.join("providers.json");
    let settings = settings();
    save_config(&path, &settings, ConfigFormat::Json, &Expectation::Create).unwrap();
    let before = fs::read(&path).unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let mut workers = Vec::new();
    for tokens in [2, 3] {
        let path = path.clone();
        let mut next = settings.clone();
        next.routes.get_mut("default").unwrap().max_tokens = tokens;
        let expected = before.clone();
        let barrier = barrier.clone();
        workers.push(std::thread::spawn(move || {
            barrier.wait();
            save_config(
                &path,
                &next,
                ConfigFormat::Json,
                &Expectation::Replace(expected),
            )
            .is_ok()
        }));
    }
    let succeeded = workers
        .into_iter()
        .map(|worker| usize::from(worker.join().unwrap()))
        .sum::<usize>();
    assert_eq!(succeeded, 1);
}

#[test]
fn writer_lock_is_retained_and_contending_writes_fail_closed() {
    let dir = Sandbox::new();
    let path = dir.0.join("providers.json");
    let guard = lock_writer(&dir.0, std::ffi::OsStr::new("providers.json")).unwrap();
    assert!(save_config(&path, &settings(), ConfigFormat::Json, &Expectation::Create).is_err());
    assert!(!path.exists());
    drop(guard);
    assert!(dir.0.join(".providers.json.lock").is_file());
    save_config(&path, &settings(), ConfigFormat::Json, &Expectation::Create).unwrap();
}
