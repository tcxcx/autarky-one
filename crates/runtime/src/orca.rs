use autarky_core::decisions::FleetIntent;
use autarky_core::fleet::SpokeId;
use autarky_core::secrecy::{ScrubbedText, SecretRedactor};
use autarky_core::ui::{SessionStatus, SessionSummaryView};
use serde::Deserialize;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use tokio::process::Command;

pub const DEFAULT_ORCA_BIN_PATH: &str = "/Applications/Orca.app/Contents/Resources/bin/orca";

pub type ProviderFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Error)]
pub enum AgentProviderError {
    #[error("agent CLI binary not found")]
    BinaryNotFound,
    #[error("no orca endpoints configured")]
    NoEndpointsConfigured,
    #[error("unknown spoke id {0:?}")]
    UnknownSpoke(String),
    #[error("command execution failed: {0}")]
    SpawnFailed(#[source] std::io::Error),
    #[error("command timed out after {0:?}")]
    Timeout(Duration),
    #[error("command exited with status {code:?}: {}", stderr.as_str())]
    NonZeroExit {
        code: Option<i32>,
        stderr: ScrubbedText,
    },
    #[error("invalid JSON response: {}", .0.as_str())]
    InvalidJson(ScrubbedText),
    #[error("provider reported error: {}", .0.as_str())]
    RemoteError(ScrubbedText),
    #[error("intent {0:?} is not supported by this provider")]
    UnsupportedIntent(FleetIntent),
}

pub trait AgentProvider: Send + Sync {
    fn provider_id(&self) -> &str;

    fn list_sessions(&self) -> ProviderFuture<'_, Result<Vec<SessionSummaryView>, AgentProviderError>>;

    fn execute_intent<'a>(
        &'a self,
        intent: FleetIntent,
        target: Option<&'a SpokeId>,
        instruction: &'a ScrubbedText,
    ) -> ProviderFuture<'a, Result<ScrubbedText, AgentProviderError>>;
}

pub fn locate_orca_binary(override_path: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = override_path {
        return path.is_file().then(|| path.to_path_buf());
    }
    let default_path = Path::new(DEFAULT_ORCA_BIN_PATH);
    if default_path.is_file() {
        return Some(default_path.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("orca");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OrcaEndpoint {
    Local {
        spoke_id: SpokeId,
    },
    Remote {
        environment: String,
        spoke_id: SpokeId,
    },
}

impl OrcaEndpoint {
    pub fn local(spoke_id: SpokeId) -> Self {
        Self::Local { spoke_id }
    }

    pub fn remote(environment: impl Into<String>, spoke_id: SpokeId) -> Self {
        Self::Remote {
            environment: environment.into(),
            spoke_id,
        }
    }

    pub fn spoke_id(&self) -> &SpokeId {
        match self {
            Self::Local { spoke_id } | Self::Remote { spoke_id, .. } => spoke_id,
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Local { .. } => "local",
            Self::Remote { environment, .. } => environment.as_str(),
        }
    }
}

#[derive(Clone)]
pub struct OrcaProviderConfig {
    pub provider_id: String,
    pub binary_path: Option<PathBuf>,
    pub timeout: Duration,
    pub endpoints: Vec<OrcaEndpoint>,
    pub redactor: SecretRedactor,
}

impl OrcaProviderConfig {
    pub fn local_default(local_spoke_id: SpokeId) -> Self {
        Self {
            provider_id: "orca".to_string(),
            binary_path: None,
            timeout: Duration::from_secs(10),
            endpoints: vec![OrcaEndpoint::local(local_spoke_id)],
            redactor: SecretRedactor::with_default_blocklist(),
        }
    }

    pub fn with_binary_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.binary_path = Some(path.into());
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_endpoints(mut self, endpoints: Vec<OrcaEndpoint>) -> Self {
        self.endpoints = endpoints;
        self
    }

    pub fn with_redactor(mut self, redactor: SecretRedactor) -> Self {
        self.redactor = redactor;
        self
    }
}

#[derive(Deserialize)]
struct OrcaEnvelope<T> {
    ok: bool,
    result: Option<T>,
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct OrcaTerminalListResult {
    #[serde(default)]
    terminals: Vec<OrcaTerminalEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrcaTerminalEntry {
    handle: String,
    #[serde(default)]
    worktree_path: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    connected: bool,
    #[serde(default)]
    verdict: String,
    #[serde(default)]
    preview: String,
}

#[derive(Deserialize)]
struct OrcaWorktreeListResult {
    #[serde(default)]
    worktrees: Vec<OrcaWorktreeEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrcaWorktreeEntry {
    id: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    branch: String,
    #[serde(default)]
    workspace_status: String,
    #[serde(default)]
    is_archived: bool,
}

#[derive(Deserialize)]
struct OrcaStatusResult {
    runtime: Option<OrcaRuntimeStatus>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrcaRuntimeStatus {
    #[serde(default)]
    state: String,
    #[serde(default)]
    reachable: bool,
    #[serde(default)]
    app_version: String,
}

pub struct OrcaProvider {
    config: OrcaProviderConfig,
}

impl OrcaProvider {
    pub fn new(config: OrcaProviderConfig) -> Self {
        Self { config }
    }

    pub fn endpoints(&self) -> &[OrcaEndpoint] {
        &self.config.endpoints
    }

    async fn run_json<T: for<'de> Deserialize<'de>>(
        &self,
        endpoint: &OrcaEndpoint,
        subcommand: &[&str],
    ) -> Result<T, AgentProviderError> {
        let binary = locate_orca_binary(self.config.binary_path.as_deref())
            .ok_or(AgentProviderError::BinaryNotFound)?;

        let mut cmd = Command::new(binary);
        cmd.args(subcommand)
            .arg("--json")
            .arg("--environment")
            .arg(endpoint.label())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let output = tokio::time::timeout(self.config.timeout, cmd.output())
            .await
            .map_err(|_| AgentProviderError::Timeout(self.config.timeout))?
            .map_err(AgentProviderError::SpawnFailed)?;

        if !output.status.success() {
            let stderr_raw = String::from_utf8_lossy(&output.stderr);
            return Err(AgentProviderError::NonZeroExit {
                code: output.status.code(),
                stderr: self.config.redactor.scrub(stderr_raw.trim()),
            });
        }

        let stdout_raw = String::from_utf8_lossy(&output.stdout);
        let envelope: OrcaEnvelope<T> = serde_json::from_str(&stdout_raw)
            .map_err(|err| AgentProviderError::InvalidJson(self.config.redactor.scrub(&err.to_string())))?;

        if !envelope.ok {
            let msg = envelope
                .error
                .map(|v| v.to_string())
                .unwrap_or_else(|| "orca returned ok=false".to_string());
            return Err(AgentProviderError::RemoteError(
                self.config.redactor.scrub(&msg),
            ));
        }

        envelope.result.ok_or_else(|| {
            AgentProviderError::InvalidJson(self.config.redactor.scrub("missing result field"))
        })
    }

    async fn list_endpoint_sessions(
        &self,
        endpoint: &OrcaEndpoint,
    ) -> Result<Vec<SessionSummaryView>, AgentProviderError> {
        let mut sessions = Vec::new();
        let endpoint_label = self.config.redactor.scrub(endpoint.label());

        let terminals = self
            .run_json::<OrcaTerminalListResult>(endpoint, &["terminal", "list"])
            .await?;
        for term in terminals.terminals {
            let status = if term.connected && term.verdict.eq_ignore_ascii_case("live") {
                SessionStatus::Running
            } else {
                SessionStatus::Idle
            };
            let title_source = if !term.title.trim().is_empty() {
                term.title.as_str()
            } else if !term.preview.trim().is_empty() {
                term.preview.as_str()
            } else {
                term.handle.as_str()
            };
            let session_id = self
                .config
                .redactor
                .scrub(&format!("orca:{}:{}", endpoint_label.as_str(), term.handle))
                .as_str()
                .to_string();
            let worktree = if term.worktree_path.trim().is_empty() {
                None
            } else {
                Some(
                    self.config
                        .redactor
                        .scrub(&term.worktree_path)
                        .as_str()
                        .to_string(),
                )
            };
            sessions.push(SessionSummaryView {
                session_id,
                provider: self.config.provider_id.clone(),
                spoke_id: endpoint.spoke_id().clone(),
                title: self.config.redactor.scrub(title_source),
                status,
                worktree,
            });
        }

        let worktrees = self
            .run_json::<OrcaWorktreeListResult>(endpoint, &["worktree", "list"])
            .await?;
        for wt in worktrees.worktrees {
            if wt.is_archived {
                continue;
            }
            let status = match wt.workspace_status.as_str() {
                "in-progress" => SessionStatus::Running,
                "blocked" => SessionStatus::Blocked,
                "needs-attention" | "review" => SessionStatus::NeedsAttention,
                _ => SessionStatus::Idle,
            };
            let raw_title = if !wt.display_name.trim().is_empty() {
                wt.display_name.as_str()
            } else if !wt.branch.trim().is_empty() {
                wt.branch.as_str()
            } else {
                wt.id.as_str()
            };
            let session_id = self
                .config
                .redactor
                .scrub(&format!("orca-wt:{}:{}", endpoint_label.as_str(), wt.id))
                .as_str()
                .to_string();
            let worktree = if wt.path.trim().is_empty() {
                None
            } else {
                Some(
                    self.config
                        .redactor
                        .scrub(&wt.path)
                        .as_str()
                        .to_string(),
                )
            };
            sessions.push(SessionSummaryView {
                session_id,
                provider: self.config.provider_id.clone(),
                spoke_id: endpoint.spoke_id().clone(),
                title: self.config.redactor.scrub(raw_title),
                status,
                worktree,
            });
        }

        Ok(sessions)
    }

    pub async fn probe_status(
        &self,
        endpoint: &OrcaEndpoint,
    ) -> Result<ScrubbedText, AgentProviderError> {
        let status: OrcaStatusResult = self.run_json(endpoint, &["status"]).await?;
        let summary = match status.runtime {
            Some(rt) => format!(
                "orca[{}]: state={} reachable={} version={}",
                endpoint.label(),
                rt.state,
                rt.reachable,
                rt.app_version
            ),
            None => format!("orca[{}]: status ok (no runtime field)", endpoint.label()),
        };
        Ok(self.config.redactor.scrub(&summary))
    }
}

impl AgentProvider for OrcaProvider {
    fn provider_id(&self) -> &str {
        &self.config.provider_id
    }

    fn list_sessions(
        &self,
    ) -> ProviderFuture<'_, Result<Vec<SessionSummaryView>, AgentProviderError>> {
        Box::pin(async move {
            let mut all = Vec::new();
            let mut last_err = None;
            for endpoint in &self.config.endpoints {
                match self.list_endpoint_sessions(endpoint).await {
                    Ok(mut rows) => all.append(&mut rows),
                    Err(err) => last_err = Some(err),
                }
            }
            if all.is_empty() {
                if let Some(err) = last_err {
                    return Err(err);
                }
            }
            Ok(all)
        })
    }

    fn execute_intent<'a>(
        &'a self,
        intent: FleetIntent,
        target: Option<&'a SpokeId>,
        instruction: &'a ScrubbedText,
    ) -> ProviderFuture<'a, Result<ScrubbedText, AgentProviderError>> {
        Box::pin(async move {
            if self.config.endpoints.is_empty() {
                return Err(AgentProviderError::NoEndpointsConfigured);
            }
            let endpoint = match target {
                Some(spoke) => self
                    .config
                    .endpoints
                    .iter()
                    .find(|ep| ep.spoke_id() == spoke)
                    .ok_or_else(|| AgentProviderError::UnknownSpoke(spoke.as_str().to_string()))?,
                None => &self.config.endpoints[0],
            };

            match intent {
                FleetIntent::StatusSummary => self.probe_status(endpoint).await,
                FleetIntent::InspectLogs | FleetIntent::CheckTests => {
                    let terminals: OrcaTerminalListResult =
                        self.run_json(endpoint, &["terminal", "list"]).await?;
                    let live_count = terminals
                        .terminals
                        .iter()
                        .filter(|t| t.connected && t.verdict.eq_ignore_ascii_case("live"))
                        .count();
                    let summary = format!(
                        "orca[{}]: {:?} across {} live / {} total terminals (instruction={})",
                        endpoint.label(),
                        intent,
                        live_count,
                        terminals.terminals.len(),
                        instruction.as_str()
                    );
                    Ok(self.config.redactor.scrub(&summary))
                }
                _ => Err(AgentProviderError::UnsupportedIntent(intent)),
            }
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderFailure {
    pub provider_id: String,
    pub message: ScrubbedText,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergedSessions {
    pub sessions: Vec<SessionSummaryView>,
    pub errors: Vec<ProviderFailure>,
}

#[derive(Default)]
pub struct AgentFleet {
    providers: Vec<Arc<dyn AgentProvider>>,
    redactor: SecretRedactor,
}

impl AgentFleet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_redactor(mut self, redactor: SecretRedactor) -> Self {
        self.redactor = redactor;
        self
    }

    pub fn register(&mut self, provider: Arc<dyn AgentProvider>) {
        self.providers.push(provider);
    }

    pub fn with_provider(mut self, provider: Arc<dyn AgentProvider>) -> Self {
        self.register(provider);
        self
    }

    pub fn provider_count(&self) -> usize {
        self.providers.len()
    }

    pub async fn merged_sessions(&self) -> MergedSessions {
        let mut merged = MergedSessions::default();
        for provider in &self.providers {
            match provider.list_sessions().await {
                Ok(mut rows) => merged.sessions.append(&mut rows),
                Err(err) => merged.errors.push(ProviderFailure {
                    provider_id: provider.provider_id().to_string(),
                    message: self.redactor.scrub(&err.to_string()),
                }),
            }
        }
        merged
    }
}
