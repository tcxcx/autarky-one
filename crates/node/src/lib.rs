#[cfg(feature = "webui")]
pub mod actors;

#[cfg(feature = "webui")]
pub mod fleet_env;

#[cfg(feature = "edge")]
pub mod spoke;

#[cfg(feature = "webui")]
pub mod web;

#[cfg(feature = "webui")]
pub mod workers;

#[cfg(any(feature = "webui", feature = "edge"))]
pub fn resolve_base_state_dir() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("AUTARKY_STATE_DIR").filter(|v| !v.is_empty()) {
        return std::path::PathBuf::from(dir);
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        return std::path::PathBuf::from(home).join(".local/state/autarky-one");
    }
    std::path::PathBuf::from(".autarky-one")
}

#[cfg(any(feature = "webui", feature = "edge"))]
pub fn resolve_state_dir(override_dir: Option<std::path::PathBuf>) -> std::path::PathBuf {
    override_dir.unwrap_or_else(resolve_base_state_dir)
}

#[cfg(any(feature = "webui", feature = "edge"))]
pub fn resolve_fleet_state_dir(
    fleet_id: &autarky_core::FleetId,
    override_dir: Option<std::path::PathBuf>,
) -> std::path::PathBuf {
    let base = resolve_base_state_dir();
    autarky_core::resolve_fleet_paths(fleet_id, &base, override_dir).state_dir
}

#[cfg(any(feature = "webui", feature = "edge"))]
pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}