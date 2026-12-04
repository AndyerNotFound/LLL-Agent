use agent_inbox::{AgentAddress, AgentInbox, InboxConfig, SqliteHistory};
use directories::ProjectDirs;
use serde::Serialize;
use std::{env, path::PathBuf};

#[derive(Serialize)]
pub struct Report {
    pub schema: u32,
    pub success: bool,
    pub preview: bool,
    pub version: &'static str,
    pub target: &'static str,
    pub os: &'static str,
    pub arch: &'static str,
    pub termux: bool,
    pub config_dir: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub temp_dir: PathBuf,
    pub storage_check: &'static str,
    pub network_checked: bool,
    pub model_available: bool,
}

pub fn inspect() -> Report {
    let dirs = ProjectDirs::from("org", "LLL-Agent", "LLL-Agent");
    let success = storage_roundtrip().is_ok();
    Report {
        schema: 1,
        success,
        preview: true,
        version: env!("CARGO_PKG_VERSION"),
        target: env!("LLL_AGENT_BUILD_TARGET"),
        os: env::consts::OS,
        arch: env::consts::ARCH,
        termux: cfg!(target_os = "android") && env::var_os("PREFIX").is_some(),
        config_dir: dirs.as_ref().map(|d| d.config_dir().to_path_buf()),
        data_dir: dirs.as_ref().map(|d| d.data_local_dir().to_path_buf()),
        temp_dir: env::temp_dir(),
        storage_check: if success { "passed" } else { "failed" },
        network_checked: false,
        model_available: false,
    }
}

fn storage_roundtrip() -> Result<(), ()> {
    let temp = tempfile::tempdir().map_err(|_| ())?;
    let address = AgentAddress::new("doctor", "main").map_err(|_| ())?;
    let mut inbox =
        AgentInbox::new_in(address.clone(), InboxConfig::default(), temp.path()).map_err(|_| ())?;
    let mut history = SqliteHistory::open(temp.path().join("health.sqlite")).map_err(|_| ())?;
    let id = inbox
        .sender()
        .send_input("offline health check")
        .map_err(|_| ())?;
    let delivery = inbox.try_receive().map_err(|_| ())?.ok_or(())?;
    let committed = delivery.commit(&mut history).map_err(|_| ())?;
    let stored = history.read_after(&address, 0, 1).map_err(|_| ())?;
    if committed.len() != 1 || stored.len() != 1 || stored[0].message.id != id {
        return Err(());
    }
    Ok(())
}
