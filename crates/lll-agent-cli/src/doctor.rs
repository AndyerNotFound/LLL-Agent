use crate::paths::AppPaths;
use agent_inbox::{AgentAddress, AgentInbox, InboxConfig, SqliteHistory};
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
    pub app_home: Option<PathBuf>,
    pub config_dir: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub resources_dir: Option<PathBuf>,
    pub temp_dir: Option<PathBuf>,
    pub storage_check: &'static str,
    pub network_checked: bool,
    pub model_available: bool,
}

pub fn inspect() -> Report {
    inspect_paths(AppPaths::discover().ok())
}

fn inspect_paths(paths: Option<AppPaths>) -> Report {
    let success = paths
        .as_ref()
        .is_some_and(|paths| storage_roundtrip(paths).is_ok());
    Report {
        schema: 1,
        success,
        preview: true,
        version: env!("CARGO_PKG_VERSION"),
        target: env!("LLL_AGENT_BUILD_TARGET"),
        os: env::consts::OS,
        arch: env::consts::ARCH,
        termux: cfg!(target_os = "android") && env::var_os("PREFIX").is_some(),
        app_home: paths.as_ref().map(|p| p.root().to_path_buf()),
        config_dir: paths.as_ref().map(|p| p.config_dir().to_path_buf()),
        data_dir: paths.as_ref().map(|p| p.data_dir().to_path_buf()),
        resources_dir: paths.as_ref().map(AppPaths::resources_dir),
        temp_dir: paths.as_ref().map(AppPaths::temp_dir),
        storage_check: if success { "passed" } else { "failed" },
        network_checked: false,
        model_available: false,
    }
}

fn storage_roundtrip(paths: &AppPaths) -> Result<(), ()> {
    let temp = paths.scratch("doctor-").map_err(|_| ())?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn doctor_tests_the_reported_home_and_cleans_its_sqlite_scratch() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".lllwa");
        fs::create_dir(&root).unwrap();
        let sentinel = root.join("user-config");
        fs::write(&sentinel, b"keep-existing-data").unwrap();
        let report = inspect_paths(Some(AppPaths::from_home(home.path()).unwrap()));
        assert!(report.success);
        assert_eq!(report.config_dir.as_deref(), Some(root.as_path()));
        assert_eq!(report.data_dir, report.config_dir);
        assert_eq!(report.resources_dir, Some(root.join("resources")));
        assert_eq!(report.temp_dir, Some(root.join("tmp")));
        assert_eq!(fs::read_dir(root.join("tmp")).unwrap().count(), 0);
        assert_eq!(fs::read(sentinel).unwrap(), b"keep-existing-data");
    }

    #[test]
    fn unavailable_or_blocked_home_reports_failure_without_fallback() {
        let missing = inspect_paths(None);
        assert!(!missing.success);
        assert_eq!(missing.storage_check, "failed");
        assert!(missing.app_home.is_none() && missing.temp_dir.is_none());
        let home = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_home(home.path()).unwrap();
        fs::write(paths.root(), b"blocked").unwrap();
        let report = inspect_paths(Some(paths));
        assert!(!report.success);
        assert_eq!(fs::read(home.path().join(".lllwa")).unwrap(), b"blocked");
        assert_eq!(fs::read_dir(home.path()).unwrap().count(), 1);
    }
}
