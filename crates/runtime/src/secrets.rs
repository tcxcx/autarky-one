use autarky_core::fleet::SpokeId;
use autarky_core::secrecy::{OpSecretRef, RedactorRegistration, ScrubbedText, SealedSecret, SecretRedactor};
use autarky_core::ui::{SecretBindingHealthView, SecretPlaneStatus};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tokio::process::Command;
use tokio::time::timeout;
use x25519_dalek::{EphemeralSecret, PublicKey, StaticSecret};
use zeroize::Zeroizing;

pub const KEYRING_SERVICE: &str = "autarky-one";
pub const MAX_LEASE_TTL_SECS: u64 = 15 * 60;
const LEASE_KDF_DOMAIN: &[u8] = b"autarky-one/mcu-lease-kdf/v1";
const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_OP_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Error)]
pub enum SecretsError {
    #[error("reserved vault {0:?} is not allowed for service account operations")]
    ReservedVaultRejected(String),
    #[error("keychain operation failed: {0}")]
    Keychain(String),
    #[error("1Password bootstrap CLI step failed: {0}")]
    BootstrapCliFailed(String),
    #[error("1Password SDK error: {0}")]
    Sdk(String),
    #[error("backend returned {got} secrets for {expected} references")]
    ResolutionCountMismatch { expected: usize, got: usize },
    #[error("invalid environment binding key {0:?}")]
    InvalidBinding(String),
    #[error("command execution failed: {0}")]
    CommandSpawn(String),
    #[error("command timed out after {0:?}")]
    CommandTimeout(Duration),
    #[error("lease ttl {requested_secs}s exceeds maximum {max_secs}s")]
    TtlExceeded { requested_secs: u64, max_secs: u64 },
    #[error("lease ttl must be non-zero")]
    ZeroTtl,
    #[error("lease expired at {expired_at_ms}ms (now {now_ms}ms)")]
    LeaseExpired { expired_at_ms: u64, now_ms: u64 },
    #[error("lease target mismatch")]
    LeaseTargetMismatch,
    #[error("lease decryption failed")]
    LeaseDecryptionFailed,
    #[error("recipient X25519 public key is non-contributory")]
    WeakRecipientKey,
    #[error("decrypted lease payload is not valid UTF-8")]
    InvalidLeaseUtf8,
    #[error("secret vault is required to resolve 1Password endpoint auth")]
    MissingVaultForOpRef,
    #[error("endpoint auth environment variable {0:?} is not set")]
    EnvVarMissing(String),
    #[error("endpoint auth environment variable {0:?} is empty")]
    EnvVarEmpty(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshAgentStatus {
    pub available: bool,
    pub socket_path: Option<String>,
    pub platform: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootstrapOutcome {
    AlreadyConfigured { vault_name: String },
    Created { vault_name: String, service_account_name: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvBinding {
    env_key: String,
    secret_ref: OpSecretRef,
}

impl EnvBinding {
    pub fn new(env_key: impl Into<String>, secret_ref: OpSecretRef) -> Result<Self, SecretsError> {
        let key = env_key.into();
        if !is_valid_env_key(&key) {
            return Err(SecretsError::InvalidBinding(key));
        }
        Ok(Self {
            env_key: key,
            secret_ref,
        })
    }

    pub fn key(&self) -> &str {
        &self.env_key
    }

    pub fn secret_ref(&self) -> &OpSecretRef {
        &self.secret_ref
    }
}

#[derive(Clone, Debug)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env_clear: bool,
    pub cwd: Option<PathBuf>,
    pub timeout: Duration,
}

impl CommandSpec {
    pub fn new(program: impl Into<String>, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            env_clear: false,
            cwd: None,
            timeout: DEFAULT_COMMAND_TIMEOUT,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrubbedCommandOutput {
    pub status_code: Option<i32>,
    pub success: bool,
    pub stdout: ScrubbedText,
    pub stderr: ScrubbedText,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaseTtl(Duration);

impl LeaseTtl {
    pub fn try_new(duration: Duration) -> Result<Self, SecretsError> {
        if duration.is_zero() {
            return Err(SecretsError::ZeroTtl);
        }
        if duration.as_secs() > MAX_LEASE_TTL_SECS
            || (duration.as_secs() == MAX_LEASE_TTL_SECS && duration.subsec_nanos() > 0)
        {
            return Err(SecretsError::TtlExceeded {
                requested_secs: duration.as_secs(),
                max_secs: MAX_LEASE_TTL_SECS,
            });
        }
        Ok(Self(duration))
    }

    pub fn as_duration(self) -> Duration {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseTargetKind {
    Microcontroller,
    Bootstrap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeaseTarget {
    Microcontroller {
        bridge_spoke: SpokeId,
        device_id: String,
        x25519_pubkey: [u8; 32],
    },
    Bootstrap {
        pair_id: String,
        x25519_pubkey: [u8; 32],
    },
}

impl LeaseTarget {
    pub fn kind(&self) -> LeaseTargetKind {
        match self {
            Self::Microcontroller { .. } => LeaseTargetKind::Microcontroller,
            Self::Bootstrap { .. } => LeaseTargetKind::Bootstrap,
        }
    }

    pub fn target_id(&self) -> String {
        match self {
            Self::Microcontroller {
                bridge_spoke,
                device_id,
                ..
            } => format!("{}/{device_id}", bridge_spoke.as_str()),
            Self::Bootstrap { pair_id, .. } => pair_id.clone(),
        }
    }

    pub fn x25519_pubkey(&self) -> [u8; 32] {
        match self {
            Self::Microcontroller { x25519_pubkey, .. }
            | Self::Bootstrap { x25519_pubkey, .. } => *x25519_pubkey,
        }
    }

    pub fn kind_label(&self) -> &'static str {
        match self.kind() {
            LeaseTargetKind::Microcontroller => "mcu",
            LeaseTargetKind::Bootstrap => "bootstrap",
        }
    }

    fn aad(&self, minted_at_ms: u64, expires_at_ms: u64) -> String {
        format!(
            "autarky-lease-v1:{}:{}:{minted_at_ms}:{expires_at_ms}",
            self.kind_label(),
            self.target_id()
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedEphemeralLease {
    pub ephemeral_pubkey: [u8; 32],
    pub nonce: [u8; 12],
    pub ciphertext: Vec<u8>,
    pub target_kind: LeaseTargetKind,
    pub target_id: String,
    pub minted_at_ms: u64,
    pub expires_at_ms: u64,
}

impl EncryptedEphemeralLease {
    pub fn is_expired_at(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_at_ms
    }

    pub fn has_valid_window(&self) -> bool {
        self.expires_at_ms > self.minted_at_ms
            && self.expires_at_ms - self.minted_at_ms <= MAX_LEASE_TTL_SECS * 1000
    }
}

pub type ResolveFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<SealedSecret>, SecretsError>> + Send + 'a>>;

pub type HealthCheckFuture<'a> =
    Pin<Box<dyn Future<Output = Result<bool, SecretsError>> + Send + 'a>>;

pub trait SecretResolverBackend: Send + Sync {
    fn backend_label(&self) -> &'static str;
    fn resolve_all<'a>(&'a self, refs: &'a [OpSecretRef]) -> ResolveFuture<'a>;
    fn health_check(&self) -> HealthCheckFuture<'_>;
}

pub struct OpCliSecretBackend {
    op_bin: PathBuf,
    service_account_token: Zeroizing<String>,
    redactor: SecretRedactor,
    timeout: Duration,
}

impl fmt::Debug for OpCliSecretBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED:OpCliSecretBackend]")
    }
}

impl OpCliSecretBackend {
    pub fn from_service_account_token(
        service_account_token: Zeroizing<String>,
        redactor: SecretRedactor,
    ) -> Self {
        Self {
            op_bin: PathBuf::from("op"),
            service_account_token,
            redactor,
            timeout: DEFAULT_OP_TIMEOUT,
        }
    }

    pub fn with_binary_and_timeout(
        mut self,
        op_bin: impl Into<PathBuf>,
        timeout: Duration,
    ) -> Self {
        self.op_bin = op_bin.into();
        self.timeout = timeout;
        self
    }

    fn build_command(&self) -> Command {
        let mut cmd = Command::new(&self.op_bin);
        cmd.env_clear();
        if !self.op_bin.is_absolute() {
            if let Some(path) = std::env::var_os("PATH") {
                cmd.env("PATH", path);
            }
        }
        cmd.env("OP_SERVICE_ACCOUNT_TOKEN", self.service_account_token.as_str())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        cmd
    }
}

impl SecretResolverBackend for OpCliSecretBackend {
    fn backend_label(&self) -> &'static str {
        "op-cli"
    }

    fn resolve_all<'a>(&'a self, refs: &'a [OpSecretRef]) -> ResolveFuture<'a> {
        Box::pin(async move {
            if refs.is_empty() {
                return Ok(Vec::new());
            }
            let token_sealed = SealedSecret::new(self.service_account_token.as_str().to_string());
            let _token_guard = self.redactor.register_secret(&token_sealed);

            let mut sealed = Vec::with_capacity(refs.len());
            for secret_ref in refs {
                let uri = secret_ref.canonical_uri();
                let mut cmd = self.build_command();
                cmd.args(["read", "--no-newline", &uri]);
                let output = timeout(self.timeout, cmd.output())
                    .await
                    .map_err(|_| SecretsError::CommandTimeout(self.timeout))?
                    .map_err(|err| {
                        let scrubbed = self.redactor.scrub(&err.to_string());
                        SecretsError::CommandSpawn(scrubbed.as_str().to_string())
                    })?;

                let mut stdout_bytes = Zeroizing::new(output.stdout);
                let stderr_bytes = Zeroizing::new(output.stderr);
                let stderr_raw =
                    Zeroizing::new(String::from_utf8_lossy(stderr_bytes.as_slice()).into_owned());
                if !output.status.success() {
                    let scrubbed = self.redactor.scrub(stderr_raw.as_str());
                    return Err(SecretsError::Sdk(format!(
                        "op read exited with {:?}: {}",
                        output.status.code(),
                        scrubbed.as_str()
                    )));
                }
                while matches!(stdout_bytes.last(), Some(b'\n' | b'\r')) {
                    stdout_bytes.pop();
                }
                let plaintext = std::str::from_utf8(stdout_bytes.as_slice())
                    .map_err(|_| SecretsError::Sdk("op read output was not valid UTF-8".to_string()))?
                    .to_owned();
                drop(stdout_bytes);
                sealed.push(SealedSecret::new(plaintext));
            }
            Ok(sealed)
        })
    }

    fn health_check(&self) -> HealthCheckFuture<'_> {
        Box::pin(async move {
            let mut cmd = self.build_command();
            cmd.args(["whoami", "--format", "json"]);
            let output = timeout(self.timeout, cmd.output())
                .await
                .map_err(|_| SecretsError::CommandTimeout(self.timeout))?
                .map_err(|err| {
                    let scrubbed = self.redactor.scrub(&err.to_string());
                    SecretsError::CommandSpawn(scrubbed.as_str().to_string())
                })?;
            Ok(output.status.success())
        })
    }
}

pub struct SecretVault {
    vault_name: String,
    redactor: SecretRedactor,
    backend: Arc<dyn SecretResolverBackend>,
    health: Arc<RwLock<BTreeMap<String, bool>>>,
}

impl fmt::Debug for SecretVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretVault")
            .field("vault_name", &self.vault_name)
            .field("backend", &self.backend.backend_label())
            .finish_non_exhaustive()
    }
}

impl SecretVault {
    pub fn open_from_keychain(
        vault_name: impl Into<String>,
        redactor: SecretRedactor,
    ) -> Result<Self, SecretsError> {
        let vault_name = vault_name.into();
        reject_reserved_vault(&vault_name)?;
        let entry = keyring::Entry::new(KEYRING_SERVICE, &vault_name)
            .map_err(|err| SecretsError::Keychain(err.to_string()))?;
        let token = Zeroizing::new(
            entry
                .get_password()
                .map_err(|err| SecretsError::Keychain(err.to_string()))?,
        );
        let backend = OpCliSecretBackend::from_service_account_token(token, redactor.clone());
        Ok(Self {
            vault_name,
            redactor,
            backend: Arc::new(backend),
            health: Arc::new(RwLock::new(BTreeMap::new())),
        })
    }

    pub async fn health_check(&self) -> Result<bool, SecretsError> {
        self.backend.health_check().await
    }

    pub fn open_with_backend(
        vault_name: impl Into<String>,
        redactor: SecretRedactor,
        backend: Arc<dyn SecretResolverBackend>,
    ) -> Result<Self, SecretsError> {
        let vault_name = vault_name.into();
        reject_reserved_vault(&vault_name)?;
        Ok(Self {
            vault_name,
            redactor,
            backend,
            health: Arc::new(RwLock::new(BTreeMap::new())),
        })
    }

    pub async fn bootstrap_dedicated_vault(
        vault_name: &str,
        service_account_name: &str,
    ) -> Result<BootstrapOutcome, SecretsError> {
        validate_vault_name(vault_name)?;
        if service_account_name.trim().is_empty()
            || service_account_name.starts_with('-')
            || service_account_name
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(SecretsError::BootstrapCliFailed(
                "invalid service account name".to_string(),
            ));
        }

        let entry = keyring::Entry::new(KEYRING_SERVICE, vault_name)
            .map_err(|err| SecretsError::Keychain(err.to_string()))?;
        if let Ok(existing) = entry.get_password() {
            let existing = Zeroizing::new(existing);
            if !existing.is_empty() {
                return Ok(BootstrapOutcome::AlreadyConfigured {
                    vault_name: vault_name.to_string(),
                });
            }
        }

        let get_status = timeout(
            DEFAULT_COMMAND_TIMEOUT,
            Command::new("op")
                .args(["vault", "get", vault_name])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .status(),
        )
        .await
        .map_err(|_| SecretsError::CommandTimeout(DEFAULT_COMMAND_TIMEOUT))?
        .map_err(|err| SecretsError::BootstrapCliFailed(err.to_string()))?;

        if !get_status.success() {
            let create_status = timeout(
                DEFAULT_COMMAND_TIMEOUT,
                Command::new("op")
                    .args(["vault", "create", vault_name])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .status(),
            )
            .await
            .map_err(|_| SecretsError::CommandTimeout(DEFAULT_COMMAND_TIMEOUT))?
            .map_err(|err| SecretsError::BootstrapCliFailed(err.to_string()))?;
            if !create_status.success() {
                return Err(SecretsError::BootstrapCliFailed(format!(
                    "op vault create exited with {:?}",
                    create_status.code()
                )));
            }
        }

        let vault_grant = format!("{vault_name}:read_items");
        let output = timeout(
            DEFAULT_COMMAND_TIMEOUT,
            Command::new("op")
                .args([
                    "service-account",
                    "create",
                    service_account_name,
                    "--vault",
                    &vault_grant,
                    "--raw",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| SecretsError::CommandTimeout(DEFAULT_COMMAND_TIMEOUT))?
        .map_err(|err| SecretsError::BootstrapCliFailed(err.to_string()))?;

        if !output.status.success() {
            return Err(SecretsError::BootstrapCliFailed(format!(
                "op service-account create exited with {:?}",
                output.status.code()
            )));
        }

        let mut raw_bytes = Zeroizing::new(output.stdout);
        while matches!(raw_bytes.last(), Some(b'\n' | b'\r')) {
            raw_bytes.pop();
        }
        let token_str = std::str::from_utf8(raw_bytes.as_slice())
            .map_err(|_| SecretsError::BootstrapCliFailed("token output not UTF-8".to_string()))?;
        if token_str.is_empty() {
            return Err(SecretsError::BootstrapCliFailed(
                "op service-account create produced empty token".to_string(),
            ));
        }

        let token = Zeroizing::new(token_str.to_string());
        entry
            .set_password(token.as_str())
            .map_err(|err| SecretsError::Keychain(err.to_string()))?;

        Ok(BootstrapOutcome::Created {
            vault_name: vault_name.to_string(),
            service_account_name: service_account_name.to_string(),
        })
    }

    pub fn probe_ssh_agent() -> SshAgentStatus {
        #[cfg(target_os = "macos")]
        {
            match std::env::var_os("HOME").map(|home| {
                PathBuf::from(home)
                    .join("Library/Group Containers/2BUA8C4S2C.com.1password/t/agent.sock")
            }) {
                Some(path) => Self::probe_ssh_agent_at(&path),
                None => SshAgentStatus {
                    available: false,
                    socket_path: None,
                    platform: std::env::consts::OS,
                },
            }
        }
        #[cfg(target_os = "linux")]
        {
            match std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".1password/agent.sock"))
            {
                Some(path) => Self::probe_ssh_agent_at(&path),
                None => SshAgentStatus {
                    available: false,
                    socket_path: None,
                    platform: std::env::consts::OS,
                },
            }
        }
        #[cfg(target_os = "windows")]
        {
            Self::probe_ssh_agent_at(Path::new(r"\\.\pipe\openssh-ssh-agent"))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            SshAgentStatus {
                available: false,
                socket_path: None,
                platform: std::env::consts::OS,
            }
        }
    }

    pub fn probe_ssh_agent_at(path: &Path) -> SshAgentStatus {
        #[cfg(unix)]
        let available = is_unix_socket(path);
        #[cfg(not(unix))]
        let available = path.exists();
        SshAgentStatus {
            available,
            socket_path: Some(path.to_string_lossy().into_owned()),
            platform: std::env::consts::OS,
        }
    }

    pub async fn resolve_bindings(
        &self,
        refs: &[OpSecretRef],
    ) -> Result<(Vec<SealedSecret>, Vec<RedactorRegistration>), SecretsError> {
        let resolved = match self.backend.resolve_all(refs).await {
            Ok(values) => values,
            Err(err) => {
                if let Ok(mut health) = self.health.write() {
                    for r in refs {
                        health.insert(r.canonical_uri(), false);
                    }
                }
                return Err(err);
            }
        };

        if resolved.len() != refs.len() {
            return Err(SecretsError::ResolutionCountMismatch {
                expected: refs.len(),
                got: resolved.len(),
            });
        }

        let mut registrations = Vec::with_capacity(resolved.len());
        if let Ok(mut health) = self.health.write() {
            for (r, secret) in refs.iter().zip(resolved.iter()) {
                health.insert(r.canonical_uri(), !secret.is_empty());
                registrations.push(self.redactor.register_secret(secret));
            }
        } else {
            for secret in &resolved {
                registrations.push(self.redactor.register_secret(secret));
            }
        }
        Ok((resolved, registrations))
    }

    pub async fn spawn_with_env(
        &self,
        bindings: &[EnvBinding],
        cmd: &CommandSpec,
    ) -> Result<ScrubbedCommandOutput, SecretsError> {
        let refs: Vec<OpSecretRef> = bindings.iter().map(|b| b.secret_ref().clone()).collect();
        let (secrets, registrations) = self.resolve_bindings(&refs).await?;

        let mut command = Command::new(&cmd.program);
        command.args(&cmd.args);
        if cmd.env_clear {
            command.env_clear();
        }
        if let Some(cwd) = &cmd.cwd {
            command.current_dir(cwd);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        for (binding, secret) in bindings.iter().zip(secrets.iter()) {
            with_plaintext(secret, |val| {
                command.env(binding.key(), val);
            });
        }

        let output = timeout(cmd.timeout, command.output())
            .await
            .map_err(|_| SecretsError::CommandTimeout(cmd.timeout))?
            .map_err(|err| SecretsError::CommandSpawn(err.to_string()))?;

        let stdout_bytes = Zeroizing::new(output.stdout);
        let stderr_bytes = Zeroizing::new(output.stderr);
        let stdout_raw = Zeroizing::new(String::from_utf8_lossy(&stdout_bytes).into_owned());
        let stderr_raw = Zeroizing::new(String::from_utf8_lossy(&stderr_bytes).into_owned());
        let stdout = self.redactor.scrub(stdout_raw.as_str());
        let stderr = self.redactor.scrub(stderr_raw.as_str());

        drop(stdout_raw);
        drop(stderr_raw);
        drop(secrets);
        drop(registrations);

        Ok(ScrubbedCommandOutput {
            status_code: output.status.code(),
            success: output.status.success(),
            stdout,
            stderr,
        })
    }

    pub async fn mint_mcu_lease(
        &self,
        target: &LeaseTarget,
        secret_ref: &OpSecretRef,
        ttl: LeaseTtl,
    ) -> Result<EncryptedEphemeralLease, SecretsError> {
        let now_ms = unix_time_ms();
        self.mint_mcu_lease_at(target, secret_ref, ttl, now_ms).await
    }

    pub async fn mint_mcu_lease_at(
        &self,
        target: &LeaseTarget,
        secret_ref: &OpSecretRef,
        ttl: LeaseTtl,
        now_ms: u64,
    ) -> Result<EncryptedEphemeralLease, SecretsError> {
        let (secrets, registrations) = self.resolve_bindings(std::slice::from_ref(secret_ref)).await?;
        let secret = secrets
            .first()
            .ok_or(SecretsError::ResolutionCountMismatch { expected: 1, got: 0 })?;

        let ephemeral_secret = EphemeralSecret::random_from_rng(OsRng);
        let ephemeral_pubkey = PublicKey::from(&ephemeral_secret);
        let recipient_pubkey = PublicKey::from(target.x25519_pubkey());
        let shared = ephemeral_secret.diffie_hellman(&recipient_pubkey);
        if !shared.was_contributory() {
            return Err(SecretsError::WeakRecipientKey);
        }

        let ttl_ms = u64::try_from(ttl.as_duration().as_millis()).unwrap_or(u64::MAX);
        let expires_at_ms = now_ms.saturating_add(ttl_ms);

        let key = derive_lease_key(
            shared.as_bytes(),
            ephemeral_pubkey.as_bytes(),
            recipient_pubkey.as_bytes(),
            &target.target_id(),
        );
        let cipher = ChaCha20Poly1305::new(key.as_ref().into());

        let mut nonce_bytes = [0u8; 12];
        OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let aad = target.aad(now_ms, expires_at_ms);

        let ciphertext = with_plaintext(secret, |plaintext| {
            cipher.encrypt(
                nonce,
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: aad.as_bytes(),
                },
            )
        })
        .map_err(|_| SecretsError::LeaseDecryptionFailed)?;

        drop(secrets);
        drop(registrations);

        Ok(EncryptedEphemeralLease {
            ephemeral_pubkey: ephemeral_pubkey.to_bytes(),
            nonce: nonce_bytes,
            ciphertext,
            target_kind: target.kind(),
            target_id: target.target_id(),
            minted_at_ms: now_ms,
            expires_at_ms,
        })
    }

    pub fn status_view(&self, bindings: &[OpSecretRef]) -> SecretPlaneStatus {
        let ssh_agent_detected = Self::probe_ssh_agent().available;
        let health = self.health.read().ok();
        let binding_views = bindings
            .iter()
            .map(|binding| {
                let ref_uri = binding.canonical_uri();
                let healthy = health
                    .as_ref()
                    .and_then(|map| map.get(&ref_uri).copied())
                    .unwrap_or(false);
                SecretBindingHealthView {
                    ref_uri,
                    healthy,
                    rate_limit_remaining: None,
                }
            })
            .collect();

        SecretPlaneStatus {
            backend: self.backend.backend_label().to_string(),
            vault_name: self.vault_name.clone(),
            ssh_agent_detected,
            rate_limit_remaining: None,
            bindings: binding_views,
        }
    }
}

pub fn decrypt_mcu_lease(
    lease: &EncryptedEphemeralLease,
    recipient_secret: &StaticSecret,
    target: &LeaseTarget,
    now_ms: u64,
) -> Result<SealedSecret, SecretsError> {
    if !lease.has_valid_window() {
        return Err(SecretsError::LeaseDecryptionFailed);
    }
    if lease.is_expired_at(now_ms) {
        return Err(SecretsError::LeaseExpired {
            expired_at_ms: lease.expires_at_ms,
            now_ms,
        });
    }
    if lease.target_kind != target.kind() || lease.target_id != target.target_id() {
        return Err(SecretsError::LeaseTargetMismatch);
    }

    let recipient_pubkey = PublicKey::from(recipient_secret);
    let ephemeral_pubkey = PublicKey::from(lease.ephemeral_pubkey);
    let shared = recipient_secret.diffie_hellman(&ephemeral_pubkey);
    if !shared.was_contributory() {
        return Err(SecretsError::WeakRecipientKey);
    }

    let key = derive_lease_key(
        shared.as_bytes(),
        ephemeral_pubkey.as_bytes(),
        recipient_pubkey.as_bytes(),
        &lease.target_id,
    );
    let cipher = ChaCha20Poly1305::new(key.as_ref().into());
    let nonce = Nonce::from_slice(&lease.nonce);
    let aad = target.aad(lease.minted_at_ms, lease.expires_at_ms);

    let plaintext_bytes = Zeroizing::new(
        cipher
            .decrypt(
                nonce,
                Payload {
                    msg: lease.ciphertext.as_slice(),
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| SecretsError::LeaseDecryptionFailed)?,
    );

    let plaintext = std::str::from_utf8(plaintext_bytes.as_slice())
        .map_err(|_| SecretsError::InvalidLeaseUtf8)?
        .to_owned();
    Ok(SealedSecret::new(plaintext))
}

pub(crate) fn with_decrypted_mcu_lease<R>(
    lease: &EncryptedEphemeralLease,
    recipient_secret: &StaticSecret,
    target: &LeaseTarget,
    now_ms: u64,
    sink: impl FnOnce(&str) -> R,
) -> Result<R, SecretsError> {
    let sealed = decrypt_mcu_lease(lease, recipient_secret, target, now_ms)?;
    Ok(with_plaintext(&sealed, sink))
}

#[derive(Clone, Default)]
pub enum EndpointAuth {
    #[default]
    None,
    EnvVar(String),
    OpRef(OpSecretRef),
    ManagedEphemeral(Arc<SealedSecret>),
}

impl fmt::Debug for EndpointAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("EndpointAuth::None"),
            Self::EnvVar(name) => f.debug_tuple("EndpointAuth::EnvVar").field(name).finish(),
            Self::OpRef(secret_ref) => f
                .debug_tuple("EndpointAuth::OpRef")
                .field(&secret_ref.canonical_uri())
                .finish(),
            Self::ManagedEphemeral(_) => f.write_str("EndpointAuth::ManagedEphemeral([REDACTED])"),
        }
    }
}

impl EndpointAuth {
    pub fn from_optional_ephemeral(secret: Option<String>) -> Self {
        match secret {
            Some(value) if !value.is_empty() => {
                Self::ManagedEphemeral(Arc::new(SealedSecret::new(value)))
            }
            _ => Self::None,
        }
    }

    pub async fn resolve_bearer_secret(
        &self,
        vault: Option<&SecretVault>,
    ) -> Result<Option<SealedSecret>, SecretsError> {
        match self {
            Self::None => Ok(None),
            Self::EnvVar(key) => {
                if !is_valid_env_key(key) {
                    return Err(SecretsError::InvalidBinding(key.clone()));
                }
                let raw = Zeroizing::new(
                    std::env::var(key).map_err(|_| SecretsError::EnvVarMissing(key.clone()))?,
                );
                if raw.is_empty() {
                    return Err(SecretsError::EnvVarEmpty(key.clone()));
                }
                Ok(Some(SealedSecret::new(raw.as_str().to_owned())))
            }
            Self::OpRef(secret_ref) => {
                let vault = vault.ok_or(SecretsError::MissingVaultForOpRef)?;
                let (mut resolved, _regs) = vault
                    .resolve_bindings(std::slice::from_ref(secret_ref))
                    .await?;
                let secret = resolved
                    .pop()
                    .ok_or(SecretsError::ResolutionCountMismatch { expected: 1, got: 0 })?;
                Ok(Some(secret))
            }
            Self::ManagedEphemeral(secret) => Ok(Some(with_plaintext(secret, |val| {
                SealedSecret::new(val.to_owned())
            }))),
        }
    }
}

#[cfg(feature = "decisions")]
pub fn attach_bearer_auth(
    req: reqwest::RequestBuilder,
    secret: &SealedSecret,
) -> reqwest::RequestBuilder {
    with_plaintext(secret, |token| req.bearer_auth(token))
}

#[expect(clippy::disallowed_methods)]
fn with_plaintext<R>(secret: &SealedSecret, sink: impl FnOnce(&str) -> R) -> R {
    secret.expose_to_sink(sink)
}

fn derive_lease_key(
    shared_secret: &[u8; 32],
    ephemeral_pubkey: &[u8; 32],
    recipient_pubkey: &[u8; 32],
    target_id: &str,
) -> Zeroizing<[u8; 32]> {
    let mut hasher = Sha256::new();
    hasher.update(LEASE_KDF_DOMAIN);
    hasher.update(shared_secret);
    hasher.update(ephemeral_pubkey);
    hasher.update(recipient_pubkey);
    hasher.update(target_id.as_bytes());
    let digest = hasher.finalize();
    let mut key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&digest);
    key
}

fn validate_vault_name(vault_name: &str) -> Result<(), SecretsError> {
    reject_reserved_vault(vault_name)?;
    if vault_name.starts_with('-')
        || vault_name.contains(':')
        || vault_name.contains(',')
        || vault_name
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(SecretsError::BootstrapCliFailed(format!(
            "invalid vault name {vault_name:?}"
        )));
    }
    Ok(())
}

fn reject_reserved_vault(vault_name: &str) -> Result<(), SecretsError> {
    let trimmed = vault_name.trim();
    if trimmed.is_empty() {
        return Err(SecretsError::ReservedVaultRejected(vault_name.to_string()));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "personal" || lower == "private" {
        return Err(SecretsError::ReservedVaultRejected(trimmed.to_string()));
    }
    Ok(())
}

fn is_valid_env_key(key: &str) -> bool {
    !key.is_empty()
        && !key.as_bytes()[0].is_ascii_digit()
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[cfg(unix)]
fn is_unix_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::metadata(path)
        .map(|meta| meta.file_type().is_socket())
        .unwrap_or(false)
}

fn unix_time_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}
