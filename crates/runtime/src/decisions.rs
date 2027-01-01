use crate::secrets::{attach_bearer_auth, EndpointAuth, SecretVault};
use autarky_core::decisions::{
    plan_utterance, resolve_spoken_node, select_sheet_focus, ClauseDecision, CompiledSystemPrefix,
    ConfidenceGate, DecisionOutcome, DecisionSource, FleetDecisionBatch, FleetIntent, RawLogprob,
    TokenLogprob,
};
use autarky_core::fleet::{FleetRoster, KillSwitchLatch, SpokeId};
use autarky_core::screen::{
    build_screen_triage_request, parse_screen_triage_response, ScreenError, ScreenTriageView,
    SystemOneAnswer, SystemOneQuestion, SystemOneRequest, SystemOneResponse,
};
use autarky_core::secrecy::{RedactedFrame, ScrubbedText, SealedSecret, SecretRedactor};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use futures_util::future::join_all;
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::future::Future;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;
use zeroize::Zeroizing;

const MODEL_RELATIVE_PATH: &str = ".cache/autarky-one/models/llm/Qwen3-1.7B-Q4_K_M.gguf";
const CLEF_MODEL_RELATIVE_PATH: &str = ".cache/autarky-one/models/clef/Clef-Flash-Q4_K_M.gguf";
const CLEF_MMPROJ_RELATIVE_PATH: &str = ".cache/autarky-one/models/clef/mmproj-Clef-Flash-Q8_0.gguf";
const HEX_CHARS: [char; 16] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f',
];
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

pub fn resolve_clef_model_paths() -> Option<(PathBuf, PathBuf)> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    let model = std::env::var_os("AUTARKY_CLEF_MODEL")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(CLEF_MODEL_RELATIVE_PATH)))?;
    let mmproj = std::env::var_os("AUTARKY_CLEF_MMPROJ")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(CLEF_MMPROJ_RELATIVE_PATH)))?;
    if model.is_file() && mmproj.is_file() {
        Some((model, mmproj))
    } else {
        None
    }
}

fn generate_ephemeral_api_key() -> Zeroizing<String> {
    let mut raw = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(&mut *raw);
    let mut out = Zeroizing::new(String::with_capacity(64));
    for byte in raw.iter() {
        out.push(HEX_CHARS[(byte >> 4) as usize]);
        out.push(HEX_CHARS[(byte & 0x0f) as usize]);
    }
    out
}

#[derive(Debug, Error)]
pub enum DecisionRuntimeError {
    #[error("llama-server binary not found")]
    BinaryNotFound,
    #[error("model file not found at {0}")]
    ModelNotFound(PathBuf),
    #[error("mmproj file not found at {0}")]
    MmprojNotFound(PathBuf),
    #[error("llama-server at {0} does not advertise LLAMA_API_KEY env auth support")]
    ApiKeyEnvUnsupported(PathBuf),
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
    #[error("decision runtime halted by kill switch")]
    Halted,
    #[error("endpoint auth resolution failed: {0}")]
    BackendAuth(String),
    #[error("unauthenticated startup probe expected HTTP 401, got {status}")]
    AuthProbeFailed { status: u16 },
    #[error("screen triage contract error: {0}")]
    ScreenContract(#[from] ScreenError),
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

pub struct LlamaServerSupervisor {
    child: Option<Child>,
    pid: u32,
    port: u16,
    base_url: String,
    api_key: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for LlamaServerSupervisor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlamaServerSupervisor")
            .field("pid", &self.pid)
            .field("port", &self.port)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .finish_non_exhaustive()
    }
}

async fn ensure_llama_supports_api_key_env(binary: &Path) -> Result<(), DecisionRuntimeError> {
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new(binary)
            .arg("--help")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| DecisionRuntimeError::ApiKeyEnvUnsupported(binary.to_path_buf()))?
    .map_err(|_| DecisionRuntimeError::ApiKeyEnvUnsupported(binary.to_path_buf()))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stdout.contains("LLAMA_API_KEY") || stderr.contains("LLAMA_API_KEY") {
        Ok(())
    } else {
        Err(DecisionRuntimeError::ApiKeyEnvUnsupported(
            binary.to_path_buf(),
        ))
    }
}

fn build_qwen_command(binary: &Path, model_path: &Path, port: u16, api_key: &str) -> Command {
    let mut cmd = Command::new(binary);
    cmd.arg("-m")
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
            "4",
            "-c",
            "2048",
            "--log-disable",
        ])
        .env("LLAMA_API_KEY", api_key)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn build_clef_command(
    binary: &Path,
    model_path: &Path,
    mmproj_path: &Path,
    port: u16,
    api_key: &str,
) -> Command {
    let mut cmd = Command::new(binary);
    cmd.arg("-m")
        .arg(model_path)
        .arg("--mmproj")
        .arg(mmproj_path)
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
            "4096",
            "-b",
            "2048",
            "-ub",
            "2048",
            "--image-max-tokens",
            "512",
            "--log-disable",
        ])
        .env("LLAMA_API_KEY", api_key)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn build_vlm_command(
    binary: &Path,
    model_path: &Path,
    mmproj_path: &Path,
    port: u16,
    api_key: &str,
) -> Command {
    let mut cmd = Command::new(binary);
    cmd.arg("-m")
        .arg(model_path)
        .arg("--mmproj")
        .arg(mmproj_path)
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
            "1",
            "-c",
            "8192",
            "-b",
            "2048",
            "-ub",
            "2048",
            "--image-max-tokens",
            "1024",
            "--jinja",
            "--log-disable",
        ])
        .env("LLAMA_API_KEY", api_key)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

pub async fn probe_unauthenticated_401(
    base_url: &str,
    timeout: Duration,
) -> Result<(), DecisionRuntimeError> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(DecisionRuntimeError::ClientInit)?;
    let url = format!("{}/v1/models", base_url.trim_end_matches('/'));
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(DecisionRuntimeError::RequestFailed)?;
    let status = resp.status().as_u16();
    if status != 401 {
        return Err(DecisionRuntimeError::AuthProbeFailed { status });
    }
    Ok(())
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
        ensure_llama_supports_api_key_env(&binary).await?;
        let port = find_free_loopback_port()?;
        let base_url = format!("http://127.0.0.1:{port}");
        let api_key = generate_ephemeral_api_key();

        let child = build_qwen_command(&binary, model_path, port, api_key.as_str())
            .spawn()
            .map_err(DecisionRuntimeError::SpawnFailed)?;

        let pid = child.id();
        let mut supervisor = Self {
            child: Some(child),
            pid,
            port,
            base_url,
            api_key: Some(api_key),
        };
        supervisor.wait_until_healthy(startup_timeout).await?;
        Ok(supervisor)
    }

    pub async fn spawn_clef(
        llama_server_bin: Option<&Path>,
        model_path: &Path,
        mmproj_path: &Path,
        startup_timeout: Duration,
    ) -> Result<Self, DecisionRuntimeError> {
        let binary = locate_llama_server(llama_server_bin)
            .ok_or(DecisionRuntimeError::BinaryNotFound)?;
        if !model_path.is_file() {
            return Err(DecisionRuntimeError::ModelNotFound(model_path.to_path_buf()));
        }
        if !mmproj_path.is_file() {
            return Err(DecisionRuntimeError::MmprojNotFound(mmproj_path.to_path_buf()));
        }
        ensure_llama_supports_api_key_env(&binary).await?;
        let port = find_free_loopback_port()?;
        let base_url = format!("http://127.0.0.1:{port}");
        let api_key = generate_ephemeral_api_key();

        let child = build_clef_command(&binary, model_path, mmproj_path, port, api_key.as_str())
            .spawn()
            .map_err(DecisionRuntimeError::SpawnFailed)?;

        let pid = child.id();
        let mut supervisor = Self {
            child: Some(child),
            pid,
            port,
            base_url,
            api_key: Some(api_key),
        };
        supervisor.wait_until_healthy(startup_timeout).await?;
        Ok(supervisor)
    }

    pub async fn spawn_vlm(
        llama_server_bin: Option<&Path>,
        model_path: &Path,
        mmproj_path: &Path,
        startup_timeout: Duration,
    ) -> Result<Self, DecisionRuntimeError> {
        let binary = locate_llama_server(llama_server_bin)
            .ok_or(DecisionRuntimeError::BinaryNotFound)?;
        if !model_path.is_file() {
            return Err(DecisionRuntimeError::ModelNotFound(model_path.to_path_buf()));
        }
        if !mmproj_path.is_file() {
            return Err(DecisionRuntimeError::MmprojNotFound(mmproj_path.to_path_buf()));
        }
        ensure_llama_supports_api_key_env(&binary).await?;
        let port = find_free_loopback_port()?;
        let base_url = format!("http://127.0.0.1:{port}");
        let api_key = generate_ephemeral_api_key();

        let child = build_vlm_command(&binary, model_path, mmproj_path, port, api_key.as_str())
            .spawn()
            .map_err(DecisionRuntimeError::SpawnFailed)?;

        let pid = child.id();
        let mut supervisor = Self {
            child: Some(child),
            pid,
            port,
            base_url,
            api_key: Some(api_key),
        };
        supervisor.wait_until_healthy(startup_timeout).await?;
        probe_unauthenticated_401(&supervisor.base_url, Duration::from_secs(5)).await?;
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
            let mut req = client.get(&health_url);
            if let Some(key) = self.api_key.as_deref() {
                req = req.bearer_auth(key.as_str());
            }
            if let Ok(resp) = req.send().await {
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

    pub fn api_key(&self) -> Option<&str> {
        self.api_key.as_deref().map(String::as_str)
    }

    pub fn sealed_api_key(&self) -> Option<Arc<SealedSecret>> {
        self.api_key
            .as_ref()
            .map(|k| Arc::new(SealedSecret::new(k.as_str().to_owned())))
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
    auth: EndpointAuth,
    vault: Option<Arc<SecretVault>>,
}

impl LlamaChatBackend {
    fn new(
        base_url: impl Into<String>,
        auth: EndpointAuth,
        vault: Option<Arc<SecretVault>>,
        timeout: Duration,
    ) -> Result<Self, DecisionRuntimeError> {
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
            auth,
            vault,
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

            let mut http_req = self.client.post(&self.completions_url).json(&payload);
            if let Some(secret) = self
                .auth
                .resolve_bearer_secret(self.vault.as_deref())
                .await
                .map_err(|e| DecisionRuntimeError::BackendAuth(e.to_string()))?
            {
                http_req = attach_bearer_auth(http_req, &secret);
            }
            let response = http_req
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

pub struct ClefSystemOneClient {
    client: reqwest::Client,
    base_url: String,
    systemone_url: String,
    auth: EndpointAuth,
    vault: Option<Arc<SecretVault>>,
    supervisor: Option<LlamaServerSupervisor>,
    kill_switch: KillSwitchLatch,
}

impl ClefSystemOneClient {
    pub async fn start_with_llama(
        model_path: &Path,
        mmproj_path: &Path,
        startup_timeout: Duration,
        request_timeout: Duration,
        kill_switch: KillSwitchLatch,
    ) -> Result<Self, DecisionRuntimeError> {
        let supervisor =
            LlamaServerSupervisor::spawn_clef(None, model_path, mmproj_path, startup_timeout)
                .await?;
        let base_url = supervisor.base_url().to_string();
        let auth = match supervisor.sealed_api_key() {
            Some(secret) => EndpointAuth::ManagedEphemeral(secret),
            None => EndpointAuth::None,
        };
        let systemone_url = format!("{base_url}/v1/systemone");
        let client = reqwest::Client::builder()
            .timeout(request_timeout)
            .build()
            .map_err(DecisionRuntimeError::ClientInit)?;
        Ok(Self {
            client,
            base_url,
            systemone_url,
            auth,
            vault: None,
            supervisor: Some(supervisor),
            kill_switch,
        })
    }

    pub fn with_endpoint(
        base_url: impl Into<String>,
        api_key: Option<String>,
        request_timeout: Duration,
        kill_switch: KillSwitchLatch,
    ) -> Result<Self, DecisionRuntimeError> {
        Self::with_endpoint_auth(
            base_url,
            EndpointAuth::from_optional_ephemeral(api_key),
            None,
            request_timeout,
            kill_switch,
        )
    }

    pub fn with_endpoint_auth(
        base_url: impl Into<String>,
        auth: EndpointAuth,
        vault: Option<Arc<SecretVault>>,
        request_timeout: Duration,
        kill_switch: KillSwitchLatch,
    ) -> Result<Self, DecisionRuntimeError> {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let systemone_url = format!("{base_url}/v1/systemone");
        let client = reqwest::Client::builder()
            .timeout(request_timeout)
            .build()
            .map_err(DecisionRuntimeError::ClientInit)?;
        Ok(Self {
            client,
            base_url,
            systemone_url,
            auth,
            vault,
            supervisor: None,
            kill_switch,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn supervisor_pid(&self) -> Option<u32> {
        self.supervisor.as_ref().map(LlamaServerSupervisor::pid)
    }

    pub async fn evaluate(
        &self,
        request: &SystemOneRequest,
    ) -> Result<SystemOneResponse, DecisionRuntimeError> {
        if self.kill_switch.is_halted() {
            return Err(DecisionRuntimeError::Halted);
        }
        request.validate()?;

        let mut http_req = self.client.post(&self.systemone_url).json(request);
        if let Some(secret) = self
            .auth
            .resolve_bearer_secret(self.vault.as_deref())
            .await
            .map_err(|e| DecisionRuntimeError::BackendAuth(e.to_string()))?
        {
            http_req = attach_bearer_auth(http_req, &secret);
        }

        let response = http_req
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

        let parsed: SystemOneResponse = response
            .json()
            .await
            .map_err(|err| DecisionRuntimeError::InvalidResponse(err.to_string()))?;

        if self.kill_switch.is_halted() {
            return Err(DecisionRuntimeError::Halted);
        }

        Ok(parsed)
    }

    pub async fn triage_screen_for_app(
        &self,
        state_summary: &str,
        app_name: &str,
        frame: &RedactedFrame,
        captured_at_ms: u64,
        redactor: &SecretRedactor,
    ) -> Result<ScreenTriageView, DecisionRuntimeError> {
        let encoded = BASE64_STANDARD.encode(frame.bytes());
        let data_url = format!("data:image/jpeg;base64,{encoded}");
        let request = build_screen_triage_request(state_summary, &data_url)?;
        let started = Instant::now();
        let response = self.evaluate(&request).await?;
        let elapsed_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
        Ok(parse_screen_triage_response(
            &response,
            app_name,
            captured_at_ms,
            elapsed_ms,
            redactor,
        )?)
    }
}

pub struct ClefSystemOneBackend {
    client: ClefSystemOneClient,
}

impl ClefSystemOneBackend {
    pub fn new(client: ClefSystemOneClient) -> Self {
        Self { client }
    }

    pub fn client(&self) -> &ClefSystemOneClient {
        &self.client
    }
}

fn build_fleet_intent_systemone_request(
    prefix: &CompiledSystemPrefix,
    user_message: &str,
) -> Result<SystemOneRequest, ScreenError> {
    let mut criteria = BTreeMap::new();
    criteria.insert("T".to_string(), "Check or run tests on a node.".to_string());
    criteria.insert("L".to_string(), "Inspect or check logs on a node.".to_string());
    criteria.insert("F".to_string(), "Focus a node screen.".to_string());
    criteria.insert("G".to_string(), "Sync git on a node.".to_string());
    criteria.insert("S".to_string(), "Status summary.".to_string());
    criteria.insert("H".to_string(), "Halt or stop everything.".to_string());
    criteria.insert("A".to_string(), "Screen triage.".to_string());

    let mut questions = BTreeMap::new();
    questions.insert(
        "intent".to_string(),
        SystemOneQuestion::Choice {
            instructions: "Select the single fleet intent letter matching the command.".to_string(),
            criteria,
        },
    );

    let request = SystemOneRequest {
        state: format!("{}\n\n{user_message}", prefix.as_str()),
        images: Vec::new(),
        questions,
    };
    request.validate()?;
    Ok(request)
}

impl DecisionBackend for ClefSystemOneBackend {
    fn endpoint_url(&self) -> Option<&str> {
        Some(self.client.base_url())
    }

    fn classify<'a>(
        &'a self,
        prefix: &'a CompiledSystemPrefix,
        user_message: &'a str,
    ) -> BackendFuture<'a, Result<Vec<TokenLogprob>, DecisionRuntimeError>> {
        Box::pin(async move {
            let request = build_fleet_intent_systemone_request(prefix, user_message)?;
            let response = self.client.evaluate(&request).await?;
            let Some(SystemOneAnswer::Choice { probabilities, .. }) = response.answers.get("intent")
            else {
                return Err(DecisionRuntimeError::InvalidResponse(
                    "missing choice answer for intent".to_string(),
                ));
            };
            let mut out = Vec::with_capacity(probabilities.len());
            for (token, prob) in probabilities {
                let lp = (prob.clamp(1e-12, 1.0)).ln() as f32;
                if let Ok(logprob) = RawLogprob::try_new(lp) {
                    out.push(TokenLogprob {
                        token: token.clone(),
                        logprob,
                    });
                }
            }
            Ok(out)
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
        let auth = match supervisor.sealed_api_key() {
            Some(secret) => EndpointAuth::ManagedEphemeral(secret),
            None => EndpointAuth::None,
        };
        let backend = LlamaChatBackend::new(base_url, auth, None, config.request_timeout)?;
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
        Self::with_endpoint_auth(base_url, EndpointAuth::None, None, config, kill_switch)
    }

    pub fn with_endpoint_auth(
        base_url: impl Into<String>,
        auth: EndpointAuth,
        vault: Option<Arc<SecretVault>>,
        config: DecisionEngineConfig,
        kill_switch: KillSwitchLatch,
    ) -> Result<Self, DecisionRuntimeError> {
        let backend = LlamaChatBackend::new(base_url, auth, vault, config.request_timeout)?;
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

    pub fn with_clef_endpoint(
        base_url: impl Into<String>,
        api_key: Option<String>,
        config: DecisionEngineConfig,
        kill_switch: KillSwitchLatch,
    ) -> Result<Self, DecisionRuntimeError> {
        Self::with_clef_endpoint_auth(
            base_url,
            EndpointAuth::from_optional_ephemeral(api_key),
            None,
            config,
            kill_switch,
        )
    }

    pub fn with_clef_endpoint_auth(
        base_url: impl Into<String>,
        auth: EndpointAuth,
        vault: Option<Arc<SecretVault>>,
        config: DecisionEngineConfig,
        kill_switch: KillSwitchLatch,
    ) -> Result<Self, DecisionRuntimeError> {
        let client = ClefSystemOneClient::with_endpoint_auth(
            base_url,
            auth,
            vault,
            config.request_timeout,
            kill_switch.clone(),
        )?;
        let initial_sha = config.system_prefix.sha256();
        Ok(Self {
            backend: Box::new(ClefSystemOneBackend::new(client)),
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

    pub async fn decide_batch(
        &self,
        transcript: &ScrubbedText,
        roster: &FleetRoster,
        pinned_target: Option<&SpokeId>,
    ) -> Result<FleetDecisionBatch, DecisionRuntimeError> {
        if self.kill_switch.is_halted() {
            return Ok(FleetDecisionBatch {
                source: DecisionSource::LogprobModel,
                canonical_text: String::new(),
                all_targets: Vec::new(),
                focus_sheet: None,
                clauses: Vec::new(),
            });
        }

        let plan = plan_utterance(transcript, roster, pinned_target);
        if plan.clauses.is_empty() {
            return Ok(FleetDecisionBatch {
                source: DecisionSource::LogprobModel,
                canonical_text: plan.canonical_text,
                all_targets: plan.all_targets,
                focus_sheet: None,
                clauses: Vec::new(),
            });
        }

        let started = Instant::now();
        let raw_results = if plan.clauses.len() == 1 {
            let user_message = format_user_message(&plan.clauses[0].canonical_text, roster);
            vec![
                self.backend
                    .classify(&self.system_prefix, &user_message)
                    .await,
            ]
        } else {
            let messages: Vec<String> = plan
                .clauses
                .iter()
                .map(|clause| format_user_message(&clause.canonical_text, roster))
                .collect();
            let futures = messages
                .iter()
                .map(|msg| self.backend.classify(&self.system_prefix, msg));
            join_all(futures).await
        };
        let elapsed = started.elapsed();

        let mut clauses = Vec::with_capacity(plan.clauses.len());
        for (clause, result) in plan.clauses.iter().zip(raw_results) {
            let candidates = result?;
            let mut targets = Vec::with_capacity(clause.targets.len());
            for mention in &clause.targets {
                if !targets.contains(&mention.spoke_id) {
                    targets.push(mention.spoke_id.clone());
                }
            }
            let decision = match self.confidence_gate.evaluate(&candidates, None) {
                DecisionOutcome::Execute {
                    intent,
                    top1_logprob,
                    margin_nats,
                    ..
                } => ClauseDecision::Execute {
                    intent,
                    targets,
                    clause_text: clause.canonical_text.clone(),
                    top1_logprob: Some(top1_logprob),
                    margin_nats: Some(margin_nats),
                },
                DecisionOutcome::Clarify {
                    candidates,
                    top1_logprob,
                    margin_nats,
                } => ClauseDecision::Clarify {
                    candidates,
                    targets,
                    clause_text: clause.canonical_text.clone(),
                    top1_logprob: Some(top1_logprob),
                    margin_nats: Some(margin_nats),
                },
                DecisionOutcome::Abstain { top1_logprob } => ClauseDecision::Abstain {
                    targets,
                    clause_text: clause.canonical_text.clone(),
                    top1_logprob,
                },
            };
            clauses.push(decision);
        }

        if let Ok(mut guard) = self.telemetry.lock() {
            guard.last_prefix_sha256 = self.system_prefix.sha256();
            guard.last_latency = Some(elapsed);
            guard.request_count = guard
                .request_count
                .saturating_add(u64::try_from(clauses.len()).unwrap_or(u64::MAX));
        }

        if let Some(halt) = clauses.iter().find_map(|clause| match clause {
            ClauseDecision::Execute {
                intent: FleetIntent::HaltAutomation,
                top1_logprob,
                margin_nats,
                ..
            } => Some((*top1_logprob, *margin_nats)),
            _ => None,
        }) {
            return Ok(FleetDecisionBatch {
                source: DecisionSource::LogprobModel,
                canonical_text: plan.canonical_text.clone(),
                all_targets: Vec::new(),
                focus_sheet: None,
                clauses: vec![ClauseDecision::Execute {
                    intent: FleetIntent::HaltAutomation,
                    targets: Vec::new(),
                    clause_text: plan.canonical_text,
                    top1_logprob: halt.0,
                    margin_nats: halt.1,
                }],
            });
        }

        let focus_sheet = select_sheet_focus(&clauses);
        Ok(FleetDecisionBatch {
            source: DecisionSource::LogprobModel,
            canonical_text: plan.canonical_text,
            all_targets: plan.all_targets,
            focus_sheet,
            clauses,
        })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn llama_supervisor_debug_redacts_api_key() {
        let key = generate_ephemeral_api_key();
        assert_eq!(key.len(), 64);
        assert!(key.bytes().all(|b| b.is_ascii_hexdigit()));

        let with_key = LlamaServerSupervisor {
            child: None,
            pid: 4242,
            port: 8080,
            base_url: "http://127.0.0.1:8080".to_string(),
            api_key: Some(Zeroizing::new(key.to_string())),
        };
        let formatted = format!("{with_key:?}");
        assert!(!formatted.contains(key.as_str()));
        assert!(formatted.contains("[REDACTED]"));

        let without_key = LlamaServerSupervisor {
            child: None,
            pid: 4243,
            port: 8081,
            base_url: "http://127.0.0.1:8081".to_string(),
            api_key: None,
        };
        let formatted_none = format!("{without_key:?}");
        assert!(formatted_none.contains("None"));
        assert!(!formatted_none.contains("[REDACTED]"));
    }

    #[test]
    fn llama_supervisor_commands_use_env_api_key_and_qwen_np_4() {
        let key = generate_ephemeral_api_key();
        let qwen_cmd = build_qwen_command(
            Path::new("/opt/homebrew/bin/llama-server"),
            Path::new("/tmp/qwen.gguf"),
            18080,
            key.as_str(),
        );
        let qwen_args: Vec<String> = qwen_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(!qwen_args.iter().any(|a| a == "--api-key"));
        assert!(!qwen_args.iter().any(|a| a.contains(key.as_str())));
        let np_idx = qwen_args
            .iter()
            .position(|a| a == "-np")
            .expect("qwen -np flag");
        assert_eq!(qwen_args.get(np_idx + 1).map(String::as_str), Some("4"));
        let qwen_env = qwen_cmd
            .get_envs()
            .find(|(k, _)| *k == "LLAMA_API_KEY")
            .and_then(|(_, v)| v)
            .map(|v| v.to_string_lossy().into_owned());
        assert_eq!(qwen_env.as_deref(), Some(key.as_str()));

        let clef_cmd = build_clef_command(
            Path::new("/opt/homebrew/bin/llama-server"),
            Path::new("/tmp/clef.gguf"),
            Path::new("/tmp/mmproj.gguf"),
            18081,
            key.as_str(),
        );
        let clef_args: Vec<String> = clef_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(!clef_args.iter().any(|a| a == "--api-key"));
        assert!(!clef_args.iter().any(|a| a.contains(key.as_str())));
        let clef_env = clef_cmd
            .get_envs()
            .find(|(k, _)| *k == "LLAMA_API_KEY")
            .and_then(|(_, v)| v)
            .map(|v| v.to_string_lossy().into_owned());
        assert_eq!(clef_env.as_deref(), Some(key.as_str()));

        let vlm_cmd = build_vlm_command(
            Path::new("/opt/homebrew/bin/llama-server"),
            Path::new("/tmp/vlm.gguf"),
            Path::new("/tmp/vlm-mmproj.gguf"),
            18082,
            key.as_str(),
        );
        let vlm_args: Vec<String> = vlm_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(!vlm_args.iter().any(|a| a == "--api-key"));
        assert!(!vlm_args.iter().any(|a| a.contains(key.as_str())));
        for required in [
            ["--host", "127.0.0.1"],
            ["-ngl", "99"],
            ["-fa", "on"],
            ["-np", "1"],
            ["-c", "8192"],
            ["-b", "2048"],
            ["-ub", "2048"],
            ["--image-max-tokens", "1024"],
        ] {
            let idx = vlm_args
                .iter()
                .position(|a| a == required[0])
                .unwrap_or_else(|| panic!("missing flag {}", required[0]));
            assert_eq!(vlm_args.get(idx + 1).map(String::as_str), Some(required[1]));
        }
        assert!(vlm_args.iter().any(|a| a == "--jinja"));
        assert!(vlm_args.iter().any(|a| a == "--log-disable"));
        let vlm_env = vlm_cmd
            .get_envs()
            .find(|(k, _)| *k == "LLAMA_API_KEY")
            .and_then(|(_, v)| v)
            .map(|v| v.to_string_lossy().into_owned());
        assert_eq!(vlm_env.as_deref(), Some(key.as_str()));
    }

    #[tokio::test]
    async fn ensure_llama_supports_api_key_env_fails_closed_when_absent() {
        let err = ensure_llama_supports_api_key_env(Path::new("/usr/bin/true"))
            .await
            .expect_err("binary without LLAMA_API_KEY help must fail closed");
        assert!(matches!(err, DecisionRuntimeError::ApiKeyEnvUnsupported(_)));
    }
}
