#[cfg(feature = "webui")]
pub mod actors;

#[cfg(feature = "edge")]
pub mod spoke;

#[cfg(feature = "webui")]
pub mod web;

#[cfg(any(feature = "webui", feature = "edge"))]
pub fn resolve_state_dir(override_dir: Option<std::path::PathBuf>) -> std::path::PathBuf {
    if let Some(dir) = override_dir {
        return dir;
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        return std::path::PathBuf::from(home).join(".local/state/autarky-one");
    }
    std::path::PathBuf::from(".autarky-one")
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