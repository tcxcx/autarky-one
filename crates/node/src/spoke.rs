use anyhow::{bail, Context, Result};
use autarky_core::{
    DeviceTier, FleetId, FleetIntent, KillSwitchLatch, MeshBindAddr, PairInviteUri, SpokeId,
    TaskId,
};
#[cfg(feature = "spoke")]
use autarky_core::HaltSource;
use autarky_runtime::fs_util::atomic_write_private;
use autarky_runtime::mcu::McuBridge;
use autarky_runtime::mesh::{
    decode_pubkey_hex, encode_pubkey_hex, MeshCapabilities, MeshClient, MeshClientFrame, MeshError,
    PeerIdentity, RemoteTaskOutcome, RemoteTaskProgress, RemoteTaskRequest,
};
#[cfg(feature = "spoke")]
use autarky_core::{ActionError, BlockedAppSet, SecretRedactor};
#[cfg(all(feature = "spoke", any(target_os = "macos", target_os = "windows")))]
use autarky_core::PermissionState;
#[cfg(feature = "spoke")]
use autarky_runtime::desktop::{default_platform_stack, unix_time_ms, SpokeDesktopSession};
#[cfg(all(feature = "spoke", target_os = "macos"))]
use autarky_runtime::desktop::macos::MacOsTakeoverMonitor;
#[cfg(all(feature = "spoke", target_os = "windows"))]
use autarky_runtime::desktop::WindowsTakeoverMonitor;
#[cfg(feature = "spoke")]
use autarky_runtime::orca::{AgentProvider, OrcaProvider, OrcaProviderConfig};
#[cfg(feature = "spoke")]
use autarky_runtime::screen::{
    capture_redacted_local_frame, FrameCapturer, LocalScreenCaptureOutcome, MacOsScreenCapturer,
    MacOsWindowInspector, WindowInspector,
};
#[cfg(feature = "spoke")]
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
#[cfg(feature = "spoke")]
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::Future;
#[cfg(any(test, feature = "test-support"))]
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
#[cfg(feature = "spoke")]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "spoke")]
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

const SPOKE_IDENTITY_FILE: &str = "spoke-identity.key";
const SPOKE_ENROLLMENT_FILE: &str = "brain-enrollment.json";
const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_secs(1);
const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(30);
const SPOKE_MCU_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrainEnrollment {
    pub brain_addr: String,
    pub brain_pubkey_hex: String,
    pub spoke_id: String,
    #[serde(default)]
    pub fleet_id: Option<String>,
}

impl BrainEnrollment {
    fn from_parts(
        brain_addr: MeshBindAddr,
        brain_pubkey: &[u8; 32],
        spoke_id: &SpokeId,
        fleet_id: &FleetId,
    ) -> Self {
        Self {
            brain_addr: brain_addr.socket_addr().to_string(),
            brain_pubkey_hex: encode_pubkey_hex(brain_pubkey),
            spoke_id: spoke_id.as_str().to_string(),
            fleet_id: (!fleet_id.is_default()).then(|| fleet_id.as_str().to_string()),
        }
    }

    fn parse_parts(&self) -> Result<(MeshBindAddr, [u8; 32], SpokeId, FleetId)> {
        let brain_addr = MeshBindAddr::parse(&self.brain_addr)
            .with_context(|| format!("invalid enrollment brainAddr {:?}", self.brain_addr))?;
        let brain_pubkey = decode_pubkey_hex(&self.brain_pubkey_hex)
            .context("invalid enrollment brainPubkeyHex")?;
        let spoke_id = SpokeId::parse(&self.spoke_id)
            .with_context(|| format!("invalid enrollment spokeId {:?}", self.spoke_id))?;
        let fleet_id = match self.fleet_id.as_deref() {
            Some(raw) => FleetId::parse(raw)
                .with_context(|| format!("invalid enrollment fleetId {raw:?}"))?,
            None => FleetId::default_fleet(),
        };
        Ok((brain_addr, brain_pubkey, spoke_id, fleet_id))
    }
}

fn save_enrollment(state_dir: &Path, enrollment: &BrainEnrollment) -> Result<()> {
    let path = state_dir.join(SPOKE_ENROLLMENT_FILE);
    let body = serde_json::to_vec_pretty(enrollment).context("serialize brain enrollment")?;
    atomic_write_private(&path, &body)
        .with_context(|| format!("save brain enrollment {}", path.display()))?;
    Ok(())
}

fn load_enrollment(state_dir: &Path) -> Result<BrainEnrollment> {
    let path = state_dir.join(SPOKE_ENROLLMENT_FILE);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            bail!(
                "spoke is not enrolled (missing {}); run `autarky-one spoke join <pair-uri>` first",
                path.display()
            );
        }
        Err(err) => {
            return Err(err).with_context(|| format!("stat enrollment {}", path.display()));
        }
    };
    if meta.file_type().is_symlink() {
        bail!("refusing to read symlinked enrollment {}", path.display());
    }
    let raw = std::fs::read_to_string(&path)
        .with_context(|| format!("read enrollment {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("parse enrollment {}", path.display()))
}

fn derive_spoke_id_from_pubkey(pubkey: &[u8; 32]) -> SpokeId {
    const HEX: [char; 16] = [
        '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f',
    ];
    let mut id = String::with_capacity(14);
    id.push_str("spoke-");
    for &b in &pubkey[..4] {
        id.push(HEX[(b >> 4) as usize]);
        id.push(HEX[(b & 0x0f) as usize]);
    }
    SpokeId::parse(&id).expect("derived spoke id is valid")
}

fn sanitize_spoke_id(raw: &str) -> Option<SpokeId> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let stripped = trimmed.strip_suffix(".local").unwrap_or(&trimmed);
    let mut out = String::with_capacity(stripped.len().min(63));
    let mut prev_dash = true;
    for byte in stripped.bytes() {
        if byte.is_ascii_lowercase() || byte.is_ascii_digit() {
            out.push(byte as char);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 63 {
            break;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    SpokeId::parse(&out).ok()
}

fn default_spoke_id(pubkey: &[u8; 32]) -> SpokeId {
    if let Some(host) = std::env::var_os("HOSTNAME") {
        if let Some(id) = sanitize_spoke_id(&host.to_string_lossy()) {
            return id;
        }
    }
    if let Ok(out) = std::process::Command::new("hostname").output() {
        if out.status.success() {
            if let Some(id) = sanitize_spoke_id(&String::from_utf8_lossy(&out.stdout)) {
                return id;
            }
        }
    }
    derive_spoke_id_from_pubkey(pubkey)
}

fn prepare_spoke_join(
    spoke_id_override: Option<String>,
    state_dir: &Path,
) -> Result<(PeerIdentity, SpokeId)> {
    let identity_path = state_dir.join(SPOKE_IDENTITY_FILE);
    let identity = PeerIdentity::load_or_generate(&identity_path)
        .with_context(|| format!("load or generate {}", identity_path.display()))?;
    let spoke_id = match spoke_id_override {
        Some(raw) => SpokeId::parse(&raw).context("parse --spoke-id")?,
        None => default_spoke_id(&identity.public_key_bytes()),
    };
    Ok((identity, spoke_id))
}

#[derive(Clone, Default)]
pub struct SpokeRuntimeHooks {
    #[cfg(feature = "spoke")]
    pub screen_inspector: Option<Arc<dyn WindowInspector>>,
    #[cfg(feature = "spoke")]
    pub screen_capturer: Option<Arc<dyn FrameCapturer>>,
    #[cfg(feature = "spoke")]
    pub desktop_session: Option<Arc<SpokeDesktopSession>>,
    #[cfg(any(test, feature = "test-support"))]
    pub intent_delay: Option<Duration>,
}

struct ReconnectSpec {
    brain_addr: MeshBindAddr,
    #[cfg(any(test, feature = "test-support"))]
    connect_override: Option<SocketAddr>,
    brain_pubkey: [u8; 32],
    identity: PeerIdentity,
    spoke_id: SpokeId,
    fleet_id: FleetId,
    device_tier: DeviceTier,
    initial_backoff: Duration,
    max_backoff: Duration,
    hooks: SpokeRuntimeHooks,
}

fn default_device_tier_for_profile() -> DeviceTier {
    if cfg!(feature = "spoke") {
        DeviceTier::TierACompute
    } else {
        DeviceTier::TierBEdgeSbc
    }
}

async fn reconnect_enrolled(spec: &ReconnectSpec) -> Result<MeshClient, MeshError> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(addr) = spec.connect_override {
        return MeshClient::connect_enrolled_at(
            addr,
            spec.brain_pubkey,
            &spec.identity,
            spec.spoke_id.clone(),
        )
        .await;
    }
    MeshClient::connect_enrolled(
        spec.brain_addr,
        spec.brain_pubkey,
        &spec.identity,
        spec.spoke_id.clone(),
    )
    .await
}

pub async fn run_spoke_join(
    uri: &str,
    spoke_id: Option<String>,
    fleet_id_override: Option<FleetId>,
    state_dir: Option<PathBuf>,
    heartbeat_secs: u64,
) -> Result<()> {
    let invite = PairInviteUri::parse(uri).context("parse pair invite URI")?;
    let fleet_id = fleet_id_override
        .or_else(|| invite.fleet.clone())
        .unwrap_or_else(FleetId::default_fleet);
    let dir = crate::resolve_fleet_state_dir(&fleet_id, state_dir);
    let (identity, spoke_id) = prepare_spoke_join(spoke_id, &dir)?;
    let (client, brain_pubkey) = MeshClient::pair_with_invite(&invite, &identity, spoke_id)
        .await
        .context("pair with brain over mesh")?;
    let spec = ReconnectSpec {
        brain_addr: invite.brain_addr,
        #[cfg(any(test, feature = "test-support"))]
        connect_override: None,
        brain_pubkey,
        identity,
        spoke_id: client.spoke_id().clone(),
        fleet_id: fleet_id.clone(),
        device_tier: invite.tier,
        initial_backoff: DEFAULT_INITIAL_BACKOFF,
        max_backoff: DEFAULT_MAX_BACKOFF,
        hooks: SpokeRuntimeHooks::default(),
    };
    persist_enrollment(&dir, &spec)?;
    println!(
        "paired spoke id={} fleet={} brain={}",
        client.spoke_id().as_str(),
        fleet_id.as_str(),
        invite.brain_addr.socket_addr()
    );
    run_connected_spoke_loop(Some(client), spec, heartbeat_secs, crate::shutdown_signal()).await
}

pub async fn run_spoke_connect(
    fleet_id_override: Option<FleetId>,
    state_dir: Option<PathBuf>,
    heartbeat_secs: u64,
) -> Result<()> {
    let target_fleet = fleet_id_override.unwrap_or_else(FleetId::default_fleet);
    let dir = crate::resolve_fleet_state_dir(&target_fleet, state_dir);
    let enrollment = load_enrollment(&dir)?;
    let (brain_addr, brain_pubkey, spoke_id, enrolled_fleet) = enrollment.parse_parts()?;
    let identity_path = dir.join(SPOKE_IDENTITY_FILE);
    let identity = PeerIdentity::load(&identity_path)
        .with_context(|| format!("load enrolled spoke identity {}", identity_path.display()))?;
    let spec = ReconnectSpec {
        brain_addr,
        #[cfg(any(test, feature = "test-support"))]
        connect_override: None,
        brain_pubkey,
        identity,
        spoke_id,
        fleet_id: enrolled_fleet,
        device_tier: default_device_tier_for_profile(),
        initial_backoff: DEFAULT_INITIAL_BACKOFF,
        max_backoff: DEFAULT_MAX_BACKOFF,
        hooks: SpokeRuntimeHooks::default(),
    };
    run_connected_spoke_loop(None, spec, heartbeat_secs, crate::shutdown_signal()).await
}

#[cfg(any(test, feature = "test-support"))]
pub struct TestReconnectOptions {
    pub connect_override: SocketAddr,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub hooks: SpokeRuntimeHooks,
}

#[cfg(any(test, feature = "test-support"))]
pub async fn run_spoke_join_with_options_for_tests<F>(
    uri: &str,
    spoke_id: Option<String>,
    state_dir: PathBuf,
    heartbeat_secs: u64,
    options: TestReconnectOptions,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()>,
{
    let invite = PairInviteUri::parse(uri).context("parse pair invite URI")?;
    let fleet_id = invite.fleet.clone().unwrap_or_else(FleetId::default_fleet);
    let (identity, spoke_id) = prepare_spoke_join(spoke_id, &state_dir)?;
    let (client, brain_pubkey) =
        MeshClient::pair_with_invite_at(&invite, &identity, spoke_id, options.connect_override)
            .await
            .context("pair with brain over mesh override")?;
    let spec = ReconnectSpec {
        brain_addr: invite.brain_addr,
        connect_override: Some(options.connect_override),
        brain_pubkey,
        identity,
        spoke_id: client.spoke_id().clone(),
        fleet_id: fleet_id.clone(),
        device_tier: invite.tier,
        initial_backoff: options.initial_backoff,
        max_backoff: options.max_backoff,
        hooks: options.hooks,
    };
    persist_enrollment(&state_dir, &spec)?;
    println!(
        "paired spoke id={} fleet={} brain={}",
        client.spoke_id().as_str(),
        fleet_id.as_str(),
        invite.brain_addr.socket_addr()
    );
    run_connected_spoke_loop(Some(client), spec, heartbeat_secs, shutdown).await
}

fn persist_enrollment(state_dir: &Path, spec: &ReconnectSpec) -> Result<()> {
    let enrollment = BrainEnrollment::from_parts(
        spec.brain_addr,
        &spec.brain_pubkey,
        &spec.spoke_id,
        &spec.fleet_id,
    );
    save_enrollment(state_dir, &enrollment)
}

enum ConnectionExit {
    Shutdown,
    Disconnected(String),
}

async fn wait_for_cancel(cancel_rx: &mut watch::Receiver<bool>) {
    if *cancel_rx.borrow() {
        return;
    }
    while cancel_rx.changed().await.is_ok() {
        if *cancel_rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

async fn wait_for_halt(halt_rx: &mut watch::Receiver<u64>, kill_switch: &KillSwitchLatch) {
    if kill_switch.is_halted() {
        return;
    }
    while halt_rx.changed().await.is_ok() {
        if kill_switch.is_halted() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

#[cfg(feature = "spoke")]
fn build_mesh_capabilities(
    tier: DeviceTier,
    session: Option<&SpokeDesktopSession>,
) -> MeshCapabilities {
    let profile = autarky_runtime::enabled_profile().to_string();
    let Some(session) = session else {
        return MeshCapabilities::basic(tier, profile);
    };
    let snap = session.probe_capabilities();
    MeshCapabilities {
        tier,
        profile,
        window_system: snap.window_system,
        session_boot_id: snap.session_boot_id,
        displays: snap.displays,
        can_capture_screen: snap.can_capture_screen,
        can_inject_input: snap.can_inject_input,
        can_render_overlay: snap.can_render_overlay,
        keyboard_layout: snap.keyboard_layout,
        permissions: snap.permissions,
    }
}

#[cfg(not(feature = "spoke"))]
fn build_mesh_capabilities(tier: DeviceTier, _session: Option<&()>) -> MeshCapabilities {
    MeshCapabilities::basic(tier, autarky_runtime::enabled_profile().to_string())
}

#[cfg(feature = "spoke")]
fn map_desktop_err(err: ActionError) -> RemoteTaskOutcome {
    match err {
        ActionError::Halted => RemoteTaskOutcome::Halted,
        other => RemoteTaskOutcome::Failed {
            error: other.to_string(),
        },
    }
}

async fn execute_spoke_task(
    spoke_id: &SpokeId,
    request: RemoteTaskRequest,
    kill_switch: &KillSwitchLatch,
    started: Instant,
    hooks: &SpokeRuntimeHooks,
    #[cfg(feature = "spoke")] desktop_session: Option<&Arc<SpokeDesktopSession>>,
    #[cfg(not(feature = "spoke"))] _desktop_session: Option<&()>,
    device_tier: DeviceTier,
) -> RemoteTaskOutcome {
    let exec_started = Instant::now();
    if kill_switch.is_halted() {
        return RemoteTaskOutcome::Halted;
    }

    match request {
        RemoteTaskRequest::ExecuteIntent {
            intent,
            instruction,
        } => {
            #[cfg(any(test, feature = "test-support"))]
            if let Some(delay) = hooks.intent_delay {
                tokio::time::sleep(delay).await;
                if kill_switch.is_halted() {
                    return RemoteTaskOutcome::Halted;
                }
            }
            #[cfg(not(any(test, feature = "test-support")))]
            let _ = hooks;

            match intent {
                FleetIntent::StatusSummary => {
                    let uptime_ms =
                        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    let mcu_count = McuBridge::scan_usb_serial_ports().len();
                    let text = format!(
                        "spoke={} profile={} uptime_ms={} halted={} mcu_ports={}",
                        spoke_id.as_str(),
                        autarky_runtime::enabled_profile(),
                        uptime_ms,
                        kill_switch.is_halted(),
                        mcu_count
                    );
                    RemoteTaskOutcome::Summary {
                        text,
                        latency_ms: u32::try_from(exec_started.elapsed().as_millis())
                            .unwrap_or(u32::MAX),
                    }
                }
                FleetIntent::FocusNode => RemoteTaskOutcome::Summary {
                    text: format!("focused {}", spoke_id.as_str()),
                    latency_ms: 0,
                },
                FleetIntent::SyncGit => RemoteTaskOutcome::Unsupported {
                    reason: "sync_git not implemented".to_string(),
                },
                FleetIntent::HaltAutomation => RemoteTaskOutcome::Halted,
                FleetIntent::ScreenTriageActionable => RemoteTaskOutcome::Unsupported {
                    reason: "use capture_screen_for_triage".to_string(),
                },
                FleetIntent::DesktopControl => RemoteTaskOutcome::Unsupported {
                    reason: "desktop_control not implemented".to_string(),
                },
                FleetIntent::CheckTests | FleetIntent::InspectLogs => {
                    #[cfg(feature = "spoke")]
                    {
                        let redactor = SecretRedactor::with_default_blocklist();
                        let scrubbed = redactor.scrub(&instruction);
                        let cfg = OrcaProviderConfig::local_default(spoke_id.clone())
                            .with_redactor(redactor);
                        let provider = OrcaProvider::new(cfg);
                        match provider
                            .execute_intent(intent, Some(spoke_id), &scrubbed)
                            .await
                        {
                            Ok(summary) => RemoteTaskOutcome::Summary {
                                text: summary.as_str().to_string(),
                                latency_ms: u32::try_from(exec_started.elapsed().as_millis())
                                    .unwrap_or(u32::MAX),
                            },
                            Err(err) => RemoteTaskOutcome::Failed {
                                error: err.to_string(),
                            },
                        }
                    }
                    #[cfg(not(feature = "spoke"))]
                    {
                        let _ = instruction;
                        RemoteTaskOutcome::Unsupported {
                            reason: format!(
                                "{} unavailable in {} profile",
                                intent.as_str(),
                                autarky_runtime::enabled_profile()
                            ),
                        }
                    }
                }
            }
        }
        RemoteTaskRequest::CaptureScreenForTriage => {
            #[cfg(feature = "spoke")]
            {
                let inspector: Arc<dyn WindowInspector> = hooks
                    .screen_inspector
                    .clone()
                    .unwrap_or_else(|| Arc::new(MacOsWindowInspector));
                let capturer: Arc<dyn FrameCapturer> = hooks
                    .screen_capturer
                    .clone()
                    .unwrap_or_else(|| Arc::new(MacOsScreenCapturer));
                let redactor = SecretRedactor::with_default_blocklist();
                match capture_redacted_local_frame(
                    inspector.as_ref(),
                    capturer.as_ref(),
                    &BlockedAppSet::security_defaults(),
                    kill_switch,
                    &redactor,
                )
                .await
                {
                    Ok(LocalScreenCaptureOutcome::Blocked {
                        app_name,
                        matched_rule,
                        captured_at_ms,
                    }) => RemoteTaskOutcome::ScreenBlocked {
                        app_name,
                        matched_rule,
                        captured_at_ms,
                    },
                    Ok(LocalScreenCaptureOutcome::Allowed {
                        app_name,
                        bundle_id,
                        window_title,
                        frame,
                    }) => RemoteTaskOutcome::ScreenCaptured {
                        app_name,
                        bundle_id,
                        window_title,
                        width: frame.width(),
                        height: frame.height(),
                        jpeg_bytes: frame.bytes().to_vec(),
                        frame_sha256: frame.sha256(),
                        captured_at_ms: frame.captured_at_ms(),
                    },
                    Err(err) => RemoteTaskOutcome::Failed {
                        error: err.to_string(),
                    },
                }
            }
            #[cfg(not(feature = "spoke"))]
            {
                RemoteTaskOutcome::Unsupported {
                    reason: format!(
                        "screen capture unavailable in {} profile",
                        autarky_runtime::enabled_profile()
                    ),
                }
            }
        }
        RemoteTaskRequest::McuCommand { port, command } => {
            let discovered = tokio::task::spawn_blocking(McuBridge::scan_usb_serial_ports)
                .await
                .unwrap_or_default();
            if !discovered.iter().any(|d| d.port == port) {
                return RemoteTaskOutcome::Failed {
                    error: format!("MCU port not discovered locally: {}", port.as_str()),
                };
            }
            match McuBridge::send_command_to_port(&port, &command, SPOKE_MCU_TIMEOUT).await {
                Ok(telemetry) => RemoteTaskOutcome::Summary {
                    text: format!("{telemetry:?}"),
                    latency_ms: u32::try_from(exec_started.elapsed().as_millis())
                        .unwrap_or(u32::MAX),
                },
                Err(err) => RemoteTaskOutcome::Failed {
                    error: err.to_string(),
                },
            }
        }
        #[cfg(feature = "spoke")]
        RemoteTaskRequest::ProbeCapabilities => match desktop_session {
            Some(session) => RemoteTaskOutcome::CapabilitiesProbed {
                capabilities: build_mesh_capabilities(device_tier, Some(session.as_ref())),
            },
            None => RemoteTaskOutcome::CapabilitiesProbed {
                capabilities: build_mesh_capabilities(device_tier, None),
            },
        },
        #[cfg(feature = "spoke")]
        RemoteTaskRequest::ObserveDisplay {
            target,
            crop,
            max_width,
            max_height,
        } => {
            let Some(session) = desktop_session else {
                return RemoteTaskOutcome::Unsupported {
                    reason: "desktop session unavailable".to_string(),
                };
            };
            match session
                .observe_display(&target, crop, max_width, max_height)
                .await
            {
                Ok(payload) => RemoteTaskOutcome::DesktopObserved {
                    meta: Box::new(payload.meta),
                    jpeg_base64: BASE64_STANDARD.encode(payload.frame.bytes()),
                    visible_windows: payload.visible_windows,
                    focused_private_browsing: payload.focused_private_browsing,
                },
                Err(err) => map_desktop_err(err),
            }
        }
        #[cfg(feature = "spoke")]
        RemoteTaskRequest::InspectFocus { target } => {
            let Some(session) = desktop_session else {
                return RemoteTaskOutcome::Unsupported {
                    reason: "desktop session unavailable".to_string(),
                };
            };
            match session.inspect_focus(&target) {
                Ok(focused) => RemoteTaskOutcome::FocusInspected { focused },
                Err(err) => map_desktop_err(err),
            }
        }
        #[cfg(feature = "spoke")]
        RemoteTaskRequest::ExecuteDesktopAction { target, action } => {
            let Some(session) = desktop_session else {
                return RemoteTaskOutcome::Unsupported {
                    reason: "desktop session unavailable".to_string(),
                };
            };
            match session.execute_action(&target, action).await {
                Ok(result) => RemoteTaskOutcome::DesktopActionCompleted { result },
                Err(err) => map_desktop_err(err),
            }
        }
        #[cfg(feature = "spoke")]
        RemoteTaskRequest::UpdateOverlay { target, command } => {
            let Some(session) = desktop_session else {
                return RemoteTaskOutcome::Unsupported {
                    reason: "desktop session unavailable".to_string(),
                };
            };
            match session.update_overlay(&target, &command) {
                Ok(()) => RemoteTaskOutcome::OverlayUpdated,
                Err(err) => map_desktop_err(err),
            }
        }
        #[cfg(not(feature = "spoke"))]
        RemoteTaskRequest::ProbeCapabilities => RemoteTaskOutcome::CapabilitiesProbed {
            capabilities: build_mesh_capabilities(device_tier, None),
        },
        #[cfg(not(feature = "spoke"))]
        RemoteTaskRequest::ObserveDisplay { .. }
        | RemoteTaskRequest::InspectFocus { .. }
        | RemoteTaskRequest::ExecuteDesktopAction { .. }
        | RemoteTaskRequest::UpdateOverlay { .. } => RemoteTaskOutcome::Unsupported {
            reason: format!(
                "desktop control unavailable in {} profile",
                autarky_runtime::enabled_profile()
            ),
        },
    }
}

#[cfg(feature = "spoke")]
async fn probe_mesh_capabilities_async(
    device_tier: DeviceTier,
    desktop_session: Option<&Arc<SpokeDesktopSession>>,
) -> MeshCapabilities {
    let Some(session) = desktop_session.cloned() else {
        return build_mesh_capabilities(device_tier, None);
    };
    tokio::task::spawn_blocking(move || build_mesh_capabilities(device_tier, Some(session.as_ref())))
        .await
        .unwrap_or_else(|_| build_mesh_capabilities(device_tier, None))
}

#[cfg(not(feature = "spoke"))]
async fn probe_mesh_capabilities_async(
    device_tier: DeviceTier,
    _desktop_session: Option<&()>,
) -> MeshCapabilities {
    build_mesh_capabilities(device_tier, None)
}

struct SpokeConnCtx<'a> {
    kill_switch: &'a KillSwitchLatch,
    started: Instant,
    heartbeat_secs: u64,
    device_tier: DeviceTier,
    hooks: &'a SpokeRuntimeHooks,
    #[cfg(feature = "spoke")]
    desktop_session: Option<&'a Arc<SpokeDesktopSession>>,
    #[cfg(not(feature = "spoke"))]
    desktop_session: Option<&'a ()>,
}

async fn drive_single_connection<F>(
    client: MeshClient,
    ctx: &SpokeConnCtx<'_>,
    shutdown: &mut std::pin::Pin<&mut F>,
) -> ConnectionExit
where
    F: Future<Output = ()>,
{
    let kill_switch = ctx.kill_switch;
    let started = ctx.started;
    let heartbeat_secs = ctx.heartbeat_secs;
    let device_tier = ctx.device_tier;
    let hooks = ctx.hooks;
    let desktop_session = ctx.desktop_session;
    let (mut reader, tx) = client.split();
    let spoke_id = reader.spoke_id().clone();
    let (halt_tx, _) = watch::channel(kill_switch.snapshot().epoch);
    let (done_tx, mut done_rx) = mpsc::channel::<TaskId>(64);
    let mut active_tasks: HashMap<TaskId, watch::Sender<bool>> = HashMap::new();

    let initial_caps = probe_mesh_capabilities_async(device_tier, desktop_session).await;
    if let Err(err) = tx.send_capabilities_updated(initial_caps).await {
        return ConnectionExit::Disconnected(format!("send initial capabilities failed: {err}"));
    }

    #[cfg(feature = "spoke")]
    let last_remote_halt_epoch = Arc::new(AtomicU64::new(kill_switch.snapshot().epoch));
    #[cfg(feature = "spoke")]
    let monitor_task = desktop_session.map(|session| {
        let session_clone = Arc::clone(session);
        let takeover_gen = session.takeover_counter();
        let mut last_takeover = takeover_gen.load(Ordering::Acquire);
        let ks = kill_switch.clone();
        let remote_halt_epoch = Arc::clone(&last_remote_halt_epoch);
        let mut last_local_halt_epoch = ks.snapshot().epoch;
        let mut last_display_gen = autarky_runtime::desktop::display_config_generation();
        let mut pending_display_reprobe_at: Option<tokio::time::Instant> = None;
        let tx_mon = tx.clone();
        tokio::spawn(async move {
            let mut poll = tokio::time::interval(Duration::from_millis(5));
            poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                poll.tick().await;
                let current_takeover = takeover_gen.load(Ordering::Acquire);
                if current_takeover != last_takeover {
                    last_takeover = current_takeover;
                    let _ = session_clone.release_all_held_now();
                    if tx_mon.send_user_takeover(unix_time_ms()).await.is_err() {
                        break;
                    }
                }
                let current_display_gen = autarky_runtime::desktop::display_config_generation();
                if current_display_gen != last_display_gen {
                    last_display_gen = current_display_gen;
                    pending_display_reprobe_at =
                        Some(tokio::time::Instant::now() + Duration::from_millis(150));
                }
                if let Some(deadline) = pending_display_reprobe_at {
                    if tokio::time::Instant::now() >= deadline {
                        pending_display_reprobe_at = None;
                        let caps =
                            probe_mesh_capabilities_async(device_tier, Some(&session_clone)).await;
                        if tx_mon.send_capabilities_updated(caps).await.is_err() {
                            break;
                        }
                    }
                }
                let snap = ks.snapshot();
                if snap.halted && snap.epoch > last_local_halt_epoch {
                    last_local_halt_epoch = snap.epoch;
                    let _ = session_clone.release_all_held_now();
                    if snap.epoch > remote_halt_epoch.load(Ordering::Acquire) {
                        let source = snap.source.unwrap_or(HaltSource::LocalHotkey);
                        if tx_mon
                            .send_halt_immediate(source, snap.epoch)
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                } else {
                    last_local_halt_epoch = snap.epoch;
                }
            }
        })
    });

    let mut ticker = tokio::time::interval(Duration::from_secs(heartbeat_secs.max(1)));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    enum SpokeLoopEvent {
        Shutdown,
        HeartbeatTick,
        TaskDone(TaskId),
        Frame(Result<MeshClientFrame, MeshError>),
    }

    let exit = loop {
        let ev = tokio::select! {
            _ = &mut *shutdown => SpokeLoopEvent::Shutdown,
            _ = ticker.tick() => SpokeLoopEvent::HeartbeatTick,
            Some(done_id) = done_rx.recv() => SpokeLoopEvent::TaskDone(done_id),
            frame = reader.recv_frame() => SpokeLoopEvent::Frame(frame),
        };
        match ev {
            SpokeLoopEvent::Shutdown => break ConnectionExit::Shutdown,
            SpokeLoopEvent::TaskDone(task_id) => {
                active_tasks.remove(&task_id);
            }
            SpokeLoopEvent::HeartbeatTick => {
                let uptime_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                if let Err(err) = tx
                    .send_heartbeat(spoke_id.clone(), uptime_ms, kill_switch.is_halted())
                    .await
                {
                    break ConnectionExit::Disconnected(format!("send heartbeat failed: {err}"));
                }
            }
            SpokeLoopEvent::Frame(Ok(MeshClientFrame::HaltImmediate { source, epoch })) => {
                #[cfg(feature = "spoke")]
                {
                    let prev = last_remote_halt_epoch.load(Ordering::Acquire);
                    if epoch > prev {
                        last_remote_halt_epoch.store(epoch, Ordering::Release);
                    }
                    if let Some(session) = desktop_session {
                        let _ = session.release_all_held_now();
                    }
                }
                let (state, _) = kill_switch.trip_with_epoch(source, epoch);
                let _ = halt_tx.send(state.epoch);
                for cancel_tx in active_tasks.values() {
                    let _ = cancel_tx.send(true);
                }
                eprintln!(
                    "HALT received source={source:?} epoch={} halted={}",
                    state.epoch, state.halted
                );
            }
            SpokeLoopEvent::Frame(Ok(MeshClientFrame::TaskDispatch { task_id, request })) => {
                let (cancel_tx, mut cancel_rx) = watch::channel(false);
                active_tasks.insert(task_id, cancel_tx);
                let mut halt_rx = halt_tx.subscribe();
                let task_tx = tx.clone();
                let task_spoke = spoke_id.clone();
                let task_ks = kill_switch.clone();
                let task_hooks = hooks.clone();
                let task_done = done_tx.clone();
                #[cfg(feature = "spoke")]
                let task_session = desktop_session.cloned();
                #[cfg(not(feature = "spoke"))]
                let task_session: Option<()> = None;
                tokio::spawn(async move {
                    let _ = task_tx
                        .send_task_progress(task_id, RemoteTaskProgress::Started)
                        .await;
                    let outcome = tokio::select! {
                        res = execute_spoke_task(
                            &task_spoke,
                            request,
                            &task_ks,
                            started,
                            &task_hooks,
                            task_session.as_ref(),
                            device_tier,
                        ) => res,
                        _ = wait_for_cancel(&mut cancel_rx) => RemoteTaskOutcome::Cancelled,
                        _ = wait_for_halt(&mut halt_rx, &task_ks) => RemoteTaskOutcome::Halted,
                    };
                    let _ = task_tx.send_task_result(task_id, outcome).await;
                    let _ = task_done.send(task_id).await;
                });
            }
            SpokeLoopEvent::Frame(Ok(MeshClientFrame::TaskCancel { task_id, reason: _ })) => {
                #[cfg(feature = "spoke")]
                if let Some(session) = desktop_session {
                    let _ = session.release_all_held_now();
                }
                if let Some(cancel_tx) = active_tasks.get(&task_id) {
                    let _ = cancel_tx.send(true);
                }
            }
            SpokeLoopEvent::Frame(Ok(MeshClientFrame::Error { message })) => {
                eprintln!("brain mesh error: {message}");
            }
            SpokeLoopEvent::Frame(Ok(_)) => {}
            SpokeLoopEvent::Frame(Err(err)) => {
                break ConnectionExit::Disconnected(err.to_string());
            }
        }
    };

    #[cfg(feature = "spoke")]
    {
        if let Some(task) = monitor_task {
            task.abort();
        }
        if let Some(session) = desktop_session {
            let _ = session.release_all_held_now();
        }
    }

    for cancel_tx in active_tasks.values() {
        let _ = cancel_tx.send(true);
    }
    exit
}

#[cfg(feature = "spoke")]
struct SpokeDesktopInit {
    kill_switch: KillSwitchLatch,
    session: Option<Arc<SpokeDesktopSession>>,
    #[cfg(target_os = "macos")]
    _takeover_monitor: Option<MacOsTakeoverMonitor>,
    #[cfg(target_os = "windows")]
    _takeover_monitor: Option<WindowsTakeoverMonitor>,
}

#[cfg(feature = "spoke")]
fn init_spoke_desktop_session(hooks: &SpokeRuntimeHooks) -> SpokeDesktopInit {
    if let Some(injected) = hooks.desktop_session.clone() {
        return SpokeDesktopInit {
            kill_switch: injected.kill_switch().clone(),
            session: Some(injected),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            _takeover_monitor: None,
        };
    }
    let kill_switch = KillSwitchLatch::new();
    let (obs, act, ov) = default_platform_stack();
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let can_listen_input = obs.probe_permissions().listen_input == PermissionState::Granted;
    let session = Arc::new(SpokeDesktopSession::new(
        obs,
        act,
        ov,
        kill_switch.clone(),
        BlockedAppSet::security_defaults(),
        Arc::new(SecretRedactor::with_default_blocklist()),
    ));
    #[cfg(target_os = "macos")]
    let takeover_monitor = if autarky_runtime::desktop::is_gui_session() && can_listen_input {
        match MacOsTakeoverMonitor::start(session.takeover_counter(), kill_switch.clone()) {
            Ok(mon) => Some(mon),
            Err(err) => {
                eprintln!("takeover monitor disabled: {err}");
                None
            }
        }
    } else {
        None
    };
    #[cfg(target_os = "windows")]
    let takeover_monitor = if autarky_runtime::desktop::is_gui_session() && can_listen_input {
        match WindowsTakeoverMonitor::start(session.takeover_counter(), kill_switch.clone()) {
            Ok(mon) => Some(mon),
            Err(err) => {
                eprintln!("takeover monitor disabled: {err}");
                None
            }
        }
    } else {
        None
    };
    SpokeDesktopInit {
        kill_switch,
        session: Some(session),
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        _takeover_monitor: takeover_monitor,
    }
}

async fn run_connected_spoke_loop<F>(
    initial_client: Option<MeshClient>,
    spec: ReconnectSpec,
    heartbeat_secs: u64,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()>,
{
    #[cfg(feature = "spoke")]
    let SpokeDesktopInit {
        kill_switch,
        session: desktop_session,
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        _takeover_monitor,
    } = {
        let hooks_clone = spec.hooks.clone();
        tokio::task::spawn_blocking(move || init_spoke_desktop_session(&hooks_clone))
            .await
            .expect("init spoke desktop session task")
    };
    #[cfg(not(feature = "spoke"))]
    let kill_switch = KillSwitchLatch::new();
    let started = Instant::now();
    let mut backoff = spec.initial_backoff;
    let mut active_client = initial_client;
    let mut sleep_before_next = active_client.is_some();

    tokio::pin!(shutdown);

    loop {
        let client = match active_client.take() {
            Some(c) => c,
            None => {
                if sleep_before_next {
                    let wait = backoff;
                    backoff = (backoff.saturating_mul(2)).min(spec.max_backoff);
                    tokio::select! {
                        _ = &mut shutdown => {
                            println!("spoke shutting down cleanly");
                            return Ok(());
                        }
                        _ = tokio::time::sleep(wait) => {}
                    }
                }
                sleep_before_next = true;
                let reconnect_res = tokio::select! {
                    _ = &mut shutdown => {
                        println!("spoke shutting down cleanly");
                        return Ok(());
                    }
                    res = reconnect_enrolled(&spec) => res,
                };
                match reconnect_res {
                    Ok(c) => {
                        backoff = spec.initial_backoff;
                        println!(
                            "connected spoke id={} brain={}",
                            c.spoke_id().as_str(),
                            spec.brain_addr.socket_addr()
                        );
                        c
                    }
                    Err(err) => {
                        eprintln!("spoke connect failed: {err}; retrying in {backoff:?}");
                        continue;
                    }
                }
            }
        };

        let conn_ctx = SpokeConnCtx {
            kill_switch: &kill_switch,
            started,
            heartbeat_secs,
            device_tier: spec.device_tier,
            hooks: &spec.hooks,
            #[cfg(feature = "spoke")]
            desktop_session: desktop_session.as_ref(),
            #[cfg(not(feature = "spoke"))]
            desktop_session: None,
        };
        match drive_single_connection(client, &conn_ctx, &mut shutdown).await {
            ConnectionExit::Shutdown => {
                println!("spoke shutting down cleanly");
                return Ok(());
            }
            ConnectionExit::Disconnected(reason) => {
                eprintln!("mesh connection dropped ({reason}); reconnecting");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_spoke_id_normalizes_hostnames_and_rejects_empty() {
        assert_eq!(
            sanitize_spoke_id("node2-mac.local").map(|s| s.as_str().to_string()),
            Some("node2-mac".to_string())
        );
        assert_eq!(
            sanitize_spoke_id("My_Lab Box.local\n").map(|s| s.as_str().to_string()),
            Some("my-lab-box".to_string())
        );
        assert_eq!(sanitize_spoke_id("---"), None);
    }

    #[test]
    fn brain_enrollment_round_trips_with_optional_fleet_id() {
        let brain_addr = MeshBindAddr::parse("100.96.0.2:7421").expect("valid mesh addr");
        let brain_pubkey = [0xab; 32];
        let spoke_id = SpokeId::parse("pi-node").expect("valid spoke id");
        let fleet = FleetId::parse("lab").expect("valid fleet id");
        let enrollment = BrainEnrollment::from_parts(brain_addr, &brain_pubkey, &spoke_id, &fleet);
        let json = serde_json::to_string(&enrollment).expect("serialize");
        let parsed: BrainEnrollment = serde_json::from_str(&json).expect("deserialize");
        let (addr, pk, id, f) = parsed.parse_parts().expect("parse parts");
        assert_eq!(addr, brain_addr);
        assert_eq!(pk, brain_pubkey);
        assert_eq!(id, spoke_id);
        assert_eq!(f, fleet);

        let legacy = serde_json::json!({
            "brainAddr": "100.96.0.2:7421",
            "brainPubkeyHex": encode_pubkey_hex(&brain_pubkey),
            "spokeId": "pi-node"
        });
        let legacy_parsed: BrainEnrollment =
            serde_json::from_value(legacy).expect("deserialize legacy");
        assert!(legacy_parsed.parse_parts().expect("legacy parts").3.is_default());
    }
}
