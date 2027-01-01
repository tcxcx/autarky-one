use autarky_core::decisions::{
    resolve_spoken_node, CompiledSystemPrefix, ConfidenceGate, DecisionOutcome, RawLogprob,
    TokenLogprob,
};
use autarky_core::fleet::{FleetRoster, KillSwitchLatch};
use autarky_core::secrecy::ScrubbedText;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use thiserror::Error;

const MODEL_RELATIVE_PATH: &str = ".cache/autarky-one/models/llm/Qwen3-1.7B-Q4_K_M.gguf";
pub const HOMEBREW_LLAMA_SERVER_PATH: &str = "/opt/homebrew/bin/llama-server";

pub fn default_qwen3_model_path() -> PathBuf {
    if let Some(override_path) = std::env::var_os("AUTARKY_DECISIONS_MODEL") {
        if !override_path.is_empty() {
            return PathBuf::from(override_path);
        }
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        if !home.is_empty() {
            return PathBuf::from(home).join(MODEL_RELATIVE_PATH);
        }
    }
    PathBuf::from(MODEL_RELATIVE_PATH)
}

#[derive(Debug, Error)]
pub enum DecisionRuntimeError {
    #[error("llama-server binary not found")]
    BinaryNotFound,
    #[error("model file not found at {0}")]
    ModelNotFound(PathBuf),
    #[error("failed to bind free loopback port: {0}")]
    PortAllocation(#[source] std::io::Error),
    #[error("failed to spawn llama-server: {0}")]
    SpawnFailed(#[source] std::io::Error),
    #[error("llama-server exited prematurely with status {0:?}")]
    ExitedPrematurely(Option<i32>),
    #[error("llama-server health check timed out after {0:?}")]
    HealthTimeout(Duration),
    #[error("http client construction failed: {0}")]
    ClientInit(#[source] reqwest::Error),
    #[error("decision backend request failed: {0}")]
    RequestFailed(#[source] reqwest::Error),
    #[error("decision backend returned HTTP {status}: {body}")]
    HttpStatus { status: u16, body: String },
    #[error("failed to parse decision response JSON: {0}")]
    InvalidResponse(String),
    #[error("decision backend unavailable: {0}")]
    BackendUnavailable(&'static str),
}

pub fn locate_llama_server(override_path: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = override_path {
        return path.is_file().then(|| path.to_path_buf());
    }
    let homebrew = Path::new(HOMEBREW_LLAMA_SERVER_PATH);
    if homebrew.is_file() {
        return Some(homebrew.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("llama-server");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn find_free_loopback_port() -> Result<u16, DecisionRuntimeError> {
    let listener =
        TcpListener::bind(("127.0.0.1", 0)).map_err(DecisionRuntimeError::PortAllocation)?;
    listener
        .local_addr()
        .map(|addr| addr.port())
        .map_err(DecisionRuntimeError::PortAllocation)
}

#[derive(Debug)]
pub struct LlamaServerSupervisor {
    child: Option<Child>,
    pid: u32,
    port: u16,
    base_url: String,
}

impl LlamaServerSupervisor {
    pub async fn spawn(
        binary_override: Option<&Path>,
        model_path: &Path,
        startup_timeout: Duration,
    ) -> Result<Self, DecisionRuntimeError> {
        let binary = locate_llama_server(binary_override)
            .ok_or(DecisionRuntimeError::BinaryNotFound)?;
        if !model_path.is_file() {
            return Err(DecisionRuntimeError::ModelNotFound(model_path.to_path_buf()));
        }
        let port = find_free_loopback_port()?;
        let base_url = format!("http://127.0.0.1:{port}");

        let child = Command::new(&binary)
            .arg("-m")
            .arg(model_path)
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "-ngl",
                "99",
                "-fa",
                "on",
                "-np",
                "2",
                "-c",
                "2048",
                "--log-disable",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(DecisionRuntimeError::SpawnFailed)?;

        let pid = child.id();
        let mut supervisor = Self {
            child: Some(child),
            pid,
            port,
            base_url,
        };
        supervisor.wait_until_healthy(startup_timeout).await?;
        Ok(supervisor)
    }

    async fn wait_until_healthy(&mut self, timeout: Duration) -> Result<(), DecisionRuntimeError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(1))
            .build()
            .map_err(DecisionRuntimeError::ClientInit)?;
        let health_url = format!("{}/health", self.base_url);
        let deadline = Instant::now() + timeout;

        while Instant::now() < deadline {
            if let Some(child) = self.child.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    return Err(DecisionRuntimeError::ExitedPrematurely(status.code()));
                }
            }
            if let Ok(resp) = client.get(&health_url).send().await {
                if resp.status().is_success() {
                    return Ok(());
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err(DecisionRuntimeError::HealthTimeout(timeout))
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }
}

impl Drop for LlamaServerSupervisor {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            if matches!(child.try_wait(), Ok(None)) {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
    }
}

#[derive(Clone, Debug)]
pub struct DecisionEngineConfig {
    pub model_path: PathBuf,
    pub llama_server_bin: Option<PathBuf>,
    pub startup_timeout: Duration,
    pub request_timeout: Duration,
    pub system_prefix: CompiledSystemPrefix,
    pub confidence_gate: ConfidenceGate,
}

impl DecisionEngineConfig {
    pub fn phase1_qwen3_local() -> Self {
        Self {
            model_path: default_qwen3_model_path(),
            llama_server_bin: None,
            startup_timeout: Duration::from_secs(60),
            request_timeout: Duration::from_secs(10),
            system_prefix: CompiledSystemPrefix::phase1_evaristo_router(),
            confidence_gate: ConfidenceGate::default(),
        }
    }

    pub fn with_model_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.model_path = path.into();
        self
    }

    pub fn with_llama_server_bin(mut self, path: impl Into<PathBuf>) -> Self {
        self.llama_server_bin = Some(path.into());
        self
    }

    pub fn with_startup_timeout(mut self, timeout: Duration) -> Self {
        self.startup_timeout = timeout;
        self
    }

    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    pub fn with_system_prefix(mut self, prefix: CompiledSystemPrefix) -> Self {
        self.system_prefix = prefix;
        self
    }

    pub fn with_confidence_gate(mut self, gate: ConfidenceGate) -> Self {
        self.confidence_gate = gate;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecisionTelemetry {
    pub last_prefix_sha256: [u8; 32],
    pub last_latency: Option<Duration>,
    pub request_count: u64,
}

type BackendFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

trait DecisionBackend: Send + Sync {
    fn endpoint_url(&self) -> Option<&str>;
    fn classify<'a>(
        &'a self,
        prefix: &'a CompiledSystemPrefix,
        user_message: &'a str,
    ) -> BackendFuture<'a, Result<Vec<TokenLogprob>, DecisionRuntimeError>>;
}

#[derive(Serialize)]
struct ChatMessage<'a> {
    role: &'static str,
    content: &'a str,
}

#[derive(Serialize)]
struct ChatTemplateKwargs {
    enable_thinking: bool,
}

#[derive(Serialize)]
struct ChatCompletionRequest<'a> {
    messages: [ChatMessage<'a>; 2],
    chat_template_kwargs: ChatTemplateKwargs,
    max_tokens: u32,
    temperature: f32,
    logprobs: bool,
    top_logprobs: u32,
}

#[derive(Deserialize)]
struct ChatCompletionResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Deserialize)]
struct ChatChoice {
    logprobs: Option<ChoiceLogprobs>,
}

#[derive(Deserialize)]
struct ChoiceLogprobs {
    content: Vec<ContentLogprob>,
}

#[derive(Deserialize)]
struct ContentLogprob {
    #[serde(default)]
    top_logprobs: Vec<RawCandidate>,
}

#[derive(Deserialize)]
struct RawCandidate {
    token: String,
    logprob: f32,
}

struct LlamaChatBackend {
    client: reqwest::Client,
    base_url: String,
    completions_url: String,
}

impl LlamaChatBackend {
    fn new(base_url: impl Into<String>, timeout: Duration) -> Result<Self, DecisionRuntimeError> {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let completions_url = format!("{base_url}/v1/chat/completions");
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(DecisionRuntimeError::ClientInit)?;
        Ok(Self {
            client,
            base_url,
            completions_url,
        })
    }
}

impl DecisionBackend for LlamaChatBackend {
    fn endpoint_url(&self) -> Option<&str> {
        Some(&self.base_url)
    }

    fn classify<'a>(
        &'a self,
        prefix: &'a CompiledSystemPrefix,
        user_message: &'a str,
    ) -> BackendFuture<'a, Result<Vec<TokenLogprob>, DecisionRuntimeError>> {
        Box::pin(async move {
            let system_content = prefix.as_str();

            let payload = ChatCompletionRequest {
                messages: [
                    ChatMessage {
                        role: "system",
                        content: system_content,
                    },
                    ChatMessage {
                        role: "user",
                        content: user_message,
                    },
                ],
                chat_template_kwargs: ChatTemplateKwargs {
                    enable_thinking: false,
                },
                max_tokens: 1,
                temperature: 0.0,
                logprobs: true,
                top_logprobs: 16,
            };

            let response = self
                .client
                .post(&self.completions_url)
                .json(&payload)
                .send()
                .await
                .map_err(DecisionRuntimeError::RequestFailed)?;

            let status = response.status();
            if !status.is_success() {
                let body = response.text().await.unwrap_or_default();
                return Err(DecisionRuntimeError::HttpStatus {
                    status: status.as_u16(),
                    body,
                });
            }

            let parsed: ChatCompletionResponse = response
                .json()
                .await
                .map_err(|err| DecisionRuntimeError::InvalidResponse(err.to_string()))?;

            parse_top_logprobs(&parsed)
        })
    }
}

fn parse_top_logprobs(
    response: &ChatCompletionResponse,
) -> Result<Vec<TokenLogprob>, DecisionRuntimeError> {
    let raw_candidates = response
        .choices
        .first()
        .and_then(|choice| choice.logprobs.as_ref())
        .and_then(|lp| lp.content.first())
        .map(|entry| entry.top_logprobs.as_slice())
        .ok_or_else(|| {
            DecisionRuntimeError::InvalidResponse(
                "missing choices[0].logprobs.content[0].top_logprobs".to_string(),
            )
        })?;

    Ok(raw_candidates
        .iter()
        .filter_map(|cand| {
            RawLogprob::try_new(cand.logprob)
                .ok()
                .map(|logprob| TokenLogprob {
                    token: cand.token.clone(),
                    logprob,
                })
        })
        .collect())
}

struct ClefSystemOneStub;

impl DecisionBackend for ClefSystemOneStub {
    fn endpoint_url(&self) -> Option<&str> {
        None
    }

    fn classify<'a>(
        &'a self,
        _prefix: &'a CompiledSystemPrefix,
        _user_message: &'a str,
    ) -> BackendFuture<'a, Result<Vec<TokenLogprob>, DecisionRuntimeError>> {
        Box::pin(async move {
            Err(DecisionRuntimeError::BackendUnavailable(
                "Clef-Flash /v1/systemone adapter is scheduled for Phase 2",
            ))
        })
    }
}

fn format_user_message(canonical_text: &str, roster: &FleetRoster) -> String {
    let mut nodes_summary = String::new();
    for (idx, node) in roster.nodes.iter().enumerate() {
        if idx > 0 {
            nodes_summary.push_str(", ");
        }
        let state = if node.online { "online" } else { "offline" };
        nodes_summary.push_str(node.id.as_str());
        nodes_summary.push('(');
        nodes_summary.push_str(state);
        nodes_summary.push(')');
    }
    format!(
        "Answer with exactly ONE single capital letter (T, L, F, G, S, H, or A) only.\n\
         T = check or run tests on a node\n\
         L = inspect or check logs on a node\n\
         F = focus a node screen\n\
         G = sync git on a node\n\
         S = status summary\n\
         H = halt or stop everything\n\
         A = screen triage\n\
         Fleet nodes: [{nodes_summary}]\n\
         Command: {canonical_text}\n\
         Letter:"
    )
}

pub struct DecisionEngine {
    backend: Box<dyn DecisionBackend>,
    supervisor: Option<LlamaServerSupervisor>,
    system_prefix: CompiledSystemPrefix,
    confidence_gate: ConfidenceGate,
    kill_switch: KillSwitchLatch,
    telemetry: Mutex<DecisionTelemetry>,
}

impl DecisionEngine {
    pub async fn start_with_llama(
        config: DecisionEngineConfig,
        kill_switch: KillSwitchLatch,
    ) -> Result<Self, DecisionRuntimeError> {
        let supervisor = LlamaServerSupervisor::spawn(
            config.llama_server_bin.as_deref(),
            &config.model_path,
            config.startup_timeout,
        )
        .await?;
        let base_url = supervisor.base_url().to_string();
        let backend = LlamaChatBackend::new(base_url, config.request_timeout)?;
        let initial_sha = config.system_prefix.sha256();
        Ok(Self {
            backend: Box::new(backend),
            supervisor: Some(supervisor),
            system_prefix: config.system_prefix,
            confidence_gate: config.confidence_gate,
            kill_switch,
            telemetry: Mutex::new(DecisionTelemetry {
                last_prefix_sha256: initial_sha,
                last_latency: None,
                request_count: 0,
            }),
        })
    }

    pub fn with_endpoint(
        base_url: impl Into<String>,
        config: DecisionEngineConfig,
        kill_switch: KillSwitchLatch,
    ) -> Result<Self, DecisionRuntimeError> {
        let backend = LlamaChatBackend::new(base_url, config.request_timeout)?;
        let initial_sha = config.system_prefix.sha256();
        Ok(Self {
            backend: Box::new(backend),
            supervisor: None,
            system_prefix: config.system_prefix,
            confidence_gate: config.confidence_gate,
            kill_switch,
            telemetry: Mutex::new(DecisionTelemetry {
                last_prefix_sha256: initial_sha,
                last_latency: None,
                request_count: 0,
            }),
        })
    }

    pub fn with_clef_stub(config: DecisionEngineConfig, kill_switch: KillSwitchLatch) -> Self {
        let initial_sha = config.system_prefix.sha256();
        Self {
            backend: Box::new(ClefSystemOneStub),
            supervisor: None,
            system_prefix: config.system_prefix,
            confidence_gate: config.confidence_gate,
            kill_switch,
            telemetry: Mutex::new(DecisionTelemetry {
                last_prefix_sha256: initial_sha,
                last_latency: None,
                request_count: 0,
            }),
        }
    }

    pub async fn decide(
        &self,
        transcript: &ScrubbedText,
        roster: &FleetRoster,
    ) -> Result<DecisionOutcome, DecisionRuntimeError> {
        if self.kill_switch.is_halted() {
            return Ok(DecisionOutcome::Abstain { top1_logprob: None });
        }

        let resolved = resolve_spoken_node(transcript, roster);
        let target = resolved.resolved_targets.first().cloned();
        let user_message = format_user_message(&resolved.canonical_text, roster);

        let started = Instant::now();
        let candidates = self
            .backend
            .classify(&self.system_prefix, &user_message)
            .await?;
        let elapsed = started.elapsed();

        if let Ok(mut guard) = self.telemetry.lock() {
            guard.last_prefix_sha256 = self.system_prefix.sha256();
            guard.last_latency = Some(elapsed);
            guard.request_count = guard.request_count.saturating_add(1);
        }

        Ok(self.confidence_gate.evaluate(&candidates, target))
    }

    pub fn telemetry(&self) -> DecisionTelemetry {
        match self.telemetry.lock() {
            Ok(guard) => *guard,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    pub fn supervisor_pid(&self) -> Option<u32> {
        self.supervisor.as_ref().map(LlamaServerSupervisor::pid)
    }

    pub fn endpoint_url(&self) -> Option<&str> {
        self.backend.endpoint_url()
    }

    pub fn system_prefix(&self) -> &CompiledSystemPrefix {
        &self.system_prefix
    }
}
