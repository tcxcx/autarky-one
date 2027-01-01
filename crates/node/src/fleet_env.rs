use autarky_core::{resolve_fleet_paths, FleetId, FleetPaths};
use autarky_runtime::fleet_lock::FleetLockGuard;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const RUNTIME_DESCRIPTOR_FILE: &str = "brain-runtime.json";
pub const DEFAULT_UI_PORT: u16 = 7420;
pub const DEFAULT_MESH_PORT: u16 = 7421;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeDescriptor {
    #[serde(default = "FleetId::default_fleet")]
    pub fleet_id: FleetId,
    pub ui_port: u16,
    pub launch_token: String,
    pub mesh_bind: Option<String>,
    pub pid: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningFleetInfo {
    pub fleet_id: FleetId,
    pub ui_port: u16,
    pub mesh_bind: Option<String>,
    pub pid: u32,
    pub state_dir: PathBuf,
}

pub fn resolve_fleet_environment(
    fleet_id: &FleetId,
    state_dir_override: Option<PathBuf>,
) -> FleetPaths {
    let base = crate::resolve_base_state_dir();
    resolve_fleet_paths(fleet_id, &base, state_dir_override)
}

pub fn default_ui_port_for(fleet_id: &FleetId) -> u16 {
    if fleet_id.is_default() {
        DEFAULT_UI_PORT
    } else {
        0
    }
}

pub fn default_mesh_port_for(fleet_id: &FleetId) -> u16 {
    if fleet_id.is_default() {
        DEFAULT_MESH_PORT
    } else {
        0
    }
}

#[cfg(unix)]
fn is_process_alive(pid: u32) -> bool {
    let Ok(raw_pid) = i32::try_from(pid) else {
        return false;
    };
    if raw_pid <= 0 {
        return false;
    }
    let rc = unsafe { libc::kill(raw_pid, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn is_process_alive(pid: u32) -> bool {
    pid > 0
}

fn read_running_descriptor(dir: &Path, fallback_fleet: FleetId) -> Option<RunningFleetInfo> {
    let desc_path = dir.join(RUNTIME_DESCRIPTOR_FILE);
    let meta = std::fs::symlink_metadata(&desc_path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let raw = std::fs::read_to_string(&desc_path).ok()?;
    let desc: RuntimeDescriptor = serde_json::from_str(&raw).ok()?;
    if !is_process_alive(desc.pid) || !FleetLockGuard::is_lock_held(&dir.join("brain.lock")) {
        return None;
    }
    let fleet_id = if desc.fleet_id.is_default() && !fallback_fleet.is_default() {
        fallback_fleet
    } else {
        desc.fleet_id
    };
    Some(RunningFleetInfo {
        fleet_id,
        ui_port: desc.ui_port,
        mesh_bind: desc.mesh_bind,
        pid: desc.pid,
        state_dir: dir.to_path_buf(),
    })
}

pub fn list_running_fleets(base_state_dir: &Path) -> Vec<RunningFleetInfo> {
    let mut found = Vec::new();
    if let Some(info) = read_running_descriptor(base_state_dir, FleetId::default_fleet()) {
        found.push(info);
    }
    let fleets_dir = base_state_dir.join("fleets");
    if let Ok(entries) = std::fs::read_dir(&fleets_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() || !ft.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Ok(fleet_id) = FleetId::parse(name) else {
                continue;
            };
            if let Some(info) = read_running_descriptor(&path, fleet_id) {
                found.push(info);
            }
        }
    }
    found.sort_by(|a, b| a.fleet_id.cmp(&b.fleet_id));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_descriptor_defaults_missing_fleet_id_and_lists_live_fleets() {
        let base = std::env::temp_dir().join(format!(
            "autarky-fleet-env-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("fleets/studio")).expect("create studio dir");
        std::fs::create_dir_all(base.join("fleets/dead")).expect("create dead dir");

        let legacy_json = serde_json::json!({
            "uiPort": 7420,
            "launchToken": "tok_default",
            "meshBind": null,
            "pid": std::process::id()
        });
        std::fs::write(
            base.join(RUNTIME_DESCRIPTOR_FILE),
            serde_json::to_vec(&legacy_json).unwrap(),
        )
        .expect("write default descriptor");

        let studio = RuntimeDescriptor {
            fleet_id: FleetId::parse("studio").expect("studio"),
            ui_port: 54102,
            launch_token: "tok_studio".to_string(),
            mesh_bind: Some("100.96.0.2:54103".to_string()),
            pid: std::process::id(),
        };
        std::fs::write(
            base.join("fleets/studio").join(RUNTIME_DESCRIPTOR_FILE),
            serde_json::to_vec(&studio).unwrap(),
        )
        .expect("write studio descriptor");

        let dead = RuntimeDescriptor {
            fleet_id: FleetId::parse("dead").expect("dead"),
            ui_port: 54199,
            launch_token: "tok_dead".to_string(),
            mesh_bind: None,
            pid: 999_999,
        };
        std::fs::write(
            base.join("fleets/dead").join(RUNTIME_DESCRIPTOR_FILE),
            serde_json::to_vec(&dead).unwrap(),
        )
        .expect("write dead descriptor");

        let _default_lock =
            FleetLockGuard::acquire(&base.join("brain.lock")).expect("hold default lock");
        let _studio_lock = FleetLockGuard::acquire(&base.join("fleets/studio/brain.lock"))
            .expect("hold studio lock");

        std::fs::create_dir_all(base.join("fleets/stale")).expect("create stale dir");
        let stale = RuntimeDescriptor {
            fleet_id: FleetId::parse("stale").expect("stale"),
            ui_port: 54198,
            launch_token: "tok_stale".to_string(),
            mesh_bind: None,
            pid: std::process::id(),
        };
        std::fs::write(
            base.join("fleets/stale").join(RUNTIME_DESCRIPTOR_FILE),
            serde_json::to_vec(&stale).unwrap(),
        )
        .expect("write stale descriptor");
        let stale_lock_path = base.join("fleets/stale/brain.lock");
        let stale_guard = FleetLockGuard::acquire(&stale_lock_path).expect("create stale lock");
        drop(stale_guard);

        let listed = list_running_fleets(&base);
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].fleet_id.as_str(), "default");
        assert_eq!(listed[0].ui_port, 7420);
        assert_eq!(listed[1].fleet_id.as_str(), "studio");
        assert_eq!(listed[1].ui_port, 54102);

        drop(_default_lock);
        drop(_studio_lock);
        let _ = std::fs::remove_dir_all(&base);
    }
}
