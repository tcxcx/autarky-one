use autarky_core::decisions::FleetIntent;
use autarky_core::fleet::{
    resolve_route, DeviceTier, FleetId, HaltSource, KillSwitchLatch, KillSwitchState, MeshBindAddr,
    MeshIpAddr, PairInviteUri, PairTokenId, ResolvedRoute, RoutePolicy, RouteProbeState, SpokeId,
};
#[cfg(feature = "mcu")]
use autarky_core::fleet::SerialPortPath;
use autarky_core::desktop::{
    DesktopAction, DesktopActionResult, DesktopTarget, DisplayDescriptor, FocusedElementInfo,
    GlobalCgRect, ObservationMeta, OverlayCommand, PermissionPosture, SessionBootId,
    VisibleWindowInfo, WindowSystem,
};
use autarky_core::secrecy::RedactedFrame;
use autarky_core::tasks::TaskId;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use futures_util::stream::SplitStream;
use futures_util::{SinkExt, StreamExt};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::SocketAddr;
#[cfg(any(test, feature = "test-support"))]
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{accept_async, connect_async, MaybeTlsStream, WebSocketStream};
use zeroize::Zeroizing;

#[cfg(feature = "secrets")]
use crate::secrets::EncryptedEphemeralLease;

pub const MAX_CLOCK_SKEW_MS: u64 = 30_000;
pub const MAX_SCREEN_FRAME_WIRE_BYTES: usize = 1_048_576;
const MAX_SCREEN_FRAME_BASE64_LEN: usize = MAX_SCREEN_FRAME_WIRE_BYTES.div_ceil(3) * 4;
const MAX_DESKTOP_FRAME_BASE64_LEN: usize = RedactedFrame::MAX_BYTES.div_ceil(3) * 4;
const PEER_COMMAND_QUEUE_CAPACITY: usize = 64;
const CLIENT_TX_QUEUE_CAPACITY: usize = 64;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const RPC_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const CLIENT_SIG_DOMAIN: &[u8] = b"autarky-mesh-v1-client";
const SERVER_SIG_DOMAIN: &[u8] = b"autarky-mesh-v1-server";

#[derive(Debug, Error)]
pub enum MeshError {
    #[error("network I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("websocket error: {0}")]
    Ws(String),
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("mutual authentication failed: {0}")]
    AuthFailed(&'static str),
    #[error("clock skew {skew_ms}ms exceeds maximum {max_ms}ms")]
    ClockSkew { skew_ms: u64, max_ms: u64 },
    #[error("pair token rejected: {0}")]
    TokenRejected(&'static str),
    #[error("unexpected protocol message: {0}")]
    Protocol(&'static str),
    #[error("remote rpc error: {0}")]
    RemoteError(String),
    #[error("peer {} is not connected", .0.as_str())]
    PeerDisconnected(SpokeId),
    #[error("task {0:?} timed out after {1:?}")]
    TaskTimeout(TaskId, Duration),
    #[error("screen frame payload {size} bytes exceeds maximum {max} bytes")]
    FrameTooLarge { size: usize, max: usize },
    #[error("handshake timed out")]
    HandshakeTimeout,
}

#[derive(Clone)]
pub struct PeerIdentity {
    signing_key: SigningKey,
}

impl std::fmt::Debug for PeerIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pub_b64 = STANDARD.encode(self.public_key_bytes());
        f.debug_struct("PeerIdentity")
            .field("public_key", &pub_b64)
            .finish_non_exhaustive()
    }
}

impl PeerIdentity {
    pub fn generate() -> Self {
        let mut rng = OsRng;
        Self {
            signing_key: SigningKey::generate(&mut rng),
        }
    }

    pub fn from_secret_bytes(secret_bytes: [u8; 32]) -> Self {
        Self {
            signing_key: SigningKey::from_bytes(&secret_bytes),
        }
    }

    pub fn load(path: &Path) -> Result<Self, MeshError> {
        let meta = std::fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            return Err(MeshError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("refusing to read symlinked identity {}", path.display()),
            )));
        }
        let raw = Zeroizing::new(std::fs::read_to_string(path)?);
        let trimmed = raw.trim();
        let seed = Zeroizing::new(
            decode_hex_32(trimmed)
                .map_err(|_| MeshError::AuthFailed("invalid persisted identity encoding"))?,
        );
        Ok(Self::from_secret_bytes(*seed))
    }

    pub fn load_or_generate(path: &Path) -> Result<Self, MeshError> {
        match Self::load(path) {
            Ok(identity) => Ok(identity),
            Err(MeshError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                let identity = Self::generate();
                let secret = Zeroizing::new(identity.signing_key.to_bytes());
                let encoded = encode_hex_zeroizing(&secret);
                crate::fs_util::atomic_write_private(path, encoded.as_bytes())?;
                Ok(identity)
            }
            Err(err) => Err(err),
        }
    }

    pub fn public_key_bytes(&self) -> [u8; 32] {
        self.signing_key.verifying_key().to_bytes()
    }

    fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing_key.sign(message).to_bytes()
    }
}

#[derive(Clone, Default)]
pub struct PeerAllowlist {
    peers: Arc<RwLock<BTreeMap<[u8; 32], SpokeId>>>,
}

impl PeerAllowlist {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, pubkey: [u8; 32], spoke_id: SpokeId) {
        if let Ok(mut guard) = self.peers.write() {
            guard.insert(pubkey, spoke_id);
        }
    }

    pub fn remove(&self, pubkey: &[u8; 32]) -> Option<SpokeId> {
        self.peers.write().ok()?.remove(pubkey)
    }

    pub fn lookup(&self, pubkey: &[u8; 32]) -> Option<SpokeId> {
        self.peers.read().ok()?.get(pubkey).cloned()
    }

    pub fn contains(&self, pubkey: &[u8; 32]) -> bool {
        self.peers
            .read()
            .ok()
            .is_some_and(|guard| guard.contains_key(pubkey))
    }

    pub fn load_or_empty(path: &Path) -> Result<Self, MeshError> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(MeshError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("refusing to read symlinked allowlist {}", path.display()),
                    )));
                }
                let raw = std::fs::read_to_string(path)?;
                let entries: BTreeMap<String, SpokeId> = serde_json::from_str(&raw)?;
                let mut peers = BTreeMap::new();
                for (hex_key, spoke_id) in entries {
                    let pubkey = decode_hex_32(&hex_key)
                        .map_err(|_| MeshError::AuthFailed("invalid allowlist pubkey encoding"))?;
                    peers.insert(pubkey, spoke_id);
                }
                Ok(Self {
                    peers: Arc::new(RwLock::new(peers)),
                })
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::new()),
            Err(err) => Err(MeshError::Io(err)),
        }
    }

    pub fn save_atomic(&self, path: &Path) -> Result<(), MeshError> {
        let mut entries = BTreeMap::new();
        let guard = self.peers.read().map_err(|_| {
            MeshError::Io(std::io::Error::other("peer allowlist lock poisoned"))
        })?;
        for (pubkey, spoke_id) in guard.iter() {
            entries.insert(encode_hex(pubkey), spoke_id.clone());
        }
        drop(guard);
        let encoded = serde_json::to_vec(&entries)?;
        crate::fs_util::atomic_write_private(path, &encoded)?;
        Ok(())
    }
}

enum TokenStatus {
    Active,
    Consumed {
        consumed_at_ms: u64,
        peer_pubkey: [u8; 32],
    },
}

struct PairInviteRecord {
    tier: DeviceTier,
    expires_at_ms: u64,
    status: TokenStatus,
}

#[derive(Clone, Default)]
pub struct PairTokenLedger {
    tokens: Arc<Mutex<HashMap<String, PairInviteRecord>>>,
}

impl PairTokenLedger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mint(
        &self,
        brain_addr: MeshBindAddr,
        brain_pubkey: [u8; 32],
        tier: DeviceTier,
        ttl: Duration,
        now_ms: u64,
    ) -> PairInviteUri {
        self.mint_for_fleet(brain_addr, brain_pubkey, tier, ttl, now_ms, None)
    }

    pub fn mint_for_fleet(
        &self,
        brain_addr: MeshBindAddr,
        brain_pubkey: [u8; 32],
        tier: DeviceTier,
        ttl: Duration,
        now_ms: u64,
        fleet: Option<FleetId>,
    ) -> PairInviteUri {
        let mut raw = [0u8; 24];
        OsRng.fill_bytes(&mut raw);
        let token_str = format!("pk_{}", URL_SAFE_NO_PAD.encode(raw));
        let token_id = PairTokenId::parse(&token_str).expect("generated token id is valid");
        let ttl_ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
        let expires_at_ms = now_ms.saturating_add(ttl_ms);

        let mut guard = self.tokens.lock().expect("pair token ledger poisoned");
        guard.insert(
            token_str,
            PairInviteRecord {
                tier,
                expires_at_ms,
                status: TokenStatus::Active,
            },
        );

        PairInviteUri {
            token_id,
            brain_addr,
            expires_at_ms,
            tier,
            brain_pubkey,
            fleet,
        }
    }

    pub fn consume_once(
        &self,
        token_id: &PairTokenId,
        peer_pubkey: [u8; 32],
        now_ms: u64,
    ) -> Result<DeviceTier, MeshError> {
        let mut guard = self.tokens.lock().expect("pair token ledger poisoned");
        let record = guard
            .get_mut(token_id.as_str())
            .ok_or(MeshError::TokenRejected("unknown token"))?;
        if matches!(record.status, TokenStatus::Consumed { .. }) {
            return Err(MeshError::TokenRejected("token already consumed"));
        }
        if now_ms >= record.expires_at_ms {
            record.status = TokenStatus::Consumed {
                consumed_at_ms: now_ms,
                peer_pubkey,
            };
            return Err(MeshError::TokenRejected("token expired"));
        }
        record.status = TokenStatus::Consumed {
            consumed_at_ms: now_ms,
            peer_pubkey,
        };
        Ok(record.tier)
    }

    pub fn consumed_record(&self, token_id: &PairTokenId) -> Option<(u64, [u8; 32])> {
        let guard = self.tokens.lock().expect("pair token ledger poisoned");
        match guard.get(token_id.as_str())?.status {
            TokenStatus::Active => None,
            TokenStatus::Consumed {
                consumed_at_ms,
                peer_pubkey,
            } => Some((consumed_at_ms, peer_pubkey)),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum MeshEvent {
    PeerPaired {
        spoke_id: SpokeId,
        pubkey: [u8; 32],
        tier: DeviceTier,
        peer_mesh_ip: Option<MeshIpAddr>,
    },
    PeerConnected {
        spoke_id: SpokeId,
        peer_mesh_ip: Option<MeshIpAddr>,
    },
    PeerDisconnected {
        spoke_id: SpokeId,
    },
    Heartbeat {
        spoke_id: SpokeId,
        uptime_ms: u64,
        halted: bool,
    },
    HaltReceived {
        epoch: u64,
        source: HaltSource,
    },
    PeerCapabilitiesUpdated {
        spoke_id: SpokeId,
        capabilities: MeshCapabilities,
    },
    PeerUserTakeover {
        spoke_id: SpokeId,
        at_ms: u64,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum RemoteTaskRequest {
    ExecuteIntent {
        intent: FleetIntent,
        instruction: String,
    },
    CaptureScreenForTriage,
    #[cfg(feature = "mcu")]
    McuCommand {
        port: SerialPortPath,
        command: crate::mcu::McuCommand,
    },
    ProbeCapabilities,
    ObserveDisplay {
        target: DesktopTarget,
        crop: Option<GlobalCgRect>,
        max_width: u32,
        max_height: u32,
    },
    InspectFocus {
        target: DesktopTarget,
    },
    ExecuteDesktopAction {
        target: DesktopTarget,
        action: DesktopAction,
    },
    UpdateOverlay {
        target: DesktopTarget,
        command: OverlayCommand,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteTaskProgress {
    Started,
    Status(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum RemoteTaskOutcome {
    Summary {
        text: String,
        latency_ms: u32,
    },
    ScreenCaptured {
        app_name: String,
        bundle_id: Option<String>,
        window_title: String,
        width: u32,
        height: u32,
        jpeg_bytes: Vec<u8>,
        frame_sha256: [u8; 32],
        captured_at_ms: u64,
    },
    ScreenBlocked {
        app_name: String,
        matched_rule: String,
        captured_at_ms: u64,
    },
    CapabilitiesProbed {
        capabilities: MeshCapabilities,
    },
    DesktopObserved {
        meta: Box<ObservationMeta>,
        jpeg_base64: String,
        visible_windows: Vec<VisibleWindowInfo>,
        focused_private_browsing: bool,
    },
    FocusInspected {
        focused: FocusedElementInfo,
    },
    DesktopActionCompleted {
        result: DesktopActionResult,
    },
    OverlayUpdated,
    Unsupported {
        reason: String,
    },
    Failed {
        error: String,
    },
    Cancelled,
    Halted,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MeshClientFrame {
    Pong {
        seq: u64,
        echoed_at_ms: u64,
    },
    HeartbeatAck {
        server_epoch: u64,
    },
    HaltAck {
        state: KillSwitchState,
    },
    HaltImmediate {
        source: HaltSource,
        epoch: u64,
    },
    TaskDispatch {
        task_id: TaskId,
        request: RemoteTaskRequest,
    },
    TaskCancel {
        task_id: TaskId,
        reason: String,
    },
    Capabilities {
        capabilities: MeshCapabilities,
    },
    #[cfg(feature = "secrets")]
    LeaseAck {
        accepted: bool,
    },
    Error {
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeshCapabilities {
    pub tier: DeviceTier,
    pub profile: String,
    #[serde(default)]
    pub window_system: Option<WindowSystem>,
    #[serde(default)]
    pub session_boot_id: Option<SessionBootId>,
    #[serde(default)]
    pub displays: Vec<DisplayDescriptor>,
    #[serde(default)]
    pub can_capture_screen: bool,
    #[serde(default)]
    pub can_inject_input: bool,
    #[serde(default)]
    pub can_render_overlay: bool,
    #[serde(default)]
    pub keyboard_layout: Option<String>,
    #[serde(default)]
    pub permissions: PermissionPosture,
}

impl MeshCapabilities {
    pub fn basic(tier: DeviceTier, profile: String) -> Self {
        Self {
            tier,
            profile,
            window_system: None,
            session_boot_id: None,
            displays: Vec::new(),
            can_capture_screen: false,
            can_inject_input: false,
            can_render_overlay: false,
            keyboard_layout: None,
            permissions: PermissionPosture::default(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum WireTaskRequest {
    ExecuteIntent {
        intent: FleetIntent,
        instruction: String,
    },
    CaptureScreenForTriage,
    #[cfg(feature = "mcu")]
    McuCommand {
        port: SerialPortPath,
        command: crate::mcu::McuCommand,
    },
    ProbeCapabilities,
    ObserveDisplay {
        target: DesktopTarget,
        crop: Option<GlobalCgRect>,
        max_width: u32,
        max_height: u32,
    },
    InspectFocus {
        target: DesktopTarget,
    },
    ExecuteDesktopAction {
        target: DesktopTarget,
        action: DesktopAction,
    },
    UpdateOverlay {
        target: DesktopTarget,
        command: OverlayCommand,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum WireTaskProgress {
    Started,
    Status { message: String },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum WireTaskOutcome {
    Summary {
        text: String,
        latency_ms: u32,
    },
    ScreenCaptured {
        app_name: String,
        bundle_id: Option<String>,
        window_title: String,
        width: u32,
        height: u32,
        jpeg_b64: String,
        frame_sha256_hex: String,
        captured_at_ms: u64,
    },
    ScreenBlocked {
        app_name: String,
        matched_rule: String,
        captured_at_ms: u64,
    },
    CapabilitiesProbed {
        capabilities: MeshCapabilities,
    },
    DesktopObserved {
        meta: Box<ObservationMeta>,
        jpeg_base64: String,
        visible_windows: Vec<VisibleWindowInfo>,
        focused_private_browsing: bool,
    },
    FocusInspected {
        focused: FocusedElementInfo,
    },
    DesktopActionCompleted {
        result: DesktopActionResult,
    },
    OverlayUpdated,
    Unsupported {
        reason: String,
    },
    Failed {
        error: String,
    },
    Cancelled,
    Halted,
}

impl From<RemoteTaskRequest> for WireTaskRequest {
    fn from(value: RemoteTaskRequest) -> Self {
        match value {
            RemoteTaskRequest::ExecuteIntent {
                intent,
                instruction,
            } => Self::ExecuteIntent {
                intent,
                instruction,
            },
            RemoteTaskRequest::CaptureScreenForTriage => Self::CaptureScreenForTriage,
            #[cfg(feature = "mcu")]
            RemoteTaskRequest::McuCommand { port, command } => Self::McuCommand { port, command },
            RemoteTaskRequest::ProbeCapabilities => Self::ProbeCapabilities,
            RemoteTaskRequest::ObserveDisplay {
                target,
                crop,
                max_width,
                max_height,
            } => Self::ObserveDisplay {
                target,
                crop,
                max_width,
                max_height,
            },
            RemoteTaskRequest::InspectFocus { target } => Self::InspectFocus { target },
            RemoteTaskRequest::ExecuteDesktopAction { target, action } => {
                Self::ExecuteDesktopAction { target, action }
            }
            RemoteTaskRequest::UpdateOverlay { target, command } => {
                Self::UpdateOverlay { target, command }
            }
        }
    }
}

impl From<WireTaskRequest> for RemoteTaskRequest {
    fn from(value: WireTaskRequest) -> Self {
        match value {
            WireTaskRequest::ExecuteIntent {
                intent,
                instruction,
            } => Self::ExecuteIntent {
                intent,
                instruction,
            },
            WireTaskRequest::CaptureScreenForTriage => Self::CaptureScreenForTriage,
            #[cfg(feature = "mcu")]
            WireTaskRequest::McuCommand { port, command } => Self::McuCommand { port, command },
            WireTaskRequest::ProbeCapabilities => Self::ProbeCapabilities,
            WireTaskRequest::ObserveDisplay {
                target,
                crop,
                max_width,
                max_height,
            } => Self::ObserveDisplay {
                target,
                crop,
                max_width,
                max_height,
            },
            WireTaskRequest::InspectFocus { target } => Self::InspectFocus { target },
            WireTaskRequest::ExecuteDesktopAction { target, action } => {
                Self::ExecuteDesktopAction { target, action }
            }
            WireTaskRequest::UpdateOverlay { target, command } => {
                Self::UpdateOverlay { target, command }
            }
        }
    }
}

impl From<RemoteTaskProgress> for WireTaskProgress {
    fn from(value: RemoteTaskProgress) -> Self {
        match value {
            RemoteTaskProgress::Started => Self::Started,
            RemoteTaskProgress::Status(message) => Self::Status { message },
        }
    }
}

impl From<WireTaskProgress> for RemoteTaskProgress {
    fn from(value: WireTaskProgress) -> Self {
        match value {
            WireTaskProgress::Started => Self::Started,
            WireTaskProgress::Status { message } => Self::Status(message),
        }
    }
}

fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn validate_screen_frame(
    width: u32,
    height: u32,
    jpeg_bytes: &[u8],
    frame_sha256: &[u8; 32],
) -> Result<(), MeshError> {
    if jpeg_bytes.len() > MAX_SCREEN_FRAME_WIRE_BYTES {
        return Err(MeshError::FrameTooLarge {
            size: jpeg_bytes.len(),
            max: MAX_SCREEN_FRAME_WIRE_BYTES,
        });
    }
    if width == 0
        || height == 0
        || width > RedactedFrame::MAX_WIDTH
        || height > RedactedFrame::MAX_HEIGHT
    {
        return Err(MeshError::Protocol("screen frame dimensions out of bounds"));
    }
    if &sha256_bytes(jpeg_bytes) != frame_sha256 {
        return Err(MeshError::Protocol("screen frame sha256 mismatch"));
    }
    Ok(())
}

fn encode_wire_task_outcome(outcome: RemoteTaskOutcome) -> Result<WireTaskOutcome, MeshError> {
    match outcome {
        RemoteTaskOutcome::Summary { text, latency_ms } => {
            Ok(WireTaskOutcome::Summary { text, latency_ms })
        }
        RemoteTaskOutcome::ScreenCaptured {
            app_name,
            bundle_id,
            window_title,
            width,
            height,
            jpeg_bytes,
            frame_sha256,
            captured_at_ms,
        } => {
            validate_screen_frame(width, height, &jpeg_bytes, &frame_sha256)?;
            Ok(WireTaskOutcome::ScreenCaptured {
                app_name,
                bundle_id,
                window_title,
                width,
                height,
                jpeg_b64: STANDARD.encode(&jpeg_bytes),
                frame_sha256_hex: encode_hex(&frame_sha256),
                captured_at_ms,
            })
        }
        RemoteTaskOutcome::ScreenBlocked {
            app_name,
            matched_rule,
            captured_at_ms,
        } => Ok(WireTaskOutcome::ScreenBlocked {
            app_name,
            matched_rule,
            captured_at_ms,
        }),
        RemoteTaskOutcome::CapabilitiesProbed { capabilities } => {
            Ok(WireTaskOutcome::CapabilitiesProbed { capabilities })
        }
        RemoteTaskOutcome::DesktopObserved {
            meta,
            jpeg_base64,
            visible_windows,
            focused_private_browsing,
        } => {
            if jpeg_base64.len() > MAX_DESKTOP_FRAME_BASE64_LEN {
                return Err(MeshError::FrameTooLarge {
                    size: (jpeg_base64.len() / 4).saturating_mul(3),
                    max: RedactedFrame::MAX_BYTES,
                });
            }
            Ok(WireTaskOutcome::DesktopObserved {
                meta,
                jpeg_base64,
                visible_windows,
                focused_private_browsing,
            })
        }
        RemoteTaskOutcome::FocusInspected { focused } => {
            Ok(WireTaskOutcome::FocusInspected { focused })
        }
        RemoteTaskOutcome::DesktopActionCompleted { result } => {
            Ok(WireTaskOutcome::DesktopActionCompleted { result })
        }
        RemoteTaskOutcome::OverlayUpdated => Ok(WireTaskOutcome::OverlayUpdated),
        RemoteTaskOutcome::Unsupported { reason } => Ok(WireTaskOutcome::Unsupported { reason }),
        RemoteTaskOutcome::Failed { error } => Ok(WireTaskOutcome::Failed { error }),
        RemoteTaskOutcome::Cancelled => Ok(WireTaskOutcome::Cancelled),
        RemoteTaskOutcome::Halted => Ok(WireTaskOutcome::Halted),
    }
}

fn decode_wire_task_outcome(wire: WireTaskOutcome) -> Result<RemoteTaskOutcome, MeshError> {
    match wire {
        WireTaskOutcome::Summary { text, latency_ms } => {
            Ok(RemoteTaskOutcome::Summary { text, latency_ms })
        }
        WireTaskOutcome::ScreenCaptured {
            app_name,
            bundle_id,
            window_title,
            width,
            height,
            jpeg_b64,
            frame_sha256_hex,
            captured_at_ms,
        } => {
            if jpeg_b64.len() > MAX_SCREEN_FRAME_BASE64_LEN {
                return Err(MeshError::FrameTooLarge {
                    size: (jpeg_b64.len() / 4).saturating_mul(3),
                    max: MAX_SCREEN_FRAME_WIRE_BYTES,
                });
            }
            let jpeg_bytes = STANDARD
                .decode(&jpeg_b64)
                .map_err(|_| MeshError::Protocol("invalid screen frame base64"))?;
            let frame_sha256 = decode_hex_32(&frame_sha256_hex)
                .map_err(|_| MeshError::Protocol("invalid screen frame sha256 hex"))?;
            validate_screen_frame(width, height, &jpeg_bytes, &frame_sha256)?;
            Ok(RemoteTaskOutcome::ScreenCaptured {
                app_name,
                bundle_id,
                window_title,
                width,
                height,
                jpeg_bytes,
                frame_sha256,
                captured_at_ms,
            })
        }
        WireTaskOutcome::ScreenBlocked {
            app_name,
            matched_rule,
            captured_at_ms,
        } => Ok(RemoteTaskOutcome::ScreenBlocked {
            app_name,
            matched_rule,
            captured_at_ms,
        }),
        WireTaskOutcome::CapabilitiesProbed { capabilities } => {
            Ok(RemoteTaskOutcome::CapabilitiesProbed { capabilities })
        }
        WireTaskOutcome::DesktopObserved {
            meta,
            jpeg_base64,
            visible_windows,
            focused_private_browsing,
        } => {
            if jpeg_base64.len() > MAX_DESKTOP_FRAME_BASE64_LEN {
                return Err(MeshError::FrameTooLarge {
                    size: (jpeg_base64.len() / 4).saturating_mul(3),
                    max: RedactedFrame::MAX_BYTES,
                });
            }
            Ok(RemoteTaskOutcome::DesktopObserved {
                meta,
                jpeg_base64,
                visible_windows,
                focused_private_browsing,
            })
        }
        WireTaskOutcome::FocusInspected { focused } => {
            Ok(RemoteTaskOutcome::FocusInspected { focused })
        }
        WireTaskOutcome::DesktopActionCompleted { result } => {
            Ok(RemoteTaskOutcome::DesktopActionCompleted { result })
        }
        WireTaskOutcome::OverlayUpdated => Ok(RemoteTaskOutcome::OverlayUpdated),
        WireTaskOutcome::Unsupported { reason } => Ok(RemoteTaskOutcome::Unsupported { reason }),
        WireTaskOutcome::Failed { error } => Ok(RemoteTaskOutcome::Failed { error }),
        WireTaskOutcome::Cancelled => Ok(RemoteTaskOutcome::Cancelled),
        WireTaskOutcome::Halted => Ok(RemoteTaskOutcome::Halted),
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireHandshake {
    ServerHello {
        server_pubkey: String,
        server_nonce: String,
        server_ts_ms: u64,
    },
    ClientAuth {
        client_pubkey: String,
        client_nonce: String,
        client_ts_ms: u64,
        signature: String,
        pair_token: Option<String>,
        #[serde(default)]
        spoke_id: Option<SpokeId>,
    },
    ServerAuthAck {
        ok: bool,
        server_signature: Option<String>,
        spoke_id: Option<SpokeId>,
        error: Option<String>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum WireRpcRequest {
    Ping {
        seq: u64,
        sent_at_ms: u64,
    },
    Heartbeat {
        spoke_id: SpokeId,
        uptime_ms: u64,
        halted: bool,
    },
    HaltImmediate {
        source: HaltSource,
        epoch: u64,
    },
    GetCapabilities,
    CapabilitiesUpdated {
        capabilities: MeshCapabilities,
    },
    UserTakeoverDetected {
        at_ms: u64,
    },
    #[cfg(feature = "secrets")]
    DeliverMcuLease {
        lease: EncryptedEphemeralLease,
    },
    TaskProgress {
        task_id: TaskId,
        progress: WireTaskProgress,
    },
    TaskResult {
        task_id: TaskId,
        outcome: Box<WireTaskOutcome>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum WireRpcResponse {
    Pong {
        seq: u64,
        echoed_at_ms: u64,
    },
    HeartbeatAck {
        server_epoch: u64,
    },
    HaltAck {
        state: KillSwitchState,
    },
    HaltBroadcast {
        source: HaltSource,
        epoch: u64,
    },
    TaskDispatch {
        task_id: TaskId,
        request: WireTaskRequest,
    },
    TaskCancel {
        task_id: TaskId,
        reason: String,
    },
    Capabilities {
        capabilities: MeshCapabilities,
    },
    #[cfg(feature = "secrets")]
    LeaseAck {
        accepted: bool,
    },
    Error {
        message: String,
    },
}

enum PeerCommand {
    DispatchTask {
        task_id: TaskId,
        request: WireTaskRequest,
        progress_tx: Option<mpsc::Sender<RemoteTaskProgress>>,
        reply_tx: oneshot::Sender<Result<RemoteTaskOutcome, MeshError>>,
    },
    CancelTask {
        task_id: TaskId,
        reason: String,
    },
}

struct PeerRouteEntry {
    conn_id: u64,
    tx: mpsc::Sender<PeerCommand>,
}

#[derive(Clone, Default)]
struct PeerRouter {
    next_conn_id: Arc<AtomicU64>,
    routes: Arc<RwLock<HashMap<SpokeId, PeerRouteEntry>>>,
}

impl PeerRouter {
    fn register(&self, spoke_id: SpokeId, tx: mpsc::Sender<PeerCommand>) -> u64 {
        let conn_id = self.next_conn_id.fetch_add(1, Ordering::Relaxed) + 1;
        if let Ok(mut guard) = self.routes.write() {
            guard.insert(spoke_id, PeerRouteEntry { conn_id, tx });
        }
        conn_id
    }

    fn remove_if_current(&self, spoke_id: &SpokeId, conn_id: u64) {
        if let Ok(mut guard) = self.routes.write() {
            let matches = guard
                .get(spoke_id)
                .is_some_and(|entry| entry.conn_id == conn_id);
            if matches {
                guard.remove(spoke_id);
            }
        }
    }

    fn sender_for(&self, spoke_id: &SpokeId) -> Option<mpsc::Sender<PeerCommand>> {
        self.routes
            .read()
            .ok()
            .and_then(|guard| guard.get(spoke_id).map(|entry| entry.tx.clone()))
    }
}

struct PendingTaskSlot {
    progress_tx: Option<mpsc::Sender<RemoteTaskProgress>>,
    reply_tx: oneshot::Sender<Result<RemoteTaskOutcome, MeshError>>,
}

struct PendingTasksGuard {
    spoke_id: SpokeId,
    slots: HashMap<TaskId, PendingTaskSlot>,
}

impl Drop for PendingTasksGuard {
    fn drop(&mut self) {
        for (_, slot) in self.slots.drain() {
            let _ = slot
                .reply_tx
                .send(Err(MeshError::PeerDisconnected(self.spoke_id.clone())));
        }
    }
}

struct CancelOnDrop {
    tx: Option<mpsc::Sender<PeerCommand>>,
    task_id: TaskId,
}

impl CancelOnDrop {
    fn defuse(&mut self) {
        self.tx = None;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.try_send(PeerCommand::CancelTask {
                task_id: self.task_id,
                reason: "caller dropped".to_string(),
            });
        }
    }
}

pub struct MeshServerHandle {
    local_addr: SocketAddr,
    events_tx: broadcast::Sender<MeshEvent>,
    halt_tx: broadcast::Sender<(HaltSource, u64)>,
    peer_router: PeerRouter,
    task: JoinHandle<()>,
}

impl MeshServerHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<MeshEvent> {
        self.events_tx.subscribe()
    }

    pub fn broadcast_halt(&self, source: HaltSource, epoch: u64) -> usize {
        self.halt_tx.send((source, epoch)).unwrap_or(0)
    }

    pub fn is_peer_connected(&self, spoke_id: &SpokeId) -> bool {
        self.peer_router.sender_for(spoke_id).is_some()
    }

    pub fn cancel_task(&self, spoke_id: &SpokeId, task_id: TaskId, reason: &str) -> bool {
        let Some(tx) = self.peer_router.sender_for(spoke_id) else {
            return false;
        };
        tx.try_send(PeerCommand::CancelTask {
            task_id,
            reason: reason.to_string(),
        })
        .is_ok()
    }

    pub async fn dispatch_task(
        &self,
        spoke_id: &SpokeId,
        task_id: TaskId,
        request: RemoteTaskRequest,
        progress_tx: Option<mpsc::Sender<RemoteTaskProgress>>,
        task_timeout: Duration,
    ) -> Result<RemoteTaskOutcome, MeshError> {
        let tx = self
            .peer_router
            .sender_for(spoke_id)
            .ok_or_else(|| MeshError::PeerDisconnected(spoke_id.clone()))?;
        let (reply_tx, reply_rx) = oneshot::channel();
        tx.send(PeerCommand::DispatchTask {
            task_id,
            request: request.into(),
            progress_tx,
            reply_tx,
        })
        .await
        .map_err(|_| MeshError::PeerDisconnected(spoke_id.clone()))?;

        let mut cancel_guard = CancelOnDrop {
            tx: Some(tx.clone()),
            task_id,
        };

        match timeout(task_timeout, reply_rx).await {
            Ok(Ok(outcome)) => {
                cancel_guard.defuse();
                outcome
            }
            Ok(Err(_)) => {
                cancel_guard.defuse();
                Err(MeshError::PeerDisconnected(spoke_id.clone()))
            }
            Err(_) => {
                cancel_guard.defuse();
                let _ = tx.try_send(PeerCommand::CancelTask {
                    task_id,
                    reason: "timeout".to_string(),
                });
                Err(MeshError::TaskTimeout(task_id, task_timeout))
            }
        }
    }

    pub fn shutdown(self) {
        self.task.abort();
    }
}

impl Drop for MeshServerHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub struct MeshServer {
    listener: TcpListener,
    identity: PeerIdentity,
    allowlist: PeerAllowlist,
    pair_ledger: PairTokenLedger,
    latch: KillSwitchLatch,
    tier: DeviceTier,
    idle_timeout: Duration,
}

struct MeshServerContext {
    identity: PeerIdentity,
    allowlist: PeerAllowlist,
    pair_ledger: PairTokenLedger,
    latch: KillSwitchLatch,
    tier: DeviceTier,
    idle_timeout: Duration,
    active_peers: Arc<Mutex<HashMap<SpokeId, usize>>>,
    peer_router: PeerRouter,
    events_tx: broadcast::Sender<MeshEvent>,
}

struct ActivePeerGuard {
    spoke_id: SpokeId,
    conn_id: u64,
    active_peers: Arc<Mutex<HashMap<SpokeId, usize>>>,
    peer_router: PeerRouter,
    events_tx: broadcast::Sender<MeshEvent>,
}

impl ActivePeerGuard {
    fn acquire(
        spoke_id: SpokeId,
        conn_id: u64,
        active_peers: Arc<Mutex<HashMap<SpokeId, usize>>>,
        peer_router: PeerRouter,
        events_tx: broadcast::Sender<MeshEvent>,
        peer_mesh_ip: Option<MeshIpAddr>,
        emit_connected: bool,
    ) -> Self {
        let mut transitioned_online = false;
        if let Ok(mut guard) = active_peers.lock() {
            let count = guard.entry(spoke_id.clone()).or_insert(0);
            if *count == 0 {
                transitioned_online = true;
            }
            *count = count.saturating_add(1);
        }
        if emit_connected && transitioned_online {
            let _ = events_tx.send(MeshEvent::PeerConnected {
                spoke_id: spoke_id.clone(),
                peer_mesh_ip,
            });
        }
        Self {
            spoke_id,
            conn_id,
            active_peers,
            peer_router,
            events_tx,
        }
    }
}

impl Drop for ActivePeerGuard {
    fn drop(&mut self) {
        self.peer_router
            .remove_if_current(&self.spoke_id, self.conn_id);
        let emit_disconnect = match self.active_peers.lock() {
            Ok(mut guard) => match guard.get_mut(&self.spoke_id) {
                Some(count) => {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        guard.remove(&self.spoke_id);
                        true
                    } else {
                        false
                    }
                }
                None => false,
            },
            Err(_) => false,
        };
        if emit_disconnect {
            let _ = self.events_tx.send(MeshEvent::PeerDisconnected {
                spoke_id: self.spoke_id.clone(),
            });
        }
    }
}

impl MeshServer {
    pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

    pub async fn bind(
        addr: MeshBindAddr,
        identity: PeerIdentity,
        allowlist: PeerAllowlist,
        pair_ledger: PairTokenLedger,
        latch: KillSwitchLatch,
        tier: DeviceTier,
    ) -> Result<Self, MeshError> {
        Self::bind_with_idle_timeout(
            addr,
            identity,
            allowlist,
            pair_ledger,
            latch,
            tier,
            Self::DEFAULT_IDLE_TIMEOUT,
        )
        .await
    }

    pub async fn bind_with_idle_timeout(
        addr: MeshBindAddr,
        identity: PeerIdentity,
        allowlist: PeerAllowlist,
        pair_ledger: PairTokenLedger,
        latch: KillSwitchLatch,
        tier: DeviceTier,
        idle_timeout: Duration,
    ) -> Result<Self, MeshError> {
        let listener = TcpListener::bind(addr.socket_addr()).await?;
        Ok(Self {
            listener,
            identity,
            allowlist,
            pair_ledger,
            latch,
            tier,
            idle_timeout,
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn bind_loopback_for_tests(
        identity: PeerIdentity,
        allowlist: PeerAllowlist,
        pair_ledger: PairTokenLedger,
        latch: KillSwitchLatch,
        tier: DeviceTier,
    ) -> Result<Self, MeshError> {
        Self::bind_loopback_with_idle_timeout_for_tests(
            identity,
            allowlist,
            pair_ledger,
            latch,
            tier,
            Self::DEFAULT_IDLE_TIMEOUT,
        )
        .await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn bind_loopback_with_idle_timeout_for_tests(
        identity: PeerIdentity,
        allowlist: PeerAllowlist,
        pair_ledger: PairTokenLedger,
        latch: KillSwitchLatch,
        tier: DeviceTier,
        idle_timeout: Duration,
    ) -> Result<Self, MeshError> {
        let loopback = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));
        let listener = TcpListener::bind(loopback).await?;
        Ok(Self {
            listener,
            identity,
            allowlist,
            pair_ledger,
            latch,
            tier,
            idle_timeout,
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, MeshError> {
        Ok(self.listener.local_addr()?)
    }

    pub fn spawn(self) -> Result<MeshServerHandle, MeshError> {
        let local_addr = self.local_addr()?;
        let (events_tx, _) = broadcast::channel(256);
        let (halt_tx, _) = broadcast::channel(64);
        let peer_router = PeerRouter::default();
        let ctx = Arc::new(MeshServerContext {
            identity: self.identity,
            allowlist: self.allowlist,
            pair_ledger: self.pair_ledger,
            latch: self.latch,
            tier: self.tier,
            idle_timeout: self.idle_timeout,
            active_peers: Arc::new(Mutex::new(HashMap::new())),
            peer_router: peer_router.clone(),
            events_tx: events_tx.clone(),
        });
        let halt_loop = halt_tx.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = self.listener.accept().await else {
                    break;
                };
                let ctx = Arc::clone(&ctx);
                let halt_rx = halt_loop.subscribe();
                tokio::spawn(async move {
                    let _ = handle_server_connection(stream, ctx, halt_rx).await;
                });
            }
        });
        Ok(MeshServerHandle {
            local_addr,
            events_tx,
            halt_tx,
            peer_router,
            task,
        })
    }
}

async fn handle_server_connection(
    tcp: TcpStream,
    ctx: Arc<MeshServerContext>,
    mut halt_rx: broadcast::Receiver<(HaltSource, u64)>,
) -> Result<(), MeshError> {
    let MeshServerContext {
        identity,
        allowlist,
        pair_ledger,
        latch,
        tier,
        idle_timeout,
        active_peers,
        peer_router,
        events_tx,
    } = &*ctx;
    let peer_mesh_ip = tcp.peer_addr().ok().and_then(|addr| match addr.ip() {
        std::net::IpAddr::V4(v4) => MeshIpAddr::try_new(v4).ok(),
        std::net::IpAddr::V6(_) => None,
    });
    let mut ws = timeout(HANDSHAKE_TIMEOUT, accept_async(tcp))
        .await
        .map_err(|_| MeshError::HandshakeTimeout)?
        .map_err(|err| MeshError::Ws(err.to_string()))?;

    let mut server_nonce = [0u8; 32];
    OsRng.fill_bytes(&mut server_nonce);
    let server_ts_ms = unix_time_ms();
    let server_pubkey = identity.public_key_bytes();

    timeout(
        HANDSHAKE_TIMEOUT,
        send_json(
            &mut ws,
            &WireHandshake::ServerHello {
                server_pubkey: STANDARD.encode(server_pubkey),
                server_nonce: STANDARD.encode(server_nonce),
                server_ts_ms,
            },
        ),
    )
    .await
    .map_err(|_| MeshError::HandshakeTimeout)??;

    let auth_msg: WireHandshake = timeout(HANDSHAKE_TIMEOUT, recv_json(&mut ws))
        .await
        .map_err(|_| MeshError::HandshakeTimeout)??;

    let WireHandshake::ClientAuth {
        client_pubkey: client_pubkey_b64,
        client_nonce: client_nonce_b64,
        client_ts_ms,
        signature: signature_b64,
        pair_token,
        spoke_id: requested_spoke_id,
    } = auth_msg
    else {
        return Err(MeshError::Protocol("expected client_auth"));
    };

    let now_ms = unix_time_ms();
    check_clock_skew(now_ms, client_ts_ms)?;

    let client_pubkey = decode_fixed::<32>(&client_pubkey_b64)
        .map_err(|_| MeshError::AuthFailed("invalid client pubkey encoding"))?;
    let client_nonce = decode_fixed::<32>(&client_nonce_b64)
        .map_err(|_| MeshError::AuthFailed("invalid client nonce encoding"))?;
    let signature_bytes = decode_fixed::<64>(&signature_b64)
        .map_err(|_| MeshError::AuthFailed("invalid client signature encoding"))?;

    let digest = client_auth_digest(
        &server_nonce,
        &client_nonce,
        client_ts_ms,
        &server_pubkey,
        pair_token.as_deref(),
        requested_spoke_id.as_ref().map(SpokeId::as_str),
    );
    verify_ed25519(&client_pubkey, &digest, &signature_bytes)
        .map_err(|_| MeshError::AuthFailed("client signature verification failed"))?;

    let (authenticated_spoke_id, freshly_paired) = match allowlist.lookup(&client_pubkey) {
        Some(existing) => (existing, false),
        None => {
            let Some(raw_token) = pair_token.as_deref() else {
                let _ = timeout(
                    HANDSHAKE_TIMEOUT,
                    send_json(
                        &mut ws,
                        &WireHandshake::ServerAuthAck {
                            ok: false,
                            server_signature: None,
                            spoke_id: None,
                            error: Some("unknown peer".to_string()),
                        },
                    ),
                )
                .await;
                return Err(MeshError::AuthFailed("unknown peer without pair token"));
            };
            let token_id = PairTokenId::parse(raw_token)
                .map_err(|_| MeshError::TokenRejected("malformed pair token"))?;
            let paired_tier = match pair_ledger.consume_once(&token_id, client_pubkey, now_ms) {
                Ok(t) => t,
                Err(err) => {
                    let _ = timeout(
                        HANDSHAKE_TIMEOUT,
                        send_json(
                            &mut ws,
                            &WireHandshake::ServerAuthAck {
                                ok: false,
                                server_signature: None,
                                spoke_id: None,
                                error: Some(err.to_string()),
                            },
                        ),
                    )
                    .await;
                    return Err(err);
                }
            };
            let derived = requested_spoke_id
                .clone()
                .unwrap_or_else(|| derive_paired_spoke_id(&client_pubkey));
            allowlist.insert(client_pubkey, derived.clone());
            let _ = events_tx.send(MeshEvent::PeerPaired {
                spoke_id: derived.clone(),
                pubkey: client_pubkey,
                tier: paired_tier,
                peer_mesh_ip,
            });
            (derived, true)
        }
    };

    let mut pending_tasks = PendingTasksGuard {
        spoke_id: authenticated_spoke_id.clone(),
        slots: HashMap::new(),
    };
    let (cmd_tx, mut cmd_rx) = mpsc::channel(PEER_COMMAND_QUEUE_CAPACITY);
    let conn_id = peer_router.register(authenticated_spoke_id.clone(), cmd_tx);
    let _active_peer_guard = ActivePeerGuard::acquire(
        authenticated_spoke_id.clone(),
        conn_id,
        Arc::clone(active_peers),
        peer_router.clone(),
        events_tx.clone(),
        peer_mesh_ip,
        !freshly_paired,
    );

    let server_digest = server_auth_digest(
        &client_nonce,
        &server_nonce,
        server_ts_ms,
        &client_pubkey,
        pair_token.as_deref(),
        requested_spoke_id.as_ref().map(SpokeId::as_str),
    );
    let server_signature = identity.sign(&server_digest);

    timeout(
        HANDSHAKE_TIMEOUT,
        send_json(
            &mut ws,
            &WireHandshake::ServerAuthAck {
                ok: true,
                server_signature: Some(STANDARD.encode(server_signature)),
                spoke_id: Some(authenticated_spoke_id.clone()),
                error: None,
            },
        ),
    )
    .await
    .map_err(|_| MeshError::HandshakeTimeout)??;

    let idle_deadline = tokio::time::sleep(*idle_timeout);
    tokio::pin!(idle_deadline);

    loop {
        tokio::select! {
            () = &mut idle_deadline => {
                break;
            }
            Some(cmd) = cmd_rx.recv() => {
                idle_deadline
                    .as_mut()
                    .reset(tokio::time::Instant::now() + *idle_timeout);
                match cmd {
                    PeerCommand::DispatchTask {
                        task_id,
                        request,
                        progress_tx,
                        reply_tx,
                    } => {
                        pending_tasks
                            .slots
                            .retain(|_, slot| !slot.reply_tx.is_closed());
                        if pending_tasks.slots.contains_key(&task_id) {
                            let _ = reply_tx.send(Err(MeshError::Protocol("duplicate task_id")));
                            continue;
                        }
                        let frame = WireRpcResponse::TaskDispatch { task_id, request };
                        match timeout(WRITE_TIMEOUT, send_json(&mut ws, &frame)).await {
                            Ok(Ok(())) => {
                                pending_tasks.slots.insert(
                                    task_id,
                                    PendingTaskSlot {
                                        progress_tx,
                                        reply_tx,
                                    },
                                );
                            }
                            Ok(Err(err)) => {
                                let _ = reply_tx.send(Err(err));
                                break;
                            }
                            Err(_) => {
                                let _ = reply_tx.send(Err(MeshError::Ws("write timed out".to_string())));
                                break;
                            }
                        }
                    }
                    PeerCommand::CancelTask { task_id, reason } => {
                        pending_tasks
                            .slots
                            .retain(|_, slot| !slot.reply_tx.is_closed());
                        let frame = WireRpcResponse::TaskCancel { task_id, reason };
                        timeout(WRITE_TIMEOUT, send_json(&mut ws, &frame))
                            .await
                            .map_err(|_| MeshError::Ws("write timed out".to_string()))??;
                    }
                }
            }
            halt_msg = halt_rx.recv() => {
                match halt_msg {
                    Ok((source, epoch)) => {
                        timeout(
                            WRITE_TIMEOUT,
                            send_json(&mut ws, &WireRpcResponse::HaltBroadcast { source, epoch }),
                        )
                        .await
                        .map_err(|_| MeshError::Ws("write timed out".to_string()))??;
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let snap = latch.snapshot();
                        if snap.halted {
                            if let Some(source) = snap.source {
                                timeout(
                                    WRITE_TIMEOUT,
                                    send_json(
                                        &mut ws,
                                        &WireRpcResponse::HaltBroadcast {
                                            source,
                                            epoch: snap.epoch,
                                        },
                                    ),
                                )
                                .await
                                .map_err(|_| MeshError::Ws("write timed out".to_string()))??;
                            }
                        }
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            next_frame = ws.next() => {
                let Some(frame) = next_frame else {
                    break;
                };
                idle_deadline
                    .as_mut()
                    .reset(tokio::time::Instant::now() + *idle_timeout);
                let msg = frame.map_err(|err| MeshError::Ws(err.to_string()))?;
                let text = match msg {
                    Message::Text(t) => t,
                    Message::Close(_) => break,
                    Message::Ping(p) => {
                        timeout(WRITE_TIMEOUT, ws.send(Message::Pong(p)))
                            .await
                            .map_err(|_| MeshError::Ws("write timed out".to_string()))?
                            .map_err(|err| MeshError::Ws(err.to_string()))?;
                        continue;
                    }
                    _ => continue,
                };

                let request: WireRpcRequest = serde_json::from_str(&text)?;
                let response = match request {
                    WireRpcRequest::Ping { seq, sent_at_ms } => WireRpcResponse::Pong {
                        seq,
                        echoed_at_ms: sent_at_ms,
                    },
                    WireRpcRequest::Heartbeat {
                        spoke_id,
                        uptime_ms,
                        halted,
                    } => {
                        if spoke_id != authenticated_spoke_id {
                            WireRpcResponse::Error {
                                message: format!(
                                    "heartbeat spoke_id {} does not match authenticated peer {}",
                                    spoke_id.as_str(),
                                    authenticated_spoke_id.as_str()
                                ),
                            }
                        } else {
                            let _ = events_tx.send(MeshEvent::Heartbeat {
                                spoke_id,
                                uptime_ms,
                                halted,
                            });
                            WireRpcResponse::HeartbeatAck {
                                server_epoch: latch.snapshot().epoch,
                            }
                        }
                    }
                    WireRpcRequest::HaltImmediate { source, epoch } => {
                        let (state, transitioned) = latch.trip_with_epoch(source, epoch);
                        if transitioned {
                            let _ = events_tx.send(MeshEvent::HaltReceived {
                                epoch: state.epoch,
                                source,
                            });
                        }
                        WireRpcResponse::HaltAck { state }
                    }
                    WireRpcRequest::GetCapabilities => WireRpcResponse::Capabilities {
                        capabilities: MeshCapabilities::basic(
                            *tier,
                            crate::enabled_profile().to_string(),
                        ),
                    },
                    WireRpcRequest::CapabilitiesUpdated { capabilities } => {
                        let _ = events_tx.send(MeshEvent::PeerCapabilitiesUpdated {
                            spoke_id: authenticated_spoke_id.clone(),
                            capabilities,
                        });
                        continue;
                    }
                    WireRpcRequest::UserTakeoverDetected { at_ms } => {
                        let _ = events_tx.send(MeshEvent::PeerUserTakeover {
                            spoke_id: authenticated_spoke_id.clone(),
                            at_ms,
                        });
                        continue;
                    }
                    #[cfg(feature = "secrets")]
                    WireRpcRequest::DeliverMcuLease { lease } => {
                        let now = unix_time_ms();
                        let accepted = lease.has_valid_window() && !lease.is_expired_at(now);
                        WireRpcResponse::LeaseAck { accepted }
                    }
                    WireRpcRequest::TaskProgress { task_id, progress } => {
                        if let Some(slot) = pending_tasks.slots.get(&task_id) {
                            if let Some(tx) = &slot.progress_tx {
                                let _ = tx.try_send(progress.into());
                            }
                        }
                        continue;
                    }
                    WireRpcRequest::TaskResult { task_id, outcome } => {
                        if let Some(slot) = pending_tasks.slots.remove(&task_id) {
                            let decoded = decode_wire_task_outcome(*outcome);
                            let _ = slot.reply_tx.send(decoded);
                        }
                        continue;
                    }
                };
                timeout(WRITE_TIMEOUT, send_json(&mut ws, &response))
                    .await
                    .map_err(|_| MeshError::Ws("write timed out".to_string()))??;
            }
        }
    }

    Ok(())
}

pub struct MeshClientReader {
    ws: SplitStream<WebSocketStream<MaybeTlsStream<TcpStream>>>,
    spoke_id: SpokeId,
    pending_frames: VecDeque<MeshClientFrame>,
}

impl MeshClientReader {
    pub fn spoke_id(&self) -> &SpokeId {
        &self.spoke_id
    }

    pub async fn recv_frame(&mut self) -> Result<MeshClientFrame, MeshError> {
        if let Some(frame) = self.pending_frames.pop_front() {
            return Ok(frame);
        }
        let resp: WireRpcResponse = recv_json(&mut self.ws).await?;
        Ok(wire_response_to_frame(resp))
    }
}

#[derive(Clone)]
pub struct MeshClientTx {
    spoke_id: SpokeId,
    tx: mpsc::Sender<WireRpcRequest>,
}

impl MeshClientTx {
    pub fn spoke_id(&self) -> &SpokeId {
        &self.spoke_id
    }

    pub async fn send_heartbeat(
        &self,
        spoke_id: SpokeId,
        uptime_ms: u64,
        halted: bool,
    ) -> Result<(), MeshError> {
        self.send_request(WireRpcRequest::Heartbeat {
            spoke_id,
            uptime_ms,
            halted,
        })
        .await
    }

    pub async fn send_halt_immediate(
        &self,
        source: HaltSource,
        epoch: u64,
    ) -> Result<(), MeshError> {
        self.send_request(WireRpcRequest::HaltImmediate { source, epoch })
            .await
    }

    pub async fn send_capabilities_updated(
        &self,
        capabilities: MeshCapabilities,
    ) -> Result<(), MeshError> {
        self.send_request(WireRpcRequest::CapabilitiesUpdated { capabilities })
            .await
    }

    pub async fn send_user_takeover(&self, at_ms: u64) -> Result<(), MeshError> {
        self.send_request(WireRpcRequest::UserTakeoverDetected { at_ms })
            .await
    }

    pub async fn send_task_progress(
        &self,
        task_id: TaskId,
        progress: RemoteTaskProgress,
    ) -> Result<(), MeshError> {
        self.send_request(WireRpcRequest::TaskProgress {
            task_id,
            progress: progress.into(),
        })
        .await
    }

    pub async fn send_task_result(
        &self,
        task_id: TaskId,
        outcome: RemoteTaskOutcome,
    ) -> Result<(), MeshError> {
        let encoded = encode_wire_task_outcome(outcome)?;
        self.send_request(WireRpcRequest::TaskResult {
            task_id,
            outcome: Box::new(encoded),
        })
        .await
    }

    async fn send_request(&self, req: WireRpcRequest) -> Result<(), MeshError> {
        self.tx
            .send(req)
            .await
            .map_err(|_| MeshError::Ws("outbound writer closed".to_string()))
    }
}

pub struct MeshClient {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    spoke_id: SpokeId,
    pending_frames: VecDeque<MeshClientFrame>,
}

impl MeshClient {
    pub async fn connect(
        addr: SocketAddr,
        identity: PeerIdentity,
        expected_server_pubkey: Option<[u8; 32]>,
        pair_token: Option<PairTokenId>,
    ) -> Result<Self, MeshError> {
        let (client, _) =
            Self::connect_inner(addr, identity, expected_server_pubkey, pair_token, None).await?;
        Ok(client)
    }

    pub async fn pair_with_invite(
        uri: &PairInviteUri,
        identity: &PeerIdentity,
        spoke_id: SpokeId,
    ) -> Result<(Self, [u8; 32]), MeshError> {
        Self::connect_inner(
            uri.brain_addr.socket_addr(),
            identity.clone(),
            Some(uri.brain_pubkey),
            Some(uri.token_id.clone()),
            Some(spoke_id),
        )
        .await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn pair_with_invite_at(
        uri: &PairInviteUri,
        identity: &PeerIdentity,
        spoke_id: SpokeId,
        connect_addr: SocketAddr,
    ) -> Result<(Self, [u8; 32]), MeshError> {
        Self::connect_inner(
            connect_addr,
            identity.clone(),
            Some(uri.brain_pubkey),
            Some(uri.token_id.clone()),
            Some(spoke_id),
        )
        .await
    }

    pub async fn connect_enrolled(
        brain_addr: MeshBindAddr,
        expected_brain_pubkey: [u8; 32],
        identity: &PeerIdentity,
        spoke_id: SpokeId,
    ) -> Result<Self, MeshError> {
        let (client, _) = Self::connect_inner(
            brain_addr.socket_addr(),
            identity.clone(),
            Some(expected_brain_pubkey),
            None,
            Some(spoke_id),
        )
        .await?;
        Ok(client)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn connect_enrolled_at(
        connect_addr: SocketAddr,
        expected_brain_pubkey: [u8; 32],
        identity: &PeerIdentity,
        spoke_id: SpokeId,
    ) -> Result<Self, MeshError> {
        let (client, _) = Self::connect_inner(
            connect_addr,
            identity.clone(),
            Some(expected_brain_pubkey),
            None,
            Some(spoke_id),
        )
        .await?;
        Ok(client)
    }

    async fn connect_inner(
        addr: SocketAddr,
        identity: PeerIdentity,
        expected_server_pubkey: Option<[u8; 32]>,
        pair_token: Option<PairTokenId>,
        requested_spoke_id: Option<SpokeId>,
    ) -> Result<(Self, [u8; 32]), MeshError> {
        let url = format!("ws://{addr}/mesh");
        let (mut ws, _) = timeout(HANDSHAKE_TIMEOUT, connect_async(url))
            .await
            .map_err(|_| MeshError::HandshakeTimeout)?
            .map_err(|err| MeshError::Ws(err.to_string()))?;

        let hello: WireHandshake = timeout(HANDSHAKE_TIMEOUT, recv_json(&mut ws))
            .await
            .map_err(|_| MeshError::HandshakeTimeout)??;
        let WireHandshake::ServerHello {
            server_pubkey: server_pubkey_b64,
            server_nonce: server_nonce_b64,
            server_ts_ms,
        } = hello
        else {
            return Err(MeshError::Protocol("expected server_hello"));
        };

        let now_ms = unix_time_ms();
        check_clock_skew(now_ms, server_ts_ms)?;

        let server_pubkey = decode_fixed::<32>(&server_pubkey_b64)
            .map_err(|_| MeshError::AuthFailed("invalid server pubkey encoding"))?;
        let server_nonce = decode_fixed::<32>(&server_nonce_b64)
            .map_err(|_| MeshError::AuthFailed("invalid server nonce encoding"))?;

        if let Some(expected) = expected_server_pubkey {
            if server_pubkey != expected {
                return Err(MeshError::AuthFailed("server public key mismatch"));
            }
        }

        let mut client_nonce = [0u8; 32];
        OsRng.fill_bytes(&mut client_nonce);
        let client_ts_ms = unix_time_ms();
        let client_pubkey = identity.public_key_bytes();
        let token_str = pair_token.as_ref().map(PairTokenId::as_str);
        let spoke_str = requested_spoke_id.as_ref().map(SpokeId::as_str);
        let digest = client_auth_digest(
            &server_nonce,
            &client_nonce,
            client_ts_ms,
            &server_pubkey,
            token_str,
            spoke_str,
        );
        let signature = identity.sign(&digest);

        timeout(
            HANDSHAKE_TIMEOUT,
            send_json(
                &mut ws,
                &WireHandshake::ClientAuth {
                    client_pubkey: STANDARD.encode(client_pubkey),
                    client_nonce: STANDARD.encode(client_nonce),
                    client_ts_ms,
                    signature: STANDARD.encode(signature),
                    pair_token: token_str.map(str::to_string),
                    spoke_id: requested_spoke_id.clone(),
                },
            ),
        )
        .await
        .map_err(|_| MeshError::HandshakeTimeout)??;

        let ack: WireHandshake = timeout(HANDSHAKE_TIMEOUT, recv_json(&mut ws))
            .await
            .map_err(|_| MeshError::HandshakeTimeout)??;
        let WireHandshake::ServerAuthAck {
            ok,
            server_signature,
            spoke_id,
            ..
        } = ack
        else {
            return Err(MeshError::Protocol("expected server_auth_ack"));
        };

        if !ok {
            return Err(MeshError::AuthFailed("server rejected peer"));
        }

        let server_sig_b64 = server_signature
            .ok_or(MeshError::AuthFailed("missing server signature"))?;
        let server_sig = decode_fixed::<64>(&server_sig_b64)
            .map_err(|_| MeshError::AuthFailed("invalid server signature encoding"))?;
        let server_digest = server_auth_digest(
            &client_nonce,
            &server_nonce,
            server_ts_ms,
            &client_pubkey,
            token_str,
            spoke_str,
        );
        verify_ed25519(&server_pubkey, &server_digest, &server_sig)
            .map_err(|_| MeshError::AuthFailed("server signature verification failed"))?;

        let spoke_id = spoke_id.ok_or(MeshError::AuthFailed("missing assigned spoke_id"))?;
        Ok((
            Self {
                ws,
                spoke_id,
                pending_frames: VecDeque::new(),
            },
            server_pubkey,
        ))
    }

    pub fn spoke_id(&self) -> &SpokeId {
        &self.spoke_id
    }

    pub fn split(self) -> (MeshClientReader, MeshClientTx) {
        let (mut sink, stream) = self.ws.split();
        let (tx, mut rx) = mpsc::channel::<WireRpcRequest>(CLIENT_TX_QUEUE_CAPACITY);
        tokio::spawn(async move {
            let mut write_failed = false;
            while let Some(req) = rx.recv().await {
                let sent = timeout(WRITE_TIMEOUT, send_json(&mut sink, &req)).await;
                if !matches!(sent, Ok(Ok(()))) {
                    write_failed = true;
                    break;
                }
            }
            drop(rx);
            if !write_failed {
                let _ = timeout(WRITE_TIMEOUT, sink.close()).await;
            }
        });
        (
            MeshClientReader {
                ws: stream,
                spoke_id: self.spoke_id.clone(),
                pending_frames: self.pending_frames,
            },
            MeshClientTx {
                spoke_id: self.spoke_id,
                tx,
            },
        )
    }

    pub async fn send_heartbeat(
        &mut self,
        spoke_id: SpokeId,
        uptime_ms: u64,
        halted: bool,
    ) -> Result<(), MeshError> {
        send_json(
            &mut self.ws,
            &WireRpcRequest::Heartbeat {
                spoke_id,
                uptime_ms,
                halted,
            },
        )
        .await
    }

    pub async fn send_task_progress(
        &mut self,
        task_id: TaskId,
        progress: RemoteTaskProgress,
    ) -> Result<(), MeshError> {
        send_json(
            &mut self.ws,
            &WireRpcRequest::TaskProgress {
                task_id,
                progress: progress.into(),
            },
        )
        .await
    }

    pub async fn send_task_result(
        &mut self,
        task_id: TaskId,
        outcome: RemoteTaskOutcome,
    ) -> Result<(), MeshError> {
        let encoded = encode_wire_task_outcome(outcome)?;
        send_json(
            &mut self.ws,
            &WireRpcRequest::TaskResult {
                task_id,
                outcome: Box::new(encoded),
            },
        )
        .await
    }

    pub async fn recv_frame(&mut self) -> Result<MeshClientFrame, MeshError> {
        if let Some(frame) = self.pending_frames.pop_front() {
            return Ok(frame);
        }
        let resp: WireRpcResponse = recv_json(&mut self.ws).await?;
        Ok(wire_response_to_frame(resp))
    }

    async fn recv_non_broadcast(&mut self) -> Result<MeshClientFrame, MeshError> {
        timeout(RPC_TIMEOUT, async {
            loop {
                let resp: WireRpcResponse = recv_json(&mut self.ws).await?;
                let frame = wire_response_to_frame(resp);
                if matches!(
                    frame,
                    MeshClientFrame::HaltImmediate { .. }
                        | MeshClientFrame::TaskDispatch { .. }
                        | MeshClientFrame::TaskCancel { .. }
                ) {
                    self.pending_frames.push_back(frame);
                    continue;
                }
                if let MeshClientFrame::Error { message } = frame {
                    return Err(MeshError::RemoteError(message));
                }
                return Ok(frame);
            }
        })
        .await
        .map_err(|_| MeshError::Protocol("rpc timed out"))?
    }

    pub async fn ping(&mut self, seq: u64) -> Result<u64, MeshError> {
        let sent_at_ms = unix_time_ms();
        send_json(&mut self.ws, &WireRpcRequest::Ping { seq, sent_at_ms }).await?;
        match self.recv_non_broadcast().await? {
            MeshClientFrame::Pong {
                seq: echoed_seq,
                echoed_at_ms,
            } if echoed_seq == seq => Ok(echoed_at_ms),
            _ => Err(MeshError::Protocol("expected matching pong")),
        }
    }

    pub async fn heartbeat(
        &mut self,
        spoke_id: SpokeId,
        uptime_ms: u64,
        halted: bool,
    ) -> Result<u64, MeshError> {
        self.send_heartbeat(spoke_id, uptime_ms, halted).await?;
        match self.recv_non_broadcast().await? {
            MeshClientFrame::HeartbeatAck { server_epoch } => Ok(server_epoch),
            _ => Err(MeshError::Protocol("expected heartbeat_ack")),
        }
    }

    pub async fn halt_immediate(
        &mut self,
        source: HaltSource,
        epoch: u64,
    ) -> Result<KillSwitchState, MeshError> {
        send_json(&mut self.ws, &WireRpcRequest::HaltImmediate { source, epoch }).await?;
        match self.recv_non_broadcast().await? {
            MeshClientFrame::HaltAck { state } => Ok(state),
            _ => Err(MeshError::Protocol("expected halt_ack")),
        }
    }

    pub async fn get_capabilities(&mut self) -> Result<MeshCapabilities, MeshError> {
        send_json(&mut self.ws, &WireRpcRequest::GetCapabilities).await?;
        match self.recv_non_broadcast().await? {
            MeshClientFrame::Capabilities { capabilities } => Ok(capabilities),
            _ => Err(MeshError::Protocol("expected capabilities")),
        }
    }

    #[cfg(feature = "secrets")]
    pub async fn deliver_mcu_lease(
        &mut self,
        lease: EncryptedEphemeralLease,
    ) -> Result<bool, MeshError> {
        send_json(&mut self.ws, &WireRpcRequest::DeliverMcuLease { lease }).await?;
        match self.recv_non_broadcast().await? {
            MeshClientFrame::LeaseAck { accepted } => Ok(accepted),
            _ => Err(MeshError::Protocol("expected lease_ack")),
        }
    }
}

pub async fn probe_route_candidates(
    local_target: Option<(&str, u16)>,
    mesh_addr: Option<MeshBindAddr>,
    bridge_spoke: Option<SpokeId>,
    policy: RoutePolicy,
    tier: DeviceTier,
    connect_timeout: Duration,
) -> ResolvedRoute {
    let local_rtt_ms = match local_target {
        Some((host, port)) => tcp_probe_rtt_ms(&format!("{host}:{port}"), connect_timeout).await,
        None => None,
    };
    let mesh_rtt_ms = match mesh_addr {
        Some(addr) => tcp_probe_rtt_ms(&addr.socket_addr().to_string(), connect_timeout).await,
        None => None,
    };

    let probes = RouteProbeState {
        mesh_addr: mesh_addr.filter(|_| mesh_rtt_ms.is_some()),
        mesh_rtt_ms,
        local_host: local_target
            .filter(|_| local_rtt_ms.is_some())
            .map(|(host, _)| host.to_string()),
        local_rtt_ms,
        bridge_spoke,
    };
    resolve_route(tier, policy, &probes)
}

async fn tcp_probe_rtt_ms(target: &str, connect_timeout: Duration) -> Option<u16> {
    let start = Instant::now();
    let stream = timeout(connect_timeout, TcpStream::connect(target))
        .await
        .ok()?
        .ok()?;
    drop(stream);
    Some(u16::try_from(start.elapsed().as_millis()).unwrap_or(u16::MAX))
}

fn check_clock_skew(now_ms: u64, peer_ts_ms: u64) -> Result<(), MeshError> {
    let skew_ms = now_ms.abs_diff(peer_ts_ms);
    if skew_ms > MAX_CLOCK_SKEW_MS {
        return Err(MeshError::ClockSkew {
            skew_ms,
            max_ms: MAX_CLOCK_SKEW_MS,
        });
    }
    Ok(())
}

fn update_optional_str(hasher: &mut Sha256, value: Option<&str>) {
    match value {
        Some(s) => {
            hasher.update([1u8]);
            hasher.update((s.len() as u64).to_be_bytes());
            hasher.update(s.as_bytes());
        }
        None => hasher.update([0u8]),
    }
}

fn client_auth_digest(
    server_nonce: &[u8; 32],
    client_nonce: &[u8; 32],
    client_ts_ms: u64,
    server_pubkey: &[u8; 32],
    pair_token: Option<&str>,
    requested_spoke_id: Option<&str>,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(CLIENT_SIG_DOMAIN);
    hasher.update(server_nonce);
    hasher.update(client_nonce);
    hasher.update(client_ts_ms.to_be_bytes());
    hasher.update(server_pubkey);
    update_optional_str(&mut hasher, pair_token);
    update_optional_str(&mut hasher, requested_spoke_id);
    let mut out = [0u8; 32];
    out.copy_from_slice(&hasher.finalize());
    out
}

fn server_auth_digest(
    client_nonce: &[u8; 32],
    server_nonce: &[u8; 32],
    server_ts_ms: u64,
    client_pubkey: &[u8; 32],
    pair_token: Option<&str>,
    requested_spoke_id: Option<&str>,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(SERVER_SIG_DOMAIN);
    hasher.update(client_nonce);
    hasher.update(server_nonce);
    hasher.update(server_ts_ms.to_be_bytes());
    hasher.update(client_pubkey);
    update_optional_str(&mut hasher, pair_token);
    update_optional_str(&mut hasher, requested_spoke_id);
    let mut out = [0u8; 32];
    out.copy_from_slice(&hasher.finalize());
    out
}

fn verify_ed25519(pubkey: &[u8; 32], msg: &[u8], sig: &[u8; 64]) -> Result<(), ()> {
    let key = VerifyingKey::from_bytes(pubkey).map_err(|_| ())?;
    let signature = Signature::from_bytes(sig);
    key.verify(msg, &signature).map_err(|_| ())
}

fn derive_paired_spoke_id(pubkey: &[u8; 32]) -> SpokeId {
    let mut hasher = Sha256::new();
    hasher.update(pubkey);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(12);
    for byte in &digest[..6] {
        hex.push_str(&format!("{byte:02x}"));
    }
    SpokeId::parse(&format!("peer-{hex}")).expect("derived spoke id is valid")
}

fn decode_fixed<const N: usize>(encoded: &str) -> Result<[u8; N], ()> {
    let bytes = STANDARD.decode(encoded).map_err(|_| ())?;
    bytes.try_into().map_err(|_| ())
}

fn wire_response_to_frame(resp: WireRpcResponse) -> MeshClientFrame {
    match resp {
        WireRpcResponse::Pong { seq, echoed_at_ms } => MeshClientFrame::Pong { seq, echoed_at_ms },
        WireRpcResponse::HeartbeatAck { server_epoch } => {
            MeshClientFrame::HeartbeatAck { server_epoch }
        }
        WireRpcResponse::HaltAck { state } => MeshClientFrame::HaltAck { state },
        WireRpcResponse::HaltBroadcast { source, epoch } => {
            MeshClientFrame::HaltImmediate { source, epoch }
        }
        WireRpcResponse::TaskDispatch { task_id, request } => MeshClientFrame::TaskDispatch {
            task_id,
            request: request.into(),
        },
        WireRpcResponse::TaskCancel { task_id, reason } => {
            MeshClientFrame::TaskCancel { task_id, reason }
        }
        WireRpcResponse::Capabilities { capabilities } => {
            MeshClientFrame::Capabilities { capabilities }
        }
        #[cfg(feature = "secrets")]
        WireRpcResponse::LeaseAck { accepted } => MeshClientFrame::LeaseAck { accepted },
        WireRpcResponse::Error { message } => MeshClientFrame::Error { message },
    }
}

const HEX_CHARS: [char; 16] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f',
];

pub fn encode_pubkey_hex(bytes: &[u8; 32]) -> String {
    encode_hex(bytes)
}

pub fn decode_pubkey_hex(raw: &str) -> Result<[u8; 32], MeshError> {
    decode_hex_32(raw).map_err(|_| MeshError::AuthFailed("invalid pubkey hex encoding"))
}

fn encode_hex(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for byte in bytes {
        out.push(HEX_CHARS[(byte >> 4) as usize]);
        out.push(HEX_CHARS[(byte & 0x0f) as usize]);
    }
    out
}

fn encode_hex_zeroizing(bytes: &[u8; 32]) -> Zeroizing<String> {
    let mut out = Zeroizing::new(String::with_capacity(64));
    for byte in bytes {
        out.push(HEX_CHARS[(byte >> 4) as usize]);
        out.push(HEX_CHARS[(byte & 0x0f) as usize]);
    }
    out
}

fn decode_hex_32(raw: &str) -> Result<[u8; 32], ()> {
    if raw.len() != 64 {
        return Err(());
    }
    let mut out = [0u8; 32];
    let bytes = raw.as_bytes();
    for i in 0..32 {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8, ()> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(()),
    }
}

async fn send_json<S, T>(stream: &mut S, value: &T) -> Result<(), MeshError>
where
    S: SinkExt<Message> + Unpin,
    S::Error: std::fmt::Display,
    T: Serialize,
{
    let text = serde_json::to_string(value)?;
    stream
        .send(Message::Text(text.into()))
        .await
        .map_err(|err| MeshError::Ws(err.to_string()))
}

async fn recv_json<S, T>(stream: &mut S) -> Result<T, MeshError>
where
    S: StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
    T: for<'de> Deserialize<'de>,
{
    loop {
        let Some(frame) = stream.next().await else {
            return Err(MeshError::Ws("connection closed".to_string()));
        };
        let msg = frame.map_err(|err| MeshError::Ws(err.to_string()))?;
        match msg {
            Message::Text(text) => return Ok(serde_json::from_str(&text)?),
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Close(_) => return Err(MeshError::Ws("connection closed".to_string())),
            _ => return Err(MeshError::Protocol("expected text frame")),
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn peer_router_stale_conn_id_does_not_evict_newer_sender() {
        let router = PeerRouter::default();
        let spoke_id = SpokeId::parse("node2-mac").expect("spoke id");
        let (tx_old, mut rx_old) = mpsc::channel(4);
        let (tx_new, mut rx_new) = mpsc::channel(4);

        let conn_old = router.register(spoke_id.clone(), tx_old);
        let conn_new = router.register(spoke_id.clone(), tx_new);
        assert!(conn_new > conn_old);

        router.remove_if_current(&spoke_id, conn_old);
        let current = router
            .sender_for(&spoke_id)
            .expect("newer connection must remain registered");
        current
            .send(PeerCommand::CancelTask {
                task_id: TaskId(9),
                reason: "check".to_string(),
            })
            .await
            .expect("send to newer connection");
        assert!(rx_old.try_recv().is_err());
        assert!(matches!(
            rx_new.try_recv(),
            Ok(PeerCommand::CancelTask {
                task_id: TaskId(9),
                ..
            })
        ));

        router.remove_if_current(&spoke_id, conn_new);
        assert!(router.sender_for(&spoke_id).is_none());
    }

    #[test]
    fn screen_frame_wire_codec_enforces_size_dimensions_and_sha256() {
        let good_bytes = vec![0xffu8, 0xd8, 0xff, 0xd9];
        let good_sha = sha256_bytes(&good_bytes);
        let encoded = encode_wire_task_outcome(RemoteTaskOutcome::ScreenCaptured {
            app_name: "Ghostty".to_string(),
            bundle_id: None,
            window_title: "term".to_string(),
            width: RedactedFrame::MAX_WIDTH,
            height: RedactedFrame::MAX_HEIGHT,
            jpeg_bytes: good_bytes.clone(),
            frame_sha256: good_sha,
            captured_at_ms: 100,
        })
        .expect("valid frame encodes");
        let decoded = decode_wire_task_outcome(encoded).expect("valid frame decodes");
        assert!(matches!(decoded, RemoteTaskOutcome::ScreenCaptured { .. }));

        let oversized_bytes = vec![0u8; MAX_SCREEN_FRAME_WIRE_BYTES + 1];
        let oversized_sha = sha256_bytes(&oversized_bytes);
        let err = encode_wire_task_outcome(RemoteTaskOutcome::ScreenCaptured {
            app_name: "Ghostty".to_string(),
            bundle_id: None,
            window_title: "term".to_string(),
            width: 960,
            height: 540,
            jpeg_bytes: oversized_bytes,
            frame_sha256: oversized_sha,
            captured_at_ms: 100,
        })
        .err()
        .expect("oversized frame must fail encode");
        assert!(matches!(err, MeshError::FrameTooLarge { .. }));

        let bad_b64_err = decode_wire_task_outcome(WireTaskOutcome::ScreenCaptured {
            app_name: "Ghostty".to_string(),
            bundle_id: None,
            window_title: "term".to_string(),
            width: 960,
            height: 540,
            jpeg_b64: "A".repeat(MAX_SCREEN_FRAME_BASE64_LEN + 4),
            frame_sha256_hex: encode_hex(&good_sha),
            captured_at_ms: 100,
        })
        .expect_err("oversized base64 must fail decode");
        assert!(matches!(bad_b64_err, MeshError::FrameTooLarge { .. }));

        let bad_dims_err = decode_wire_task_outcome(WireTaskOutcome::ScreenCaptured {
            app_name: "Ghostty".to_string(),
            bundle_id: None,
            window_title: "term".to_string(),
            width: RedactedFrame::MAX_WIDTH + 1,
            height: RedactedFrame::MAX_HEIGHT,
            jpeg_b64: STANDARD.encode(&good_bytes),
            frame_sha256_hex: encode_hex(&good_sha),
            captured_at_ms: 100,
        })
        .expect_err("oversized dimensions must fail decode");
        assert!(matches!(bad_dims_err, MeshError::Protocol(_)));

        let bad_sha_err = decode_wire_task_outcome(WireTaskOutcome::ScreenCaptured {
            app_name: "Ghostty".to_string(),
            bundle_id: None,
            window_title: "term".to_string(),
            width: 960,
            height: 540,
            jpeg_b64: STANDARD.encode(&good_bytes),
            frame_sha256_hex: encode_hex(&[0u8; 32]),
            captured_at_ms: 100,
        })
        .expect_err("sha mismatch must fail decode");
        assert!(matches!(bad_sha_err, MeshError::Protocol(_)));
    }

    #[test]
    fn mesh_capabilities_deserializes_legacy_json_with_defaults() {
        let legacy = r#"{ "tier": "tier_b_edge_sbc", "profile": "edge" }"#;
        let caps: MeshCapabilities =
            serde_json::from_str(legacy).expect("legacy capabilities must deserialize");
        assert_eq!(caps.tier, DeviceTier::TierBEdgeSbc);
        assert_eq!(caps.profile, "edge");
        assert!(caps.window_system.is_none());
        assert!(caps.session_boot_id.is_none());
        assert!(caps.displays.is_empty());
        assert!(!caps.can_capture_screen);
        assert!(!caps.can_inject_input);
        assert!(!caps.can_render_overlay);
        assert!(caps.keyboard_layout.is_none());
    }
}
