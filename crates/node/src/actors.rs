use crate::workers::{
    default_remote_task_timeout, CachedVlmClient, FleetDispatcher, NodeWorkerPool,
    VlmRuntimeConfig, WorkerExecutionDeps,
};
use anyhow::{Context, Result};
use autarky_core::{
    assign_fleet_ordinals, build_node_aliases, classify_live_steering, AutarkyManifest,
    BlockedAppSet, CapabilityAction, DeviceCardView, DeviceClass, DeviceDetailView, DeviceOs,
    DeviceTier, DiscoverySource, FleetId, FleetRoster, HaltSource, KillSwitchLatch,
    LiveSteeringAction, McuPortView, McuStatusTone, MeshBindAddr, MeshIpAddr, NearbyCandidateView,
    NodeEvaristoSummary, OpSecretRef, RedactedFrame, RoutePolicy, RoutePreference,
    ScreenTriageView, ScreenWatcherStatus, ScrubbedText, SecretBindingHealthView,
    SecretPlaneStatus, SecretRedactor, SerialPortPath, SessionSummaryView, SpokeId, SpokenLang,
    TaskOrigin, ThemePreset, TopologyNode, TurnId, TurnSummary, UiCommand, UiEvent, UiSnapshot,
};
use autarky_runtime::computer_use::{TaskCheckpointStore, TaskControlCmd};
use autarky_runtime::decisions::{resolve_clef_model_paths, ClefSystemOneClient, DecisionEngine};
use autarky_runtime::desktop::SpokeDesktopSession;
use autarky_runtime::fs_util::atomic_write_private;
use autarky_runtime::mcu::{McuBridge, McuCommand, McuDeviceDescriptor, McuError, McuTelemetry};
use autarky_runtime::mesh::{
    MeshCapabilities, MeshEvent, MeshServerHandle, PairTokenLedger, PeerAllowlist,
};
use autarky_runtime::orca::{AgentFleet, OrcaProvider, OrcaProviderConfig};
use autarky_runtime::screen::{
    FrameCapturer, MacOsScreenCapturer, MacOsWindowInspector, PrivacyGatedScreenPipeline,
    ScreenCaptureError, ScreenTriageBackend, TriageOutcome, TriageTrigger, WindowInspector,
};
use autarky_runtime::secrets::{EndpointAuth, SecretVault};
use autarky_runtime::vision_agent::{
    VisionToolModel, VlmHostResources, VlmPlacementDecision, VlmPlacementPolicy, VlmResidencyMode,
};
use autarky_runtime::voice::{
    CpalOutputHandle, MicCaptureStream, VadAction, VadConfig, VadUtteranceDetector, VoiceEvent,
    VoiceHandle, VoiceRuntime, ZeroizingPcm,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex as AsyncMutex};

const MAX_RECENT_TURNS: usize = 50;
const DEFAULT_PAIR_TTL_SECS: u64 = 600;
const SECRET_REFRESH_INTERVAL: Duration = Duration::from_secs(60);
const USB_SCAN_INTERVAL: Duration = Duration::from_secs(30);
const DEFAULT_SCREEN_POLL_INTERVAL: Duration = Duration::from_secs(15);
const DEFAULT_MCU_IO_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_CLEF_STARTUP_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_CLEF_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_SPEAKING_DRAIN_WINDOW_MS: u64 = 15_000;
const PARTIAL_STREAM_INTERVAL_SAMPLES: usize = 5_600;
const MAX_PARTIAL_WINDOW_SAMPLES: usize = 64_000;
const SECURITY_BADGE: &str = "Cloudflare One Mesh · Ed25519 · 1Password Autarky";
const SECURITY_FOOTER: &str = "End-to-end Ed25519 mutual auth over 100.96.0.0/12 · zero plaintext secrets";

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn monotonic_now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let start = START.get_or_init(std::time::Instant::now);
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedAddedDevice {
    id: SpokeId,
    name: String,
    #[serde(default)]
    ordinal: Option<u8>,
    #[serde(default)]
    aliases: Vec<String>,
    class: DeviceClass,
    tier: DeviceTier,
    #[serde(default)]
    mesh_ip: Option<String>,
    #[serde(default)]
    local_host: Option<String>,
    route_policy: RoutePolicy,
}

impl PersistedAddedDevice {
    fn from_card(card: &DeviceCardView) -> Self {
        Self {
            id: card.id.clone(),
            name: card.name.clone(),
            ordinal: card.ordinal,
            aliases: card.aliases.clone(),
            class: card.class,
            tier: card.tier,
            mesh_ip: card.mesh_ip.clone(),
            local_host: card.local_host.clone(),
            route_policy: card.route_policy,
        }
    }

    fn into_card(self) -> DeviceCardView {
        let aliases = build_node_aliases(
            &self.id,
            &self.name,
            self.local_host.as_deref(),
            &self.aliases,
        );
        let mut card = DeviceCardView {
            id: self.id,
            name: self.name,
            ordinal: self.ordinal,
            aliases,
            class: self.class,
            tier: self.tier,
            online: false,
            mesh_ip: self.mesh_ip,
            local_host: self.local_host,
            active_transport: String::new(),
            route_policy: self.route_policy,
            latency_ms: None,
            active_orca_sessions: 0,
            evaristo_active: false,
            evaristo: NodeEvaristoSummary::default(),
        };
        card.active_transport = transport_label(&card);
        card
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedFleetState {
    theme: Option<ThemePreset>,
    #[serde(default)]
    route_overrides: BTreeMap<String, RoutePolicy>,
    #[serde(default)]
    added_devices: Vec<PersistedAddedDevice>,
}

fn persist_fleet_state(path: &Path, state: &PersistedFleetState) -> Result<()> {
    let body = serde_json::to_vec_pretty(state).context("serialize fleet state")?;
    atomic_write_private(path, &body)
        .with_context(|| format!("atomic write fleet state {}", path.display()))?;
    Ok(())
}

fn load_fleet_state(path: &Path) -> PersistedFleetState {
    let Ok(bytes) = std::fs::read(path) else {
        return PersistedFleetState::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn class_for_os(os: DeviceOs, id: &str) -> DeviceClass {
    match os {
        DeviceOs::Darwin => DeviceClass::MacStudioOrBook,
        DeviceOs::Win32 => DeviceClass::WindowsPc,
        DeviceOs::Linux => {
            if id.contains("pi") {
                DeviceClass::RaspberryPi
            } else {
                DeviceClass::LinuxOmarchy
            }
        }
        DeviceOs::BareMetal => DeviceClass::Microcontroller,
    }
}

fn class_for_paired_tier(tier: DeviceTier) -> DeviceClass {
    match tier {
        DeviceTier::TierACompute => DeviceClass::LinuxOmarchy,
        DeviceTier::TierBEdgeSbc => DeviceClass::RaspberryPi,
        DeviceTier::TierCMicrocontroller => DeviceClass::Microcontroller,
    }
}

fn tier_for_class(class: DeviceClass) -> DeviceTier {
    match class {
        DeviceClass::RaspberryPi => DeviceTier::TierBEdgeSbc,
        DeviceClass::Microcontroller => DeviceTier::TierCMicrocontroller,
        DeviceClass::MacStudioOrBook
        | DeviceClass::LinuxOmarchy
        | DeviceClass::WindowsPc
        | DeviceClass::Server => DeviceTier::TierACompute,
    }
}

fn os_summary_for_class(class: DeviceClass) -> &'static str {
    match class {
        DeviceClass::MacStudioOrBook => "macOS · Darwin arm64",
        DeviceClass::LinuxOmarchy => "Omarchy Linux · Arch x86_64",
        DeviceClass::WindowsPc => "Windows 11 · x86_64",
        DeviceClass::RaspberryPi => "Raspberry Pi OS · Linux arm64",
        DeviceClass::Microcontroller => "Bare-metal MCU · Serial/BLE",
        DeviceClass::Server => "Linux Server · x86_64",
    }
}

fn capabilities_for_class(class: DeviceClass) -> Vec<CapabilityAction> {
    match class {
        DeviceClass::MacStudioOrBook | DeviceClass::LinuxOmarchy | DeviceClass::WindowsPc => vec![
            CapabilityAction::ScreenShare,
            CapabilityAction::SshTerminal,
            CapabilityAction::OrcaSessions,
            CapabilityAction::DeskflowInput,
            CapabilityAction::AutarkyGitSync,
        ],
        DeviceClass::RaspberryPi | DeviceClass::Server => vec![
            CapabilityAction::SshTerminal,
            CapabilityAction::GpioSensors,
            CapabilityAction::ServicesLogs,
            CapabilityAction::OtaDeploy,
        ],
        DeviceClass::Microcontroller => vec![
            CapabilityAction::SerialMonitor,
            CapabilityAction::PinControls,
            CapabilityAction::FlashFirmware,
            CapabilityAction::TelemetryStream,
        ],
    }
}

fn transport_label(card: &DeviceCardView) -> String {
    if !card.online {
        return "Offline".to_string();
    }
    if card.tier == DeviceTier::TierCMicrocontroller {
        return "Bridge Serial".to_string();
    }
    match card.route_policy {
        RoutePolicy::CloudflareOneOnly => "Cloudflare One".to_string(),
        RoutePolicy::LocalOnly => "Local mDNS".to_string(),
        RoutePolicy::Automatic {
            prefer: RoutePreference::LocalFirst,
        } => {
            if card.local_host.is_some() {
                "Local mDNS".to_string()
            } else {
                "Cloudflare One".to_string()
            }
        }
        RoutePolicy::Automatic {
            prefer: RoutePreference::CloudflareOneFirst,
        } => {
            if card.mesh_ip.is_some() {
                "Cloudflare One".to_string()
            } else {
                "Local mDNS".to_string()
            }
        }
    }
}

pub fn build_pair_shell_command(class: DeviceClass, uri: &str, bridge_spoke: &str) -> String {
    match class {
        DeviceClass::Microcontroller => {
            format!("Connect MCU via USB to Brain host ({bridge_spoke}); auto-detected in Nearby")
        }
        DeviceClass::RaspberryPi
        | DeviceClass::MacStudioOrBook
        | DeviceClass::LinuxOmarchy
        | DeviceClass::WindowsPc
        | DeviceClass::Server => {
            format!("autarky-one spoke join \"{uri}\"")
        }
    }
}

fn sanitize_candidate_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = true;
    for byte in raw.bytes() {
        let lower = byte.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            out.push(lower as char);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 58 {
            break;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "device".to_string()
    } else {
        out
    }
}

fn default_detail(
    card: DeviceCardView,
    dual_boot_pair: Option<SpokeId>,
    secret_health: Vec<SecretBindingHealthView>,
) -> DeviceDetailView {
    let class = card.class;
    DeviceDetailView {
        os_summary: os_summary_for_class(class).to_string(),
        chip_summary: None,
        load_pct: None,
        battery_pct: None,
        capabilities: capabilities_for_class(class),
        secret_health,
        dual_boot_pair,
        recent_tasks: Vec::new(),
        security_footer: SECURITY_FOOTER.to_string(),
        session_boot_id: None,
        displays: Vec::new(),
        permissions: autarky_core::PermissionPosture::default(),
        can_capture_screen: false,
        can_inject_input: false,
        can_render_overlay: false,
        keyboard_layout: None,
        card,
    }
}

fn seed_from_manifest(
    manifest: &AutarkyManifest,
    local_spoke_id: &SpokeId,
    brain_mesh_addr: Option<MeshBindAddr>,
) -> (
    Vec<DeviceCardView>,
    BTreeMap<String, DeviceDetailView>,
    Vec<OpSecretRef>,
) {
    let mut binding_refs: Vec<OpSecretRef> = manifest.secrets.values().cloned().collect();
    binding_refs.sort_by_key(OpSecretRef::canonical_uri);
    let binding_views: Vec<SecretBindingHealthView> = binding_refs
        .iter()
        .map(|r| SecretBindingHealthView {
            ref_uri: r.canonical_uri(),
            healthy: false,
            rate_limit_remaining: None,
        })
        .collect();

    let mut cards = Vec::with_capacity(manifest.spokes.len());
    let mut details = BTreeMap::new();

    for spoke in manifest.spokes.values() {
        let is_local = spoke.id == *local_spoke_id;
        let class = class_for_os(spoke.os, spoke.id.as_str());
        let tier = tier_for_class(class);
        let mesh_ip = if is_local {
            brain_mesh_addr.map(|addr| addr.ip().ipv4().to_string())
        } else {
            None
        }
        .or_else(|| {
            if manifest.hub.host_spoke_id == spoke.id {
                Some(manifest.hub.host.ipv4().to_string())
            } else if manifest
                .compute
                .as_ref()
                .is_some_and(|c| c.spoke_id == spoke.id)
            {
                manifest.compute.as_ref().map(|c| c.host.ipv4().to_string())
            } else if manifest
                .deskflow
                .as_ref()
                .is_some_and(|d| d.server_spoke_id == spoke.id)
            {
                manifest
                    .deskflow
                    .as_ref()
                    .and_then(|d| MeshIpAddr::parse(&d.server_host).ok())
                    .map(|ip| ip.ipv4().to_string())
            } else {
                None
            }
        });
        let route_policy = if mesh_ip.is_some() {
            RoutePolicy::Automatic {
                prefer: RoutePreference::CloudflareOneFirst,
            }
        } else {
            RoutePolicy::Automatic {
                prefer: RoutePreference::LocalFirst,
            }
        };
        let local_host = format!("{}.local", spoke.id.as_str());
        let aliases = build_node_aliases(&spoke.id, spoke.id.as_str(), Some(&local_host), &[]);
        let mut card = DeviceCardView {
            id: spoke.id.clone(),
            name: spoke.id.as_str().to_string(),
            ordinal: None,
            aliases,
            class,
            tier,
            online: is_local,
            mesh_ip,
            local_host: Some(local_host),
            active_transport: String::new(),
            route_policy,
            latency_ms: None,
            active_orca_sessions: 0,
            evaristo_active: false,
            evaristo: NodeEvaristoSummary::default(),
        };
        card.active_transport = transport_label(&card);
        let detail = default_detail(
            card.clone(),
            spoke.dual_boot_pair.clone(),
            binding_views.clone(),
        );
        details.insert(card.id.as_str().to_string(), detail);
        cards.push(card);
    }

    (cards, details, binding_refs)
}

#[derive(Clone, Debug)]
pub(crate) struct RegistrySnapshot {
    version: u64,
    theme: ThemePreset,
    library: Vec<DeviceCardView>,
    pub(crate) details: BTreeMap<String, DeviceDetailView>,
    pub(crate) roster: FleetRoster,
}

enum RegistryCmd {
    SetRoute {
        spoke_id: SpokeId,
        route: RoutePolicy,
        reply: oneshot::Sender<Option<Vec<DeviceCardView>>>,
    },
    SetTheme {
        theme: ThemePreset,
        reply: oneshot::Sender<()>,
    },
    FocusNode {
        spoke_id: SpokeId,
        reply: oneshot::Sender<Option<Vec<DeviceCardView>>>,
    },
    AddDevice {
        card: Box<DeviceCardView>,
        secret_health: Vec<SecretBindingHealthView>,
        reply: oneshot::Sender<Vec<DeviceCardView>>,
    },
    UpsertPeerOnline {
        spoke_id: SpokeId,
        tier: DeviceTier,
        mesh_ip: Option<MeshIpAddr>,
        secret_health: Vec<SecretBindingHealthView>,
        reply: oneshot::Sender<Vec<DeviceCardView>>,
    },
    UpdatePeerOnline {
        spoke_id: SpokeId,
        online: bool,
        mesh_ip: Option<MeshIpAddr>,
        reply: oneshot::Sender<Option<Vec<DeviceCardView>>>,
    },
    UpdateCapabilities {
        spoke_id: SpokeId,
        capabilities: MeshCapabilities,
        reply: oneshot::Sender<Option<DeviceDetailView>>,
    },
    IssuePair {
        class: DeviceClass,
        reply: oneshot::Sender<Option<(String, String)>>,
    },
    ApplySessionCounts {
        counts: BTreeMap<String, u16>,
    },
}

struct RegistryOwner {
    snapshot: RegistrySnapshot,
    tx_watch: watch::Sender<Arc<RegistrySnapshot>>,
    ledger: PairTokenLedger,
    fleet_id: FleetId,
    brain_mesh_addr: Option<MeshBindAddr>,
    brain_pubkey: [u8; 32],
    local_spoke_id: SpokeId,
    persist_tx: Option<watch::Sender<PersistedFleetState>>,
    persisted: PersistedFleetState,
}

impl RegistryOwner {
    fn bump_and_publish(&mut self) {
        self.snapshot.version = self.snapshot.version.saturating_add(1);
        self.snapshot.roster.generation = self.snapshot.version;
        let mut nodes: Vec<TopologyNode> = self
            .snapshot
            .library
            .iter()
            .map(|card| TopologyNode {
                id: card.id.clone(),
                display_name: card.name.clone(),
                ordinal: card.ordinal,
                aliases: card.aliases.clone(),
                dual_boot_pair: self
                    .snapshot
                    .details
                    .get(card.id.as_str())
                    .and_then(|d| d.dual_boot_pair.clone()),
                online: card.online,
            })
            .collect();
        assign_fleet_ordinals(&mut nodes);
        for (card, node) in self.snapshot.library.iter_mut().zip(nodes.iter()) {
            card.ordinal = node.ordinal;
            if let Some(detail) = self.snapshot.details.get_mut(card.id.as_str()) {
                detail.card.ordinal = node.ordinal;
            }
        }
        self.snapshot.roster.nodes = nodes;
        let _ = self.tx_watch.send(Arc::new(self.snapshot.clone()));
    }

    fn persist_if_configured(&self) {
        if let Some(tx) = &self.persist_tx {
            let _ = tx.send(self.persisted.clone());
        }
    }

    fn handle(&mut self, cmd: RegistryCmd) {
        match cmd {
            RegistryCmd::SetRoute {
                spoke_id,
                route,
                reply,
            } => {
                let mut found = false;
                for card in &mut self.snapshot.library {
                    if card.id == spoke_id {
                        card.route_policy = route;
                        card.active_transport = transport_label(card);
                        if let Some(detail) = self.snapshot.details.get_mut(card.id.as_str()) {
                            detail.card = card.clone();
                        }
                        found = true;
                        break;
                    }
                }
                if found {
                    self.persisted
                        .route_overrides
                        .insert(spoke_id.as_str().to_string(), route);
                    self.persist_if_configured();
                    self.bump_and_publish();
                    let _ = reply.send(Some(self.snapshot.library.clone()));
                } else {
                    let _ = reply.send(None);
                }
            }
            RegistryCmd::SetTheme { theme, reply } => {
                self.snapshot.theme = theme;
                self.persisted.theme = Some(theme);
                self.persist_if_configured();
                self.bump_and_publish();
                let _ = reply.send(());
            }
            RegistryCmd::FocusNode { spoke_id, reply } => {
                let exists = self.snapshot.library.iter().any(|c| c.id == spoke_id);
                if exists {
                    let _ = reply.send(Some(self.snapshot.library.clone()));
                } else {
                    let _ = reply.send(None);
                }
            }
            RegistryCmd::AddDevice {
                card,
                secret_health,
                reply,
            } => {
                let card = *card;
                if let Some(existing) = self
                    .snapshot
                    .library
                    .iter_mut()
                    .find(|item| item.id == card.id)
                {
                    *existing = card.clone();
                } else {
                    self.snapshot.library.push(card.clone());
                }
                self.snapshot.details.insert(
                    card.id.as_str().to_string(),
                    default_detail(card.clone(), None, secret_health),
                );
                self.bump_and_publish();
                if let Some(updated) = self.snapshot.library.iter().find(|item| item.id == card.id) {
                    self.persisted.added_devices.retain(|d| d.id != updated.id);
                    self.persisted
                        .added_devices
                        .push(PersistedAddedDevice::from_card(updated));
                    self.persist_if_configured();
                }
                let _ = reply.send(self.snapshot.library.clone());
            }
            RegistryCmd::UpsertPeerOnline {
                spoke_id,
                tier,
                mesh_ip,
                secret_health,
                reply,
            } => {
                if let Some(existing) = self
                    .snapshot
                    .library
                    .iter_mut()
                    .find(|item| item.id == spoke_id)
                {
                    existing.online = true;
                    if let Some(ip) = mesh_ip {
                        existing.mesh_ip = Some(ip.ipv4().to_string());
                    }
                    existing.active_transport = transport_label(existing);
                    let updated = existing.clone();
                    if let Some(detail) = self.snapshot.details.get_mut(spoke_id.as_str()) {
                        detail.card = updated;
                    }
                } else {
                    let class = class_for_paired_tier(tier);
                    let local_host = format!("{}.local", spoke_id.as_str());
                    let aliases =
                        build_node_aliases(&spoke_id, spoke_id.as_str(), Some(&local_host), &[]);
                    let mut card = DeviceCardView {
                        id: spoke_id.clone(),
                        name: spoke_id.as_str().to_string(),
                        ordinal: None,
                        aliases,
                        class,
                        tier,
                        online: true,
                        mesh_ip: mesh_ip.map(|ip| ip.ipv4().to_string()),
                        local_host: Some(local_host),
                        active_transport: String::new(),
                        route_policy: RoutePolicy::Automatic {
                            prefer: RoutePreference::CloudflareOneFirst,
                        },
                        latency_ms: None,
                        active_orca_sessions: 0,
                        evaristo_active: false,
                        evaristo: NodeEvaristoSummary::default(),
                    };
                    card.active_transport = transport_label(&card);
                    self.snapshot.details.insert(
                        spoke_id.as_str().to_string(),
                        default_detail(card.clone(), None, secret_health),
                    );
                    self.snapshot.library.push(card.clone());
                    self.bump_and_publish();
                    if let Some(updated) = self
                        .snapshot
                        .library
                        .iter()
                        .find(|item| item.id == card.id)
                    {
                        self.persisted.added_devices.retain(|d| d.id != updated.id);
                        self.persisted
                            .added_devices
                            .push(PersistedAddedDevice::from_card(updated));
                        self.persist_if_configured();
                    }
                    let _ = reply.send(self.snapshot.library.clone());
                    return;
                }
                self.bump_and_publish();
                let _ = reply.send(self.snapshot.library.clone());
            }
            RegistryCmd::UpdatePeerOnline {
                spoke_id,
                online,
                mesh_ip,
                reply,
            } => {
                let mut changed = false;
                for card in &mut self.snapshot.library {
                    if card.id == spoke_id {
                        let prev_online = card.online;
                        let prev_mesh_ip = card.mesh_ip.clone();
                        let prev_transport = card.active_transport.clone();
                        card.online = online;
                        if let Some(ip) = mesh_ip {
                            card.mesh_ip = Some(ip.ipv4().to_string());
                        }
                        card.active_transport = transport_label(card);
                        if card.online != prev_online
                            || card.mesh_ip != prev_mesh_ip
                            || card.active_transport != prev_transport
                        {
                            if let Some(detail) = self.snapshot.details.get_mut(card.id.as_str()) {
                                detail.card = card.clone();
                                if !online {
                                    detail.session_boot_id = None;
                                    detail.displays.clear();
                                    detail.can_capture_screen = false;
                                    detail.can_inject_input = false;
                                    detail.can_render_overlay = false;
                                }
                            }
                            changed = true;
                        }
                        break;
                    }
                }
                if changed {
                    self.bump_and_publish();
                    let _ = reply.send(Some(self.snapshot.library.clone()));
                } else {
                    let _ = reply.send(None);
                }
            }
            RegistryCmd::UpdateCapabilities {
                spoke_id,
                capabilities,
                reply,
            } => {
                let updated = if let Some(detail) = self.snapshot.details.get_mut(spoke_id.as_str())
                {
                    detail.session_boot_id = capabilities.session_boot_id;
                    detail.displays = capabilities.displays;
                    detail.permissions = capabilities.permissions;
                    detail.can_capture_screen = capabilities.can_capture_screen;
                    detail.can_inject_input = capabilities.can_inject_input;
                    detail.can_render_overlay = capabilities.can_render_overlay;
                    detail.keyboard_layout = capabilities.keyboard_layout;
                    Some(detail.clone())
                } else {
                    None
                };
                if updated.is_some() {
                    self.bump_and_publish();
                }
                let _ = reply.send(updated);
            }
            RegistryCmd::IssuePair { class, reply } => {
                let Some(mesh_addr) = self.brain_mesh_addr else {
                    let _ = reply.send(None);
                    return;
                };
                let tier = tier_for_class(class);
                let invite = self.ledger.mint_for_fleet(
                    mesh_addr,
                    self.brain_pubkey,
                    tier,
                    Duration::from_secs(DEFAULT_PAIR_TTL_SECS),
                    now_epoch_ms(),
                    Some(self.fleet_id.clone()),
                );
                let uri = invite.format();
                let shell = build_pair_shell_command(class, &uri, self.local_spoke_id.as_str());
                let _ = reply.send(Some((uri, shell)));
            }
            RegistryCmd::ApplySessionCounts { counts } => {
                let mut changed = false;
                for card in &mut self.snapshot.library {
                    let next = counts.get(card.id.as_str()).copied().unwrap_or(0);
                    if card.active_orca_sessions != next {
                        card.active_orca_sessions = next;
                        if let Some(detail) = self.snapshot.details.get_mut(card.id.as_str()) {
                            detail.card = card.clone();
                        }
                        changed = true;
                    }
                }
                if changed {
                    self.bump_and_publish();
                }
            }
        }
    }
}

#[derive(Clone)]
pub struct FleetRegistryActor {
    cmd_tx: mpsc::Sender<RegistryCmd>,
    watch_rx: watch::Receiver<Arc<RegistrySnapshot>>,
    ledger: PairTokenLedger,
}

impl FleetRegistryActor {
    pub fn spawn(
        manifest: Option<&AutarkyManifest>,
        brain_mesh_addr: Option<MeshBindAddr>,
        brain_pubkey: [u8; 32],
        local_spoke_id: &SpokeId,
        state_dir: Option<&Path>,
        ledger_override: Option<PairTokenLedger>,
    ) -> (Self, Vec<OpSecretRef>) {
        Self::spawn_for_fleet(
            FleetId::default_fleet(),
            manifest,
            brain_mesh_addr,
            brain_pubkey,
            local_spoke_id,
            state_dir,
            ledger_override,
        )
    }

    pub fn spawn_for_fleet(
        fleet_id: FleetId,
        manifest: Option<&AutarkyManifest>,
        brain_mesh_addr: Option<MeshBindAddr>,
        brain_pubkey: [u8; 32],
        local_spoke_id: &SpokeId,
        state_dir: Option<&Path>,
        ledger_override: Option<PairTokenLedger>,
    ) -> (Self, Vec<OpSecretRef>) {
        let state_path = state_dir.map(|dir| dir.join("fleet-state.json"));
        let persisted = state_path
            .as_deref()
            .map(load_fleet_state)
            .unwrap_or_default();

        let (mut library, mut details, binding_refs) = match manifest {
            Some(m) => seed_from_manifest(m, local_spoke_id, brain_mesh_addr),
            None => (Vec::new(), BTreeMap::new(), Vec::new()),
        };

        let binding_views: Vec<SecretBindingHealthView> = binding_refs
            .iter()
            .map(|r| SecretBindingHealthView {
                ref_uri: r.canonical_uri(),
                healthy: false,
                rate_limit_remaining: None,
            })
            .collect();

        for added in &persisted.added_devices {
            if !library.iter().any(|c| c.id == added.id) {
                let card = added.clone().into_card();
                details.insert(
                    card.id.as_str().to_string(),
                    default_detail(card.clone(), None, binding_views.clone()),
                );
                library.push(card);
            }
        }

        for card in &mut library {
            if let Some(override_policy) = persisted.route_overrides.get(card.id.as_str()) {
                card.route_policy = *override_policy;
                card.active_transport = transport_label(card);
                if let Some(detail) = details.get_mut(card.id.as_str()) {
                    detail.card = card.clone();
                }
            }
        }

        let theme = persisted.theme.unwrap_or(ThemePreset::TokyoNight);
        let mut nodes: Vec<TopologyNode> = library
            .iter()
            .map(|card| TopologyNode {
                id: card.id.clone(),
                display_name: card.name.clone(),
                ordinal: card.ordinal,
                aliases: card.aliases.clone(),
                dual_boot_pair: details
                    .get(card.id.as_str())
                    .and_then(|d| d.dual_boot_pair.clone()),
                online: card.online,
            })
            .collect();
        assign_fleet_ordinals(&mut nodes);
        for (card, node) in library.iter_mut().zip(nodes.iter()) {
            card.ordinal = node.ordinal;
            if let Some(detail) = details.get_mut(card.id.as_str()) {
                detail.card.ordinal = node.ordinal;
            }
        }
        let roster = FleetRoster {
            generation: 1,
            nodes,
        };

        let initial = Arc::new(RegistrySnapshot {
            version: 1,
            theme,
            library,
            details,
            roster,
        });

        let persist_tx = state_path.map(|path| {
            let (tx, mut rx) = watch::channel(persisted.clone());
            tokio::spawn(async move {
                while rx.changed().await.is_ok() {
                    let latest = rx.borrow_and_update().clone();
                    let target = path.clone();
                    match tokio::task::spawn_blocking(move || persist_fleet_state(&target, &latest))
                        .await
                    {
                        Ok(Ok(())) => {}
                        Ok(Err(err)) => {
                            eprintln!("failed to persist fleet state {}: {err:#}", path.display());
                        }
                        Err(err) => {
                            eprintln!(
                                "fleet state persistence task failed for {}: {err}",
                                path.display()
                            );
                        }
                    }
                }
            });
            tx
        });

        let (tx_watch, watch_rx) = watch::channel(initial.clone());
        let (cmd_tx, mut cmd_rx) = mpsc::channel(64);
        let ledger = ledger_override.unwrap_or_default();

        let mut owner = RegistryOwner {
            snapshot: (*initial).clone(),
            tx_watch,
            ledger: ledger.clone(),
            fleet_id,
            brain_mesh_addr,
            brain_pubkey,
            local_spoke_id: local_spoke_id.clone(),
            persist_tx,
            persisted,
        };

        tokio::spawn(async move {
            while let Some(cmd) = cmd_rx.recv().await {
                owner.handle(cmd);
            }
        });

        (
            Self {
                cmd_tx,
                watch_rx,
                ledger,
            },
            binding_refs,
        )
    }

    pub fn ledger(&self) -> PairTokenLedger {
        self.ledger.clone()
    }

    pub(crate) fn snapshot(&self) -> Arc<RegistrySnapshot> {
        self.watch_rx.borrow().clone()
    }

    pub(crate) fn subscribe_snapshot(&self) -> watch::Receiver<Arc<RegistrySnapshot>> {
        self.watch_rx.clone()
    }

    pub async fn set_route(
        &self,
        spoke_id: SpokeId,
        route: RoutePolicy,
    ) -> Option<Vec<DeviceCardView>> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(RegistryCmd::SetRoute {
                spoke_id,
                route,
                reply,
            })
            .await
            .ok()?;
        rx.await.ok()?
    }

    pub async fn set_theme(&self, theme: ThemePreset) {
        let (reply, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(RegistryCmd::SetTheme { theme, reply })
            .await
            .is_ok()
        {
            let _ = rx.await;
        }
    }

    pub async fn focus_node(&self, spoke_id: SpokeId) -> Option<Vec<DeviceCardView>> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(RegistryCmd::FocusNode { spoke_id, reply })
            .await
            .ok()?;
        rx.await.ok()?
    }

    pub async fn add_device(
        &self,
        card: DeviceCardView,
        secret_health: Vec<SecretBindingHealthView>,
    ) -> Vec<DeviceCardView> {
        let (reply, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(RegistryCmd::AddDevice {
                card: Box::new(card),
                secret_health,
                reply,
            })
            .await
            .is_err()
        {
            return self.snapshot().library.clone();
        }
        rx.await
            .unwrap_or_else(|_| self.snapshot().library.clone())
    }

    pub async fn upsert_peer_online(
        &self,
        spoke_id: SpokeId,
        tier: DeviceTier,
        mesh_ip: Option<MeshIpAddr>,
        secret_health: Vec<SecretBindingHealthView>,
    ) -> Vec<DeviceCardView> {
        let (reply, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(RegistryCmd::UpsertPeerOnline {
                spoke_id,
                tier,
                mesh_ip,
                secret_health,
                reply,
            })
            .await
            .is_err()
        {
            return self.snapshot().library.clone();
        }
        rx.await
            .unwrap_or_else(|_| self.snapshot().library.clone())
    }

    pub async fn update_peer_online(
        &self,
        spoke_id: SpokeId,
        online: bool,
        mesh_ip: Option<MeshIpAddr>,
    ) -> Option<Vec<DeviceCardView>> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(RegistryCmd::UpdatePeerOnline {
                spoke_id,
                online,
                mesh_ip,
                reply,
            })
            .await
            .ok()?;
        rx.await.ok()?
    }

    pub async fn update_capabilities(
        &self,
        spoke_id: SpokeId,
        capabilities: MeshCapabilities,
    ) -> Option<DeviceDetailView> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(RegistryCmd::UpdateCapabilities {
                spoke_id,
                capabilities,
                reply,
            })
            .await
            .ok()?;
        rx.await.ok()?
    }

    pub async fn issue_pair(&self, class: DeviceClass) -> Option<(String, String)> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(RegistryCmd::IssuePair { class, reply })
            .await
            .ok()?;
        rx.await.ok()?
    }

    pub async fn apply_session_counts(&self, counts: BTreeMap<String, u16>) {
        let _ = self
            .cmd_tx
            .send(RegistryCmd::ApplySessionCounts { counts })
            .await;
    }
}

enum DiscoveryCmd {
    Add {
        candidate: NearbyCandidateView,
        reply: oneshot::Sender<Vec<NearbyCandidateView>>,
    },
    ReplaceUsb {
        usb_candidates: Vec<NearbyCandidateView>,
        reply: oneshot::Sender<Option<Vec<NearbyCandidateView>>>,
    },
    Take {
        candidate_id: String,
        reply: oneshot::Sender<(Option<NearbyCandidateView>, Vec<NearbyCandidateView>)>,
    },
}

fn is_usb_candidate_paired(candidate: &NearbyCandidateView, library: &[DeviceCardView]) -> bool {
    if candidate.source != DiscoverySource::UsbSerial {
        return false;
    }
    library.iter().any(|card| {
        card.id.as_str() == candidate.candidate_id
            || card.local_host.as_deref() == Some(candidate.endpoint_hint.as_str())
            || card.mesh_ip.as_deref() == Some(candidate.endpoint_hint.as_str())
    })
}

#[derive(Clone)]
pub struct DiscoveryActor {
    cmd_tx: mpsc::Sender<DiscoveryCmd>,
    watch_rx: watch::Receiver<Arc<Vec<NearbyCandidateView>>>,
    registry_rx: Option<watch::Receiver<Arc<RegistrySnapshot>>>,
}

impl DiscoveryActor {
    pub fn spawn(initial: Vec<NearbyCandidateView>) -> Self {
        Self::spawn_with_registry(initial, None, None, None, None)
    }

    pub fn spawn_with_scanner(
        initial: Vec<NearbyCandidateView>,
        local_spoke_id: Option<SpokeId>,
        events_tx: Option<broadcast::Sender<UiEvent>>,
        scan_interval: Option<Duration>,
    ) -> Self {
        Self::spawn_with_registry(initial, local_spoke_id, events_tx, scan_interval, None)
    }

    pub(crate) fn spawn_with_registry(
        initial: Vec<NearbyCandidateView>,
        local_spoke_id: Option<SpokeId>,
        events_tx: Option<broadcast::Sender<UiEvent>>,
        scan_interval: Option<Duration>,
        registry_rx: Option<watch::Receiver<Arc<RegistrySnapshot>>>,
    ) -> Self {
        let filtered_initial = match &registry_rx {
            Some(rx) => {
                let library = &rx.borrow().library;
                initial
                    .into_iter()
                    .filter(|c| !is_usb_candidate_paired(c, library))
                    .collect()
            }
            None => initial,
        };
        let (tx_watch, watch_rx) = watch::channel(Arc::new(filtered_initial.clone()));
        let (cmd_tx, mut cmd_rx) = mpsc::channel(32);
        let registry_for_cmd = registry_rx.clone();

        tokio::spawn(async move {
            let mut candidates = filtered_initial;
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    DiscoveryCmd::Add { candidate, reply } => {
                        if let Some(existing) = candidates
                            .iter_mut()
                            .find(|c| c.candidate_id == candidate.candidate_id)
                        {
                            *existing = candidate;
                        } else {
                            candidates.push(candidate);
                        }
                        let _ = tx_watch.send(Arc::new(candidates.clone()));
                        let _ = reply.send(candidates.clone());
                    }
                    DiscoveryCmd::ReplaceUsb {
                        usb_candidates,
                        reply,
                    } => {
                        let filtered_usb: Vec<NearbyCandidateView> = match &registry_for_cmd {
                            Some(rx) => {
                                let library = &rx.borrow().library;
                                usb_candidates
                                    .into_iter()
                                    .filter(|c| !is_usb_candidate_paired(c, library))
                                    .collect()
                            }
                            None => usb_candidates,
                        };
                        let mut next: Vec<NearbyCandidateView> = candidates
                            .iter()
                            .filter(|c| c.source != DiscoverySource::UsbSerial)
                            .cloned()
                            .collect();
                        next.extend(filtered_usb);
                        if next != candidates {
                            candidates = next;
                            let _ = tx_watch.send(Arc::new(candidates.clone()));
                            let _ = reply.send(Some(candidates.clone()));
                        } else {
                            let _ = reply.send(None);
                        }
                    }
                    DiscoveryCmd::Take {
                        candidate_id,
                        reply,
                    } => {
                        let taken = candidates
                            .iter()
                            .position(|c| c.candidate_id == candidate_id)
                            .map(|idx| candidates.remove(idx));
                        if taken.is_some() {
                            let _ = tx_watch.send(Arc::new(candidates.clone()));
                        }
                        let _ = reply.send((taken, candidates.clone()));
                    }
                }
            }
        });

        let actor = Self {
            cmd_tx,
            watch_rx,
            registry_rx,
        };

        if let (Some(spoke_id), Some(interval)) = (local_spoke_id, scan_interval) {
            let scanner_actor = actor.clone();
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(interval);
                loop {
                    ticker.tick().await;
                    let bridge_spoke = spoke_id.clone();
                    let found = tokio::task::spawn_blocking(move || {
                        McuBridge::scan_usb_serial_ports()
                            .into_iter()
                            .map(|desc| NearbyCandidateView {
                                candidate_id: format!("usb-{}", sanitize_candidate_id(&desc.label)),
                                source: DiscoverySource::UsbSerial,
                                suggested_name: desc.label,
                                class: DeviceClass::Microcontroller,
                                endpoint_hint: desc.port.as_str().to_string(),
                                bridge_spoke: Some(bridge_spoke.clone()),
                            })
                            .collect::<Vec<_>>()
                    })
                    .await
                    .unwrap_or_default();

                    if let Some(updated) = scanner_actor.replace_usb_candidates(found).await {
                        if let Some(tx) = &events_tx {
                            let _ = tx.send(UiEvent::NearbyUpdated {
                                candidates: updated,
                            });
                        }
                    }
                }
            });
        }

        actor
    }

    pub fn snapshot(&self) -> Arc<Vec<NearbyCandidateView>> {
        let current = self.watch_rx.borrow().clone();
        let Some(reg_rx) = &self.registry_rx else {
            return current;
        };
        let library = &reg_rx.borrow().library;
        if current.iter().any(|c| is_usb_candidate_paired(c, library)) {
            Arc::new(
                current
                    .iter()
                    .filter(|c| !is_usb_candidate_paired(c, library))
                    .cloned()
                    .collect(),
            )
        } else {
            current
        }
    }

    pub async fn add_candidate(&self, candidate: NearbyCandidateView) -> Vec<NearbyCandidateView> {
        let (reply, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(DiscoveryCmd::Add { candidate, reply })
            .await
            .is_err()
        {
            return (*self.snapshot()).clone();
        }
        rx.await.unwrap_or_else(|_| (*self.snapshot()).clone())
    }

    pub async fn replace_usb_candidates(
        &self,
        usb_candidates: Vec<NearbyCandidateView>,
    ) -> Option<Vec<NearbyCandidateView>> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(DiscoveryCmd::ReplaceUsb {
                usb_candidates,
                reply,
            })
            .await
            .ok()?;
        rx.await.ok()?
    }

    pub async fn take_candidate(
        &self,
        candidate_id: String,
    ) -> (Option<NearbyCandidateView>, Vec<NearbyCandidateView>) {
        let (reply, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(DiscoveryCmd::Take {
                candidate_id,
                reply,
            })
            .await
            .is_err()
        {
            return (None, (*self.snapshot()).clone());
        }
        rx.await
            .unwrap_or_else(|_| (None, (*self.snapshot()).clone()))
    }
}

#[derive(Clone)]
pub struct SessionHubActor {
    watch_rx: watch::Receiver<Arc<Vec<SessionSummaryView>>>,
}

impl SessionHubActor {
    pub fn spawn(
        fleet: Option<Arc<AgentFleet>>,
        kill_switch: KillSwitchLatch,
        registry: FleetRegistryActor,
        events_tx: broadcast::Sender<UiEvent>,
        poll_interval: Duration,
    ) -> Self {
        let (tx_watch, watch_rx) = watch::channel(Arc::new(Vec::new()));

        if let Some(fleet) = fleet {
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(poll_interval);
                loop {
                    ticker.tick().await;
                    if kill_switch.is_halted() {
                        continue;
                    }
                    let merged = fleet.merged_sessions().await;
                    let mut counts: BTreeMap<String, u16> = BTreeMap::new();
                    for session in &merged.sessions {
                        let entry = counts
                            .entry(session.spoke_id.as_str().to_string())
                            .or_insert(0);
                        *entry = entry.saturating_add(1);
                    }
                    let snapshot = Arc::new(merged.sessions.clone());
                    let _ = tx_watch.send(snapshot);
                    let _ = events_tx.send(UiEvent::SessionsUpdated {
                        sessions: merged.sessions,
                    });
                    registry.apply_session_counts(counts).await;
                }
            });
        }

        Self { watch_rx }
    }

    pub fn snapshot(&self) -> Arc<Vec<SessionSummaryView>> {
        self.watch_rx.borrow().clone()
    }
}

#[derive(Clone)]
struct VoiceTurnCtx {
    kill_switch: KillSwitchLatch,
    dispatcher: FleetDispatcher,
    workers: NodeWorkerPool,
    redactor: SecretRedactor,
    events_tx: broadcast::Sender<UiEvent>,
}

pub fn detect_spoken_lang(text: &str) -> SpokenLang {
    if text
        .chars()
        .any(|c| matches!(c, 'á' | 'é' | 'í' | 'ó' | 'ú' | 'ñ' | 'ü' | 'Á' | 'É' | 'Í' | 'Ó' | 'Ú' | 'Ñ' | 'Ü' | '¿' | '¡'))
    {
        return SpokenLang::Es;
    }
    const ES_KEYWORDS: &[&str] = &[
        "revisa",
        "revisar",
        "nodo",
        "deten",
        "detener",
        "detente",
        "para",
        "parar",
        "sincroniza",
        "sincronizar",
        "enfoca",
        "enfocar",
        "registros",
        "pruebas",
        "estado",
        "resumen",
        "hola",
        "los",
        "las",
        "en",
        "el",
        "la",
        "por",
        "favor",
        "todo",
        "ahora",
    ];
    let has_es_word = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .any(|word| {
            let lower = word.to_ascii_lowercase();
            ES_KEYWORDS.contains(&lower.as_str())
        });
    if has_es_word {
        SpokenLang::Es
    } else {
        SpokenLang::En
    }
}

fn short_confirmation_for_outcome(outcome_label: &str, lang: SpokenLang) -> String {
    if let Some(raw_count) = outcome_label.strip_prefix("dispatched:") {
        return match (raw_count.parse::<usize>(), lang) {
            (Ok(1), SpokenLang::En) => "Task dispatched.".to_string(),
            (Ok(1), SpokenLang::Es) => "Tarea enviada.".to_string(),
            (Ok(n), SpokenLang::En) => format!("Dispatched {n} tasks."),
            (Ok(n), SpokenLang::Es) => format!("Enviadas {n} tareas."),
            (Err(_), SpokenLang::En) => "Task dispatched.".to_string(),
            (Err(_), SpokenLang::Es) => "Tarea enviada.".to_string(),
        };
    }
    if outcome_label.starts_with("clarify:") {
        return match lang {
            SpokenLang::En => "Which node did you mean?".to_string(),
            SpokenLang::Es => "A que nodo te refieres?".to_string(),
        };
    }
    match (outcome_label, lang) {
        ("halted" | "halt_automation", SpokenLang::En) => "Halt active.".to_string(),
        ("halted" | "halt_automation", SpokenLang::Es) => "Paro activo.".to_string(),
        ("abstain", SpokenLang::En) => "Could you repeat that?".to_string(),
        ("abstain", SpokenLang::Es) => "Puedes repetir eso?".to_string(),
        ("decision_unavailable", SpokenLang::En) => "Decision engine unavailable.".to_string(),
        ("decision_unavailable", SpokenLang::Es) => "Motor de decisiones no disponible.".to_string(),
        ("broadcast_queued", SpokenLang::En) => "Command received.".to_string(),
        ("broadcast_queued", SpokenLang::Es) => "Comando recibido.".to_string(),
        (_, SpokenLang::En) => "Done.".to_string(),
        (_, SpokenLang::Es) => "Listo.".to_string(),
    }
}

#[derive(Clone, Debug)]
pub(crate) struct VoiceActorState {
    listening: bool,
    speaking: bool,
    next_turn_id: u64,
    turns: VecDeque<TurnSummary>,
}

enum VoiceCmd {
    SetListening {
        listening: bool,
        reply: oneshot::Sender<(bool, bool)>,
    },
    SetSpeaking {
        speaking: bool,
        reply: oneshot::Sender<(bool, bool)>,
    },
    AllocTurnId {
        min_epoch: u64,
        reply: oneshot::Sender<TurnId>,
    },
    ForceStop,
    RecordTurnWithId {
        turn_id: TurnId,
        text: ScrubbedText,
        outcome_label: String,
        latency_ms: u32,
        reply: oneshot::Sender<TurnSummary>,
    },
    RecordTurn {
        text: ScrubbedText,
        outcome_label: String,
        latency_ms: u32,
        reply: oneshot::Sender<TurnSummary>,
    },
}

#[derive(Clone)]
pub struct VoiceTurnActor {
    cmd_tx: mpsc::Sender<VoiceCmd>,
    watch_rx: watch::Receiver<Arc<VoiceActorState>>,
    voice_runtime: Arc<Mutex<Option<VoiceRuntime>>>,
    voice_handle: Option<VoiceHandle>,
    cpal_output: Arc<Mutex<Option<CpalOutputHandle>>>,
    speaking_flag: Arc<AtomicBool>,
    speaking_until_ms: Arc<AtomicU64>,
    barge_in_rms_threshold: f32,
    toggle_lock: Arc<AsyncMutex<()>>,
    mic_stop: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    mic_thread: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
    mic_forward_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    turn_ctx: Option<VoiceTurnCtx>,
}

fn process_mic_chunk(
    pcm_buf: &[f32],
    vad: &mut VadUtteranceDetector,
    speaking_flag: &AtomicBool,
    speaking_until_ms: &AtomicU64,
    now_ms: u64,
    barge_in_rms_threshold: f32,
    voice_handle: &VoiceHandle,
) -> Option<Vec<f32>> {
    let actively_speaking = speaking_flag.load(Ordering::Acquire)
        || now_ms < speaking_until_ms.load(Ordering::Acquire);
    if actively_speaking {
        let rms = autarky_runtime::voice::chunk_rms(pcm_buf);
        if rms < barge_in_rms_threshold {
            vad.reset();
            return None;
        }
        speaking_until_ms.store(0, Ordering::Release);
        speaking_flag.store(false, Ordering::Release);
        let next_epoch = voice_handle.active_turn().0.saturating_add(1);
        voice_handle.interrupt_barge_in(TurnId(next_epoch));
        vad.reset();
    }
    match vad.push_chunk(pcm_buf) {
        VadAction::SpeechStarted => None,
        VadAction::UtteranceReady(pcm) => Some(pcm),
        VadAction::None => None,
    }
}

fn update_speaking_drain_window(
    speaking_until_ms: &AtomicU64,
    voice_handle: Option<&VoiceHandle>,
    turn_id: TurnId,
    pushed_samples: usize,
    halted_or_cancelled: bool,
    now_ms: u64,
) {
    let turn_still_current = voice_handle.is_some_and(|h| h.sink().is_turn_current(turn_id));
    if halted_or_cancelled || !turn_still_current || pushed_samples == 0 {
        speaking_until_ms.store(0, Ordering::Release);
        return;
    }
    let drain_ms = ((pushed_samples as u64).saturating_mul(1_000)
        / u64::from(autarky_runtime::voice::KOKORO_SAMPLE_RATE_HZ))
    .min(MAX_SPEAKING_DRAIN_WINDOW_MS);
    if drain_ms == 0 {
        speaking_until_ms.store(0, Ordering::Release);
    } else {
        speaking_until_ms.store(now_ms.saturating_add(drain_ms), Ordering::Release);
    }
}

enum MicChunk {
    Partial(ZeroizingPcm),
    Final(Vec<f32>),
}

impl VoiceTurnActor {
    fn spawn(
        voice_runtime: Option<VoiceRuntime>,
        cpal_output: Option<CpalOutputHandle>,
        turn_ctx: Option<VoiceTurnCtx>,
    ) -> Self {
        let voice_handle = voice_runtime.as_ref().map(VoiceRuntime::handle);
        let initial = Arc::new(VoiceActorState {
            listening: false,
            speaking: false,
            next_turn_id: 1,
            turns: VecDeque::new(),
        });
        let (tx_watch, watch_rx) = watch::channel(initial.clone());
        let (cmd_tx, mut cmd_rx) = mpsc::channel(64);
        let speaking_flag = Arc::new(AtomicBool::new(false));
        let speaking_until_ms = Arc::new(AtomicU64::new(0));
        let speaking_for_actor = Arc::clone(&speaking_flag);
        let speaking_until_for_actor = Arc::clone(&speaking_until_ms);

        tokio::spawn(async move {
            let mut state = (*initial).clone();
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    VoiceCmd::SetListening { listening, reply } => {
                        state.listening = listening;
                        let _ = tx_watch.send(Arc::new(state.clone()));
                        let _ = reply.send((state.listening, state.speaking));
                    }
                    VoiceCmd::SetSpeaking { speaking, reply } => {
                        state.speaking = speaking;
                        speaking_for_actor.store(speaking, Ordering::Release);
                        let _ = tx_watch.send(Arc::new(state.clone()));
                        let _ = reply.send((state.listening, state.speaking));
                    }
                    VoiceCmd::AllocTurnId { min_epoch, reply } => {
                        let chosen = state.next_turn_id.max(min_epoch).max(1);
                        state.next_turn_id = chosen.saturating_add(1);
                        let _ = tx_watch.send(Arc::new(state.clone()));
                        let _ = reply.send(TurnId(chosen));
                    }
                    VoiceCmd::ForceStop => {
                        state.listening = false;
                        state.speaking = false;
                        speaking_for_actor.store(false, Ordering::Release);
                        speaking_until_for_actor.store(0, Ordering::Release);
                        let _ = tx_watch.send(Arc::new(state.clone()));
                    }
                    VoiceCmd::RecordTurnWithId {
                        turn_id,
                        text,
                        outcome_label,
                        latency_ms,
                        reply,
                    } => {
                        let summary = TurnSummary {
                            turn_id,
                            transcript: text,
                            outcome_label,
                            latency_ms,
                        };
                        state.next_turn_id = state.next_turn_id.max(turn_id.0.saturating_add(1));
                        state.turns.push_front(summary.clone());
                        while state.turns.len() > MAX_RECENT_TURNS {
                            state.turns.pop_back();
                        }
                        let _ = tx_watch.send(Arc::new(state.clone()));
                        let _ = reply.send(summary);
                    }
                    VoiceCmd::RecordTurn {
                        text,
                        outcome_label,
                        latency_ms,
                        reply,
                    } => {
                        let summary = TurnSummary {
                            turn_id: TurnId(state.next_turn_id),
                            transcript: text,
                            outcome_label,
                            latency_ms,
                        };
                        state.next_turn_id = state.next_turn_id.saturating_add(1);
                        state.turns.push_front(summary.clone());
                        while state.turns.len() > MAX_RECENT_TURNS {
                            state.turns.pop_back();
                        }
                        let _ = tx_watch.send(Arc::new(state.clone()));
                        let _ = reply.send(summary);
                    }
                }
            }
        });

        Self {
            cmd_tx,
            watch_rx,
            voice_runtime: Arc::new(Mutex::new(voice_runtime)),
            voice_handle,
            cpal_output: Arc::new(Mutex::new(cpal_output)),
            speaking_flag,
            speaking_until_ms,
            barge_in_rms_threshold: autarky_runtime::voice::DEFAULT_BARGE_IN_RMS_THRESHOLD,
            toggle_lock: Arc::new(AsyncMutex::new(())),
            mic_stop: Arc::new(Mutex::new(None)),
            mic_thread: Arc::new(Mutex::new(None)),
            mic_forward_task: Arc::new(Mutex::new(None)),
            turn_ctx,
        }
    }

    pub(crate) fn snapshot(&self) -> Arc<VoiceActorState> {
        self.watch_rx.borrow().clone()
    }

    fn stop_mic_capture_signal(&self) {
        if let Ok(mut guard) = self.mic_stop.lock() {
            if let Some(flag) = guard.take() {
                flag.store(true, Ordering::Release);
            }
        }
    }

    async fn join_mic_capture(&self) {
        self.stop_mic_capture_signal();
        let thread = self.mic_thread.lock().ok().and_then(|mut guard| guard.take());
        if let Some(handle) = thread {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = handle.join();
            })
            .await;
        }
        let forward_task = self
            .mic_forward_task
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some(task) = forward_task {
            let _ = task.await;
        }
    }

    pub async fn drive_utterance_loop(&self, mut utterance_rx: mpsc::Receiver<Vec<f32>>) {
        while let Some(pcm) = utterance_rx.recv().await {
            if self
                .voice_handle
                .as_ref()
                .is_some_and(VoiceHandle::is_halted)
            {
                continue;
            }
            let _ = self.process_utterance_pcm(&pcm).await;
        }
    }

    async fn drive_mic_chunk_loop(&self, mut chunk_rx: mpsc::Receiver<MicChunk>) {
        while let Some(chunk) = chunk_rx.recv().await {
            if self
                .voice_handle
                .as_ref()
                .is_some_and(VoiceHandle::is_halted)
            {
                continue;
            }
            match chunk {
                MicChunk::Partial(pcm) => {
                    let _ = self.process_partial_pcm(pcm.as_slice()).await;
                }
                MicChunk::Final(pcm) => {
                    let _ = self.process_utterance_pcm(&pcm).await;
                }
            }
        }
    }

    async fn set_listening(&self, listening: bool) -> (bool, bool) {
        let (reply, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(VoiceCmd::SetListening { listening, reply })
            .await
            .is_err()
        {
            return (false, false);
        }
        rx.await.unwrap_or((false, false))
    }

    async fn set_speaking(&self, speaking: bool) -> (bool, bool) {
        self.speaking_flag.store(speaking, Ordering::Release);
        let (reply, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(VoiceCmd::SetSpeaking { speaking, reply })
            .await
            .is_err()
        {
            return (false, false);
        }
        rx.await.unwrap_or((false, false))
    }

    async fn alloc_turn_id(&self) -> Option<TurnId> {
        let min_epoch = self
            .voice_handle
            .as_ref()
            .map(|h| h.active_turn().0.saturating_add(1))
            .unwrap_or(1);
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(VoiceCmd::AllocTurnId { min_epoch, reply })
            .await
            .ok()?;
        rx.await.ok()
    }

    fn emit_error(&self, raw: &str) {
        if let Some(ctx) = &self.turn_ctx {
            let _ = ctx.events_tx.send(UiEvent::Error {
                message: ctx.redactor.scrub(raw),
            });
        }
    }

    pub async fn toggle_mic(&self, halted: bool) -> (bool, bool) {
        let _toggle_guard = self.toggle_lock.lock().await;
        if halted {
            self.force_stop_now();
            self.join_mic_capture().await;
            return (false, false);
        }
        let currently_listening = self.snapshot().listening;
        if currently_listening {
            self.join_mic_capture().await;
            return self.set_listening(false).await;
        }
        let Some(voice_handle) = self.voice_handle.clone() else {
            eprintln!("mic toggle unavailable: voice runtime is disabled (start brain with --voice)");
            self.emit_error("voice runtime disabled; restart brain with --voice");
            return self.set_listening(false).await;
        };

        self.join_mic_capture().await;

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_for_thread = Arc::clone(&stop_flag);
        let speaking_for_thread = Arc::clone(&self.speaking_flag);
        let speaking_until_for_thread = Arc::clone(&self.speaking_until_ms);
        let barge_in_rms_threshold = self.barge_in_rms_threshold;
        let workers_for_thread = self.turn_ctx.as_ref().map(|ctx| ctx.workers.clone());
        let (open_tx, open_rx) = oneshot::channel::<Result<(), String>>();
        let (chunk_tx, chunk_rx) = mpsc::channel::<MicChunk>(16);

        if let Ok(mut guard) = self.mic_stop.lock() {
            *guard = Some(Arc::clone(&stop_flag));
        }

        let spawn_res = std::thread::Builder::new()
            .name("autarky-mic-capture".to_string())
            .spawn(move || {
                let mut mic = match MicCaptureStream::start_cpal_input() {
                    Ok(stream) => {
                        let _ = open_tx.send(Ok(()));
                        stream
                    }
                    Err(err) => {
                        let _ = open_tx.send(Err(err.to_string()));
                        return;
                    }
                };
                let mut vad = VadUtteranceDetector::new(VadConfig::default());
                let mut pcm_buf = Vec::with_capacity(1_600);
                let mut samples_since_partial = 0usize;
                while !stop_for_thread.load(Ordering::Acquire) && !voice_handle.is_halted() {
                    pcm_buf.clear();
                    mic.drain_samples(&mut pcm_buf);
                    if !pcm_buf.is_empty() {
                        if let Some(pcm) = process_mic_chunk(
                            &pcm_buf,
                            &mut vad,
                            &speaking_for_thread,
                            &speaking_until_for_thread,
                            monotonic_now_ms(),
                            barge_in_rms_threshold,
                            &voice_handle,
                        ) {
                            samples_since_partial = 0;
                            let _ = chunk_tx.try_send(MicChunk::Final(pcm));
                        } else if vad.is_in_speech() {
                            samples_since_partial =
                                samples_since_partial.saturating_add(pcm_buf.len());
                            if samples_since_partial >= PARTIAL_STREAM_INTERVAL_SAMPLES {
                                samples_since_partial = 0;
                                let has_active_desktop = workers_for_thread
                                    .as_ref()
                                    .is_some_and(|w| w.active_desktop_task().is_some());
                                if has_active_desktop {
                                    if let Some(partial) =
                                        vad.active_speech_snapshot(MAX_PARTIAL_WINDOW_SAMPLES)
                                    {
                                        let _ = chunk_tx.try_send(MicChunk::Partial(partial));
                                    }
                                }
                            }
                        } else {
                            samples_since_partial = 0;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            });

        let thread_handle = match spawn_res {
            Ok(handle) => handle,
            Err(err) => {
                self.stop_mic_capture_signal();
                eprintln!("failed to spawn mic capture thread: {err}");
                self.emit_error(&format!("failed to start microphone capture: {err}"));
                return self.set_listening(false).await;
            }
        };
        if let Ok(mut guard) = self.mic_thread.lock() {
            *guard = Some(thread_handle);
        }

        match open_rx.await {
            Ok(Ok(())) => {
                if stop_flag.load(Ordering::Acquire) {
                    self.join_mic_capture().await;
                    return self.set_listening(false).await;
                }
                let actor = self.clone();
                let forward_task = tokio::spawn(async move {
                    actor.drive_mic_chunk_loop(chunk_rx).await;
                });
                if let Ok(mut guard) = self.mic_forward_task.lock() {
                    *guard = Some(forward_task);
                }
                self.set_listening(true).await
            }
            Ok(Err(err)) => {
                self.join_mic_capture().await;
                eprintln!("microphone capture unavailable: {err}");
                self.emit_error(&format!("microphone unavailable: {err}"));
                self.set_listening(false).await
            }
            Err(_) => {
                self.join_mic_capture().await;
                eprintln!("microphone capture thread exited unexpectedly");
                self.emit_error("microphone capture thread exited unexpectedly");
                self.set_listening(false).await
            }
        }
    }

    pub fn force_stop_now(&self) {
        self.stop_mic_capture_signal();
        self.speaking_flag.store(false, Ordering::Release);
        self.speaking_until_ms.store(0, Ordering::Release);
        let _ = self.cmd_tx.try_send(VoiceCmd::ForceStop);
    }

    pub async fn record_turn(
        &self,
        transcript: ScrubbedText,
        outcome_label: String,
        latency_ms: u32,
    ) -> Option<TurnSummary> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(VoiceCmd::RecordTurn {
                text: transcript,
                outcome_label,
                latency_ms,
                reply,
            })
            .await
            .ok()?;
        rx.await.ok()
    }

    async fn record_turn_with_id(
        &self,
        turn_id: TurnId,
        transcript: ScrubbedText,
        outcome_label: String,
        latency_ms: u32,
    ) -> Option<TurnSummary> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(VoiceCmd::RecordTurnWithId {
                turn_id,
                text: transcript,
                outcome_label,
                latency_ms,
                reply,
            })
            .await
            .ok()?;
        rx.await.ok()
    }

    pub async fn process_utterance_pcm(&self, pcm_16k: &[f32]) -> Option<TurnSummary> {
        let ctx = self.turn_ctx.as_ref()?;
        if pcm_16k.is_empty() || ctx.kill_switch.is_halted() {
            return None;
        }
        let started = std::time::Instant::now();
        let turn_id = self.alloc_turn_id().await?;

        let pcm_owned = pcm_16k.to_vec();
        let runtime_slot = Arc::clone(&self.voice_runtime);
        let stt_result = tokio::task::spawn_blocking(move || {
            let mut guard = runtime_slot.lock().ok()?;
            let runtime = guard.as_mut()?;
            Some(runtime.transcribe(turn_id, SpokenLang::En, &pcm_owned))
        })
        .await;

        let stt_result = match stt_result {
            Ok(Some(res)) => res,
            Ok(None) => return None,
            Err(err) => {
                let scrubbed = ctx.redactor.scrub(&format!("voice stt task failed: {err}"));
                eprintln!("{}", scrubbed.as_str());
                let _ = ctx.events_tx.send(UiEvent::Error { message: scrubbed });
                return None;
            }
        };

        let transcript = match stt_result {
            Ok(VoiceEvent::UtteranceReady { transcript, .. }) => transcript,
            Ok(VoiceEvent::Halted { .. }) => return None,
            Err(err) => {
                let scrubbed = ctx.redactor.scrub(&format!("voice transcribe failed: {err}"));
                eprintln!("{}", scrubbed.as_str());
                let _ = ctx.events_tx.send(UiEvent::Error { message: scrubbed });
                return None;
            }
        };
        if transcript.as_str().trim().is_empty() {
            return None;
        }

        let reply_lang = detect_spoken_lang(transcript.as_str());
        if let Some((active_spoke, active_task_id)) = ctx.workers.active_desktop_task() {
            match classify_live_steering(transcript.as_str(), true, false) {
                LiveSteeringAction::HaltAll => {
                    let emitted = ctx.dispatcher.execute_halt(HaltSource::VoiceCommand).await;
                    let latency_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
                    let turn = self
                        .record_turn_with_id(
                            turn_id,
                            transcript,
                            "halt_automation".to_string(),
                            latency_ms,
                        )
                        .await?;
                    for ev in emitted {
                        let _ = ctx.events_tx.send(ev);
                    }
                    let _ = ctx.events_tx.send(UiEvent::TurnRecorded { turn: turn.clone() });
                    self.force_stop_now();
                    return Some(turn);
                }
                LiveSteeringAction::PauseActiveTask => {
                    let _ = ctx.workers.send_desktop_control(
                        &active_spoke,
                        active_task_id,
                        TaskControlCmd::Pause,
                    );
                    let latency_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
                    let turn = self
                        .record_turn_with_id(turn_id, transcript, "paused_task".to_string(), latency_ms)
                        .await?;
                    let _ = ctx.events_tx.send(UiEvent::TurnRecorded { turn: turn.clone() });
                    return Some(turn);
                }
                LiveSteeringAction::SteerActiveTask { correction } => {
                    let _ = ctx.workers.send_desktop_control(
                        &active_spoke,
                        active_task_id,
                        TaskControlCmd::Steer { correction },
                    );
                    let latency_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
                    let turn = self
                        .record_turn_with_id(turn_id, transcript, "steered_task".to_string(), latency_ms)
                        .await?;
                    let _ = ctx.events_tx.send(UiEvent::TurnRecorded { turn: turn.clone() });
                    return Some(turn);
                }
                LiveSteeringAction::QueueNewUtterance => {}
            }
        }
        let (outcome_label, mut emitted) = ctx
            .dispatcher
            .submit_utterance(&transcript, None, TaskOrigin::Voice)
            .await;
        let halted_now = ctx.kill_switch.is_halted() || outcome_label == "halt_automation";
        let latency_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
        let turn = self
            .record_turn_with_id(turn_id, transcript, outcome_label.clone(), latency_ms)
            .await?;
        emitted.push(UiEvent::TurnRecorded { turn: turn.clone() });
        for ev in emitted {
            let _ = ctx.events_tx.send(ev);
        }
        if halted_now {
            self.force_stop_now();
            return Some(turn);
        }

        let (listening, _) = self.set_speaking(true).await;
        let _ = ctx.events_tx.send(UiEvent::VoiceStateChanged {
            listening,
            speaking: true,
        });

        let confirmation = ctx
            .redactor
            .scrub(&short_confirmation_for_outcome(&outcome_label, reply_lang));
        let runtime_slot = Arc::clone(&self.voice_runtime);
        let speak_result = tokio::task::spawn_blocking(move || {
            let mut guard = runtime_slot.lock().ok()?;
            let runtime = guard.as_mut()?;
            Some(runtime.speak(turn_id, reply_lang, &confirmation))
        })
        .await;
        match speak_result {
            Ok(Some(Ok(report))) => {
                let halted_or_cancelled =
                    report.halted || report.cancelled || ctx.kill_switch.is_halted();
                update_speaking_drain_window(
                    &self.speaking_until_ms,
                    self.voice_handle.as_ref(),
                    turn_id,
                    report.pushed_samples,
                    halted_or_cancelled,
                    monotonic_now_ms(),
                );
            }
            Ok(Some(Err(err))) => {
                self.speaking_until_ms.store(0, Ordering::Release);
                let scrubbed = ctx.redactor.scrub(&format!("voice speak failed: {err}"));
                eprintln!("{}", scrubbed.as_str());
                let _ = ctx.events_tx.send(UiEvent::Error { message: scrubbed });
            }
            Err(err) => {
                self.speaking_until_ms.store(0, Ordering::Release);
                let scrubbed = ctx.redactor.scrub(&format!("voice tts task failed: {err}"));
                eprintln!("{}", scrubbed.as_str());
                let _ = ctx.events_tx.send(UiEvent::Error { message: scrubbed });
            }
            Ok(None) => {
                self.speaking_until_ms.store(0, Ordering::Release);
            }
        }

        let (listening_after, _) = self.set_speaking(false).await;
        let _ = ctx.events_tx.send(UiEvent::VoiceStateChanged {
            listening: listening_after,
            speaking: false,
        });

        Some(turn)
    }

    pub async fn process_partial_pcm(&self, pcm_16k: &[f32]) -> Option<LiveSteeringAction> {
        let ctx = self.turn_ctx.as_ref()?;
        if pcm_16k.is_empty() || ctx.kill_switch.is_halted() {
            return None;
        }
        let active = ctx.workers.active_desktop_task()?;
        let pcm_owned = pcm_16k.to_vec();
        let runtime_slot = Arc::clone(&self.voice_runtime);
        let partial = tokio::task::spawn_blocking(move || {
            let mut guard = runtime_slot.lock().ok()?;
            let runtime = guard.as_mut()?;
            runtime.transcribe_partial(&pcm_owned).ok()
        })
        .await
        .ok()??;
        let action = classify_live_steering(partial.as_str(), true, true);
        match action {
            LiveSteeringAction::HaltAll => {
                let emitted = ctx.dispatcher.execute_halt(HaltSource::VoiceCommand).await;
                for ev in emitted {
                    let _ = ctx.events_tx.send(ev);
                }
                self.force_stop_now();
            }
            LiveSteeringAction::PauseActiveTask => {
                let _ = ctx
                    .workers
                    .send_desktop_control(&active.0, active.1, TaskControlCmd::Pause);
            }
            LiveSteeringAction::SteerActiveTask { .. }
            | LiveSteeringAction::QueueNewUtterance => {}
        }
        Some(action)
    }

    pub async fn shutdown(&self) {
        self.force_stop_now();
        self.join_mic_capture().await;
        let runtime_slot = Arc::clone(&self.voice_runtime);
        let _ = tokio::task::spawn_blocking(move || {
            let taken = runtime_slot.lock().ok().and_then(|mut guard| guard.take());
            if let Some(runtime) = taken {
                let _ = runtime.shutdown();
            }
        })
        .await;
        if let Ok(mut guard) = self.cpal_output.lock() {
            guard.take();
        }
    }
}

#[derive(Clone)]
pub struct SecretPlaneActor {
    watch_rx: watch::Receiver<Arc<SecretPlaneStatus>>,
}

pub(crate) struct SecretPlaneSpawnArgs {
    vault_name: String,
    bindings: Vec<OpSecretRef>,
    vault: Option<Arc<SecretVault>>,
    lazy_vault_rx: Option<oneshot::Receiver<Option<Arc<SecretVault>>>>,
    shared_vault_slot: Arc<Mutex<Option<Arc<SecretVault>>>>,
    events_tx: Option<broadcast::Sender<UiEvent>>,
    enable_refresh: bool,
    refresh_interval: Duration,
}

impl SecretPlaneActor {
    pub fn spawn(
        vault_name: String,
        bindings: Vec<OpSecretRef>,
        vault: Option<Arc<SecretVault>>,
        events_tx: Option<broadcast::Sender<UiEvent>>,
        enable_refresh: bool,
        refresh_interval: Duration,
    ) -> Self {
        Self::spawn_with_lazy_vault(SecretPlaneSpawnArgs {
            vault_name,
            bindings,
            vault,
            lazy_vault_rx: None,
            shared_vault_slot: Arc::new(Mutex::new(None)),
            events_tx,
            enable_refresh,
            refresh_interval,
        })
    }

    pub(crate) fn spawn_with_lazy_vault(args: SecretPlaneSpawnArgs) -> Self {
        let SecretPlaneSpawnArgs {
            vault_name,
            bindings,
            vault,
            mut lazy_vault_rx,
            shared_vault_slot,
            events_tx,
            enable_refresh,
            refresh_interval,
        } = args;
        if let Some(ref existing) = vault {
            if let Ok(mut slot) = shared_vault_slot.lock() {
                *slot = Some(Arc::clone(existing));
            }
        }
        let initial = build_secret_plane_status(&vault_name, &bindings, false);
        let (tx_watch, watch_rx) = watch::channel(Arc::new(initial.clone()));

        if enable_refresh {
            tokio::spawn(async move {
                let mut current_vault = vault;
                let mut last = initial;
                let mut ticker = tokio::time::interval(refresh_interval);
                loop {
                    tokio::select! {
                        _ = ticker.tick() => {}
                        res = async {
                            match &mut lazy_vault_rx {
                                Some(rx) => rx.await,
                                None => std::future::pending().await,
                            }
                        }, if lazy_vault_rx.is_some() => {
                            lazy_vault_rx = None;
                            match res {
                                Ok(Some(loaded)) => {
                                    if let Ok(mut slot) = shared_vault_slot.lock() {
                                        *slot = Some(Arc::clone(&loaded));
                                    }
                                    current_vault = Some(loaded);
                                }
                                Ok(None) | Err(_) => continue,
                            }
                        }
                    }
                    let ssh = SecretVault::probe_ssh_agent();
                    let healthy = match &current_vault {
                        Some(v) => v.health_check().await.unwrap_or(false),
                        None => false,
                    };
                    let next = SecretPlaneStatus {
                        backend: "op-cli".to_string(),
                        vault_name: vault_name.clone(),
                        ssh_agent_detected: ssh.available,
                        rate_limit_remaining: None,
                        bindings: bindings
                            .iter()
                            .map(|r| SecretBindingHealthView {
                                ref_uri: r.canonical_uri(),
                                healthy,
                                rate_limit_remaining: None,
                            })
                            .collect(),
                    };
                    if next != last {
                        last = next.clone();
                        let _ = tx_watch.send(Arc::new(next.clone()));
                        if let Some(tx) = &events_tx {
                            let _ = tx.send(UiEvent::SecretPlaneUpdated { secret_plane: next });
                        }
                    }
                }
            });
        }

        Self { watch_rx }
    }

    pub fn snapshot(&self) -> Arc<SecretPlaneStatus> {
        self.watch_rx.borrow().clone()
    }
}

pub fn build_secret_plane_status(
    vault_name: &str,
    bindings: &[OpSecretRef],
    healthy: bool,
) -> SecretPlaneStatus {
    let ssh = SecretVault::probe_ssh_agent();
    SecretPlaneStatus {
        backend: "op-cli".to_string(),
        vault_name: vault_name.to_string(),
        ssh_agent_detected: ssh.available,
        rate_limit_remaining: None,
        bindings: bindings
            .iter()
            .map(|r| SecretBindingHealthView {
                ref_uri: r.canonical_uri(),
                healthy,
                rate_limit_remaining: None,
            })
            .collect(),
    }
}

pub type McuPortScanner = Arc<dyn Fn() -> Vec<McuDeviceDescriptor> + Send + Sync>;

struct ScreenWatcherInit {
    local_spoke_id: Option<SpokeId>,
    inspector: Option<Arc<dyn WindowInspector>>,
    capturer: Option<Arc<dyn FrameCapturer>>,
    triage_backend: Option<Arc<dyn ScreenTriageBackend>>,
    clef_model_path: Option<PathBuf>,
    clef_mmproj_path: Option<PathBuf>,
    clef_endpoint: Option<String>,
    clef_auth: EndpointAuth,
    secret_vault: Arc<Mutex<Option<Arc<SecretVault>>>>,
    vlm_client_slot: Arc<AsyncMutex<Option<CachedVlmClient>>>,
    vlm_residency_mode: VlmResidencyMode,
    poll_interval: Duration,
    kill_switch: KillSwitchLatch,
    redactor: SecretRedactor,
    events_tx: broadcast::Sender<UiEvent>,
}

#[derive(Clone)]
pub struct ScreenWatcherActor {
    status_tx: watch::Sender<Arc<ScreenWatcherStatus>>,
    status_rx: watch::Receiver<Arc<ScreenWatcherStatus>>,
    status_lock: Arc<AsyncMutex<()>>,
    triage_backend_slot: Arc<AsyncMutex<Option<Arc<dyn ScreenTriageBackend>>>>,
    pipeline_slot: Arc<AsyncMutex<Option<Arc<PrivacyGatedScreenPipeline>>>>,
    remote_blocked_count: Arc<AtomicU64>,
    poll_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    shutdown_tx: watch::Sender<bool>,
    shutdown_rx: watch::Receiver<bool>,
    init: Arc<ScreenWatcherInit>,
}

impl ScreenWatcherActor {
    fn spawn(init: ScreenWatcherInit, initial_enabled: bool) -> Self {
        let (status_tx, status_rx) = watch::channel(Arc::new(ScreenWatcherStatus::default()));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let actor = Self {
            status_tx,
            status_rx,
            status_lock: Arc::new(AsyncMutex::new(())),
            triage_backend_slot: Arc::new(AsyncMutex::new(None)),
            pipeline_slot: Arc::new(AsyncMutex::new(None)),
            remote_blocked_count: Arc::new(AtomicU64::new(0)),
            poll_task: Arc::new(Mutex::new(None)),
            shutdown_tx,
            shutdown_rx,
            init: Arc::new(init),
        };
        if initial_enabled {
            let startup_actor = actor.clone();
            tokio::spawn(async move {
                let _ = startup_actor.set_enabled(true).await;
            });
        }
        actor
    }

    pub fn snapshot(&self) -> Arc<ScreenWatcherStatus> {
        self.status_rx.borrow().clone()
    }

    fn cancel_poll_task(&self) {
        if let Ok(mut guard) = self.poll_task.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
    }

    async fn publish_status(
        &self,
        enabled: Option<bool>,
        blocked_count: Option<u64>,
        last_verdict: Option<ScreenTriageView>,
        last_error: Option<Option<ScrubbedText>>,
    ) -> ScreenWatcherStatus {
        let _guard = self.status_lock.lock().await;
        let current = (**self.status_rx.borrow()).clone();
        let next = ScreenWatcherStatus {
            enabled: enabled.unwrap_or(current.enabled),
            backend: current.backend,
            blocked_count: blocked_count.unwrap_or(current.blocked_count),
            last_verdict: last_verdict.or(current.last_verdict),
            last_error: match last_error {
                Some(err) => err,
                None => current.last_error,
            },
        };
        let _ = self.status_tx.send(Arc::new(next.clone()));
        next
    }

    async fn ensure_triage_backend(&self) -> Result<Arc<dyn ScreenTriageBackend>, String> {
        let mut shutdown_rx = self.shutdown_rx.clone();
        if *shutdown_rx.borrow() {
            return Err("Screen watcher shutting down".to_string());
        }
        {
            let guard = tokio::select! {
                g = self.triage_backend_slot.lock() => g,
                _ = shutdown_rx.changed() => {
                    return Err("Screen watcher shutting down".to_string());
                }
            };
            if *shutdown_rx.borrow() {
                return Err("Screen watcher shutting down".to_string());
            }
            if let Some(existing) = guard.as_ref() {
                return Ok(Arc::clone(existing));
            }
        }

        let local_clef_paths = if self.init.triage_backend.is_none()
            && self.init.clef_endpoint.is_none()
        {
            let (model_path, mmproj_path) = match (
                self.init.clef_model_path.clone(),
                self.init.clef_mmproj_path.clone(),
            ) {
                (Some(model), Some(mmproj)) => (model, mmproj),
                _ => resolve_clef_model_paths().ok_or_else(|| {
                    "Clef-Flash model files not found; pass --clef-model and --clef-mmproj"
                        .to_string()
                })?,
            };
            if !model_path.is_file() || !mmproj_path.is_file() {
                return Err(format!(
                    "Clef-Flash model files not found: {}, {}",
                    model_path.display(),
                    mmproj_path.display()
                ));
            }
            let res = crate::workers::probe_host_vlm_resources(true);
            let _ = self.maybe_evict_vlm_for_resources(res).await?;
            Some((model_path, mmproj_path))
        } else {
            None
        };

        let mut slot = tokio::select! {
            guard = self.triage_backend_slot.lock() => guard,
            _ = shutdown_rx.changed() => {
                return Err("Screen watcher shutting down".to_string());
            }
        };
        if *shutdown_rx.borrow() {
            return Err("Screen watcher shutting down".to_string());
        }
        if let Some(existing) = slot.as_ref() {
            return Ok(Arc::clone(existing));
        }

        let triage_backend: Arc<dyn ScreenTriageBackend> =
            if let Some(backend) = self.init.triage_backend.clone() {
                backend
            } else if let Some(endpoint) = self.init.clef_endpoint.as_deref() {
                let vault = self.init.secret_vault.lock().ok().and_then(|g| g.clone());
                let client = ClefSystemOneClient::with_endpoint_auth(
                    endpoint,
                    self.init.clef_auth.clone(),
                    vault,
                    DEFAULT_CLEF_REQUEST_TIMEOUT,
                    self.init.kill_switch.clone(),
                )
                .map_err(|err| err.to_string())?;
                Arc::new(client)
            } else {
                let (model_path, mmproj_path) = local_clef_paths.ok_or_else(|| {
                    "Clef-Flash model files not found; pass --clef-model and --clef-mmproj"
                        .to_string()
                })?;
                let client = tokio::select! {
                    res = ClefSystemOneClient::start_with_llama(
                        &model_path,
                        &mmproj_path,
                        DEFAULT_CLEF_STARTUP_TIMEOUT,
                        DEFAULT_CLEF_REQUEST_TIMEOUT,
                        self.init.kill_switch.clone(),
                    ) => res.map_err(|err| err.to_string())?,
                    _ = shutdown_rx.changed() => {
                        return Err("Screen watcher shutting down".to_string());
                    }
                };
                Arc::new(client)
            };

        *slot = Some(Arc::clone(&triage_backend));
        Ok(triage_backend)
    }

    async fn ensure_pipeline(&self) -> Result<Arc<PrivacyGatedScreenPipeline>, String> {
        let mut shutdown_rx = self.shutdown_rx.clone();
        if *shutdown_rx.borrow() {
            return Err("Screen watcher shutting down".to_string());
        }
        {
            let guard = tokio::select! {
                g = self.pipeline_slot.lock() => g,
                _ = shutdown_rx.changed() => {
                    return Err("Screen watcher shutting down".to_string());
                }
            };
            if *shutdown_rx.borrow() {
                return Err("Screen watcher shutting down".to_string());
            }
            if let Some(existing) = guard.as_ref() {
                return Ok(Arc::clone(existing));
            }
        }

        let triage_backend = self.ensure_triage_backend().await?;

        let mut slot = tokio::select! {
            guard = self.pipeline_slot.lock() => guard,
            _ = shutdown_rx.changed() => {
                return Err("Screen watcher shutting down".to_string());
            }
        };
        if *shutdown_rx.borrow() {
            return Err("Screen watcher shutting down".to_string());
        }
        if let Some(existing) = slot.as_ref() {
            return Ok(Arc::clone(existing));
        }

        let inspector = self
            .init
            .inspector
            .clone()
            .unwrap_or_else(|| Arc::new(MacOsWindowInspector));
        let capturer = self
            .init
            .capturer
            .clone()
            .unwrap_or_else(|| Arc::new(MacOsScreenCapturer));

        let pipeline = Arc::new(PrivacyGatedScreenPipeline::new(
            inspector,
            capturer,
            triage_backend,
            BlockedAppSet::security_defaults(),
            self.init.kill_switch.clone(),
            Arc::new(self.init.redactor.clone()),
        ));
        *slot = Some(Arc::clone(&pipeline));
        Ok(pipeline)
    }

    async fn total_blocked_count(&self, local_blocked: Option<u64>) -> u64 {
        let local = match local_blocked {
            Some(count) => count,
            None => self
                .pipeline_slot
                .lock()
                .await
                .as_ref()
                .map(|p| p.blocked_count())
                .unwrap_or(0),
        };
        local.saturating_add(self.remote_blocked_count.load(Ordering::Relaxed))
    }

    pub async fn set_enabled(&self, enabled: bool) -> ScreenWatcherStatus {
        let _guard = self.status_lock.lock().await;
        let effective_enabled =
            enabled && !self.init.kill_switch.is_halted() && !*self.shutdown_rx.borrow();
        let current = (**self.status_rx.borrow()).clone();
        let next = ScreenWatcherStatus {
            enabled: effective_enabled,
            backend: current.backend,
            blocked_count: current.blocked_count,
            last_verdict: current.last_verdict,
            last_error: current.last_error,
        };
        let _ = self.status_tx.send(Arc::new(next.clone()));

        if let Ok(mut guard) = self.poll_task.lock() {
            if effective_enabled
                && !self.init.kill_switch.is_halted()
                && !*self.shutdown_rx.borrow()
            {
                let actor = self.clone();
                let interval = self.init.poll_interval.max(Duration::from_millis(50));
                let mut shutdown_rx = self.shutdown_rx.clone();
                let handle = tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            _ = tokio::time::sleep(interval) => {}
                            _ = shutdown_rx.changed() => break,
                        }
                        if actor.init.kill_switch.is_halted()
                            || !actor.snapshot().enabled
                            || *shutdown_rx.borrow()
                        {
                            break;
                        }
                        if let Some(next) = actor
                            .triage_with_trigger(
                                TriageTrigger::BackgroundTick,
                                actor.init.local_spoke_id.as_ref(),
                            )
                            .await
                        {
                            if !*shutdown_rx.borrow() {
                                let _ = actor
                                    .init
                                    .events_tx
                                    .send(UiEvent::ScreenWatcherUpdated { status: next });
                            }
                        }
                    }
                });
                if let Some(prev) = guard.replace(handle) {
                    prev.abort();
                }
            } else if let Some(prev) = guard.take() {
                prev.abort();
            }
        }
        next
    }

    pub async fn pause_on_halt(&self) -> Option<ScreenWatcherStatus> {
        let _guard = self.status_lock.lock().await;
        self.cancel_poll_task();
        let current = (**self.status_rx.borrow()).clone();
        if !current.enabled {
            return None;
        }
        let next = ScreenWatcherStatus {
            enabled: false,
            backend: current.backend,
            blocked_count: current.blocked_count,
            last_verdict: current.last_verdict,
            last_error: current.last_error,
        };
        let _ = self.status_tx.send(Arc::new(next.clone()));
        Some(next)
    }

    pub async fn triage_once(&self) -> ScreenWatcherStatus {
        let local_spoke = self.init.local_spoke_id.clone();
        self.triage_once_for_spoke(local_spoke.as_ref()).await
    }

    pub async fn triage_once_for_spoke(&self, spoke_id: Option<&SpokeId>) -> ScreenWatcherStatus {
        self.triage_with_trigger(TriageTrigger::ExplicitUserRequest, spoke_id)
            .await
            .unwrap_or_else(|| (*self.snapshot()).clone())
    }

    async fn triage_with_trigger(
        &self,
        trigger: TriageTrigger,
        spoke_id: Option<&SpokeId>,
    ) -> Option<ScreenWatcherStatus> {
        let mut shutdown_rx = self.shutdown_rx.clone();
        if *shutdown_rx.borrow() {
            return None;
        }
        if self.init.kill_switch.is_halted() {
            let err = self
                .init
                .redactor
                .scrub("Screen triage refused: halted by kill switch");
            return Some(self.publish_status(None, None, None, Some(Some(err))).await);
        }

        let pipeline = match self.ensure_pipeline().await {
            Ok(p) => p,
            Err(err) => {
                if *shutdown_rx.borrow() {
                    return None;
                }
                let scrubbed = self
                    .init
                    .redactor
                    .scrub(&format!("Clef-Flash unavailable: {err}"));
                return Some(
                    self.publish_status(None, None, None, Some(Some(scrubbed)))
                        .await,
                );
            }
        };

        if *shutdown_rx.borrow() {
            return None;
        }
        if self.init.kill_switch.is_halted() {
            let err = self
                .init
                .redactor
                .scrub("Screen triage refused: halted by kill switch");
            return Some(self.publish_status(None, None, None, Some(Some(err))).await);
        }

        let capture_res = tokio::select! {
            res = pipeline.capture_and_triage_with_trigger("autarky-one brain", trigger, spoke_id) => res,
            _ = shutdown_rx.changed() => return None,
        };

        let blocked_count = self.total_blocked_count(Some(pipeline.blocked_count())).await;
        match capture_res {
            Ok(TriageOutcome::UnchangedSkipped { .. }) => None,
            Ok(TriageOutcome::Evaluated(verdict)) => Some(
                self.publish_status(None, Some(blocked_count), Some(verdict), Some(None))
                    .await,
            ),
            Err(ScreenCaptureError::Halted) => {
                let err = self
                    .init
                    .redactor
                    .scrub("Screen triage refused: halted by kill switch");
                Some(
                    self.publish_status(None, Some(blocked_count), None, Some(Some(err)))
                        .await,
                )
            }
            Err(err) => {
                let scrubbed = self
                    .init
                    .redactor
                    .scrub(&format!("Screen triage error: {err}"));
                Some(
                    self.publish_status(None, Some(blocked_count), None, Some(Some(scrubbed)))
                        .await,
                )
            }
        }
    }

    pub async fn record_remote_privacy_block(&self, verdict: ScreenTriageView) -> ScreenWatcherStatus {
        self.remote_blocked_count.fetch_add(1, Ordering::Relaxed);
        let blocked_count = self.total_blocked_count(None).await;
        self.publish_status(None, Some(blocked_count), Some(verdict), Some(None))
            .await
    }

    pub async fn triage_remote_frame(
        &self,
        spoke_id: &SpokeId,
        app_name: &str,
        frame: RedactedFrame,
        state_prefix: &str,
    ) -> ScreenWatcherStatus {
        let mut shutdown_rx = self.shutdown_rx.clone();
        if *shutdown_rx.borrow() {
            return (*self.snapshot()).clone();
        }
        if self.init.kill_switch.is_halted() {
            let err = self
                .init
                .redactor
                .scrub("Screen triage refused: halted by kill switch");
            return self.publish_status(None, None, None, Some(Some(err))).await;
        }
        let backend = match self.ensure_triage_backend().await {
            Ok(b) => b,
            Err(err) => {
                let scrubbed = self
                    .init
                    .redactor
                    .scrub(&format!("Clef-Flash unavailable: {err}"));
                return self
                    .publish_status(None, None, None, Some(Some(scrubbed)))
                    .await;
            }
        };
        let scrubbed_prefix = self.init.redactor.scrub(state_prefix);
        let scrubbed_app = self.init.redactor.scrub(app_name);
        let state_summary = if scrubbed_app.as_str().trim().is_empty() {
            scrubbed_prefix.as_str().to_string()
        } else {
            format!("{} | app={}", scrubbed_prefix.as_str(), scrubbed_app.as_str())
        };
        let captured_at_ms = frame.captured_at_ms();
        let triage_res = tokio::select! {
            res = backend.triage_screen(
                &state_summary,
                app_name,
                &frame,
                captured_at_ms,
                &self.init.redactor,
            ) => res,
            _ = shutdown_rx.changed() => return (*self.snapshot()).clone(),
        };
        let blocked_count = self.total_blocked_count(None).await;
        match triage_res {
            Ok(verdict) => {
                let tagged = verdict.with_spoke_id(Some(spoke_id.clone()));
                self.publish_status(None, Some(blocked_count), Some(tagged), Some(None))
                    .await
            }
            Err(err) => {
                let scrubbed = self
                    .init
                    .redactor
                    .scrub(&format!("Screen triage error: {err}"));
                self.publish_status(None, Some(blocked_count), None, Some(Some(scrubbed)))
                    .await
            }
        }
    }

    pub async fn is_clef_resident(&self) -> bool {
        self.triage_backend_slot.lock().await.is_some()
    }

    pub async fn unload_vlm_client(&self) {
        let mut vlm_slot = self.init.vlm_client_slot.lock().await;
        vlm_slot.take();
    }

    pub async fn maybe_evict_vlm_for_resources(
        &self,
        res: VlmHostResources,
    ) -> Result<bool, String> {
        let mut vlm_slot = self.init.vlm_client_slot.lock().await;
        let Some(cached) = vlm_slot.as_ref() else {
            return Ok(false);
        };
        if !cached.uses_local_vram {
            return Ok(false);
        }
        match VlmPlacementPolicy::evaluate(self.init.vlm_residency_mode, res) {
            VlmPlacementDecision::ExclusiveSwapRequired { .. } => {
                vlm_slot.take();
                Ok(true)
            }
            VlmPlacementDecision::InsufficientMemory {
                required_gib,
                available_gib,
            } => Err(format!(
                "insufficient memory for Clef-Flash with resident VLM: required {required_gib:.2} GiB, budget {available_gib:.2} GiB"
            )),
            VlmPlacementDecision::CoResidentAllowed { .. } => Ok(false),
        }
    }

    pub async fn unload_clef_backend(&self) {
        let was_enabled = self.snapshot().enabled;
        let status = self.set_enabled(false).await;
        if was_enabled && !*self.shutdown_rx.borrow() {
            let _ = self
                .init
                .events_tx
                .send(UiEvent::ScreenWatcherUpdated { status });
        }
        let mut slot = self.pipeline_slot.lock().await;
        slot.take();
        drop(slot);
        let mut backend_slot = self.triage_backend_slot.lock().await;
        backend_slot.take();
    }

    pub async fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        self.unload_clef_backend().await;
    }
}

fn descriptors_to_mcu_views(
    descriptors: Vec<McuDeviceDescriptor>,
    previous: &[McuPortView],
) -> Vec<McuPortView> {
    descriptors
        .into_iter()
        .map(|desc| {
            let port_str = desc.port.as_str().to_string();
            let prev = previous.iter().find(|item| item.port == port_str);
            McuPortView {
                port: port_str,
                label: desc.label,
                last_status: prev.and_then(|item| item.last_status.clone()),
                last_status_tone: prev.and_then(|item| item.last_status_tone),
                last_telemetry: prev.and_then(|item| item.last_telemetry.clone()),
            }
        })
        .collect()
}

fn format_mcu_telemetry(
    telemetry: McuTelemetry,
    redactor: &SecretRedactor,
) -> (String, McuStatusTone, Option<ScrubbedText>, Option<ScrubbedText>) {
    match telemetry {
        McuTelemetry::Pong => ("pong".to_string(), McuStatusTone::Ok, None, None),
        McuTelemetry::PinState { pin, high } => {
            let state = if high { "high" } else { "low" };
            (
                format!("pin {pin} {state}"),
                McuStatusTone::Ok,
                Some(redactor.scrub(&format!("gpio{pin}={}", if high { 1 } else { 0 }))),
                None,
            )
        }
        McuTelemetry::Reading { sensor, value } => (
            "reading".to_string(),
            McuStatusTone::Ok,
            Some(redactor.scrub(&format!("{sensor}={value}"))),
            None,
        ),
        McuTelemetry::LeaseApplied { target_id } => (
            "lease applied".to_string(),
            McuStatusTone::Ok,
            Some(redactor.scrub(&target_id)),
            None,
        ),
        McuTelemetry::Fault { reason } => {
            let scrubbed = redactor.scrub(&reason);
            let status = format!("error: {}", scrubbed.as_str());
            (status, McuStatusTone::Bad, None, Some(scrubbed))
        }
    }
}

#[derive(Clone)]
pub struct McuActor {
    ports_tx: watch::Sender<Arc<Vec<McuPortView>>>,
    ports_rx: watch::Receiver<Arc<Vec<McuPortView>>>,
    ports_lock: Arc<AsyncMutex<()>>,
    scan_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    io_timeout: Duration,
    kill_switch: KillSwitchLatch,
    redactor: SecretRedactor,
}

impl McuActor {
    fn spawn(
        scanner: Option<McuPortScanner>,
        scan_interval: Option<Duration>,
        events_tx: broadcast::Sender<UiEvent>,
        io_timeout: Duration,
        kill_switch: KillSwitchLatch,
        redactor: SecretRedactor,
    ) -> Self {
        let initial = match &scanner {
            Some(scan_fn) => descriptors_to_mcu_views(scan_fn(), &[]),
            None => Vec::new(),
        };
        let (ports_tx, ports_rx) = watch::channel(Arc::new(initial));
        let actor = Self {
            ports_tx,
            ports_rx,
            ports_lock: Arc::new(AsyncMutex::new(())),
            scan_task: Arc::new(Mutex::new(None)),
            io_timeout,
            kill_switch,
            redactor,
        };

        if let (Some(scan_fn), Some(interval)) = (scanner, scan_interval) {
            let scan_actor = actor.clone();
            let handle = tokio::spawn(async move {
                let mut ticker = tokio::time::interval(interval.max(Duration::from_millis(50)));
                ticker.tick().await;
                loop {
                    ticker.tick().await;
                    let scanner_clone = Arc::clone(&scan_fn);
                    let descriptors = tokio::task::spawn_blocking(move || scanner_clone())
                        .await
                        .unwrap_or_default();
                    if let Some(updated) = scan_actor.replace_scanned(descriptors).await {
                        let _ = events_tx.send(UiEvent::McuPortsUpdated { ports: updated });
                    }
                }
            });
            if let Ok(mut guard) = actor.scan_task.lock() {
                *guard = Some(handle);
            }
        }

        actor
    }

    pub fn snapshot(&self) -> Arc<Vec<McuPortView>> {
        self.ports_rx.borrow().clone()
    }

    async fn replace_scanned(
        &self,
        descriptors: Vec<McuDeviceDescriptor>,
    ) -> Option<Vec<McuPortView>> {
        let _guard = self.ports_lock.lock().await;
        let current = (**self.ports_rx.borrow()).clone();
        let next = descriptors_to_mcu_views(descriptors, &current);
        if next == current {
            return None;
        }
        let _ = self.ports_tx.send(Arc::new(next.clone()));
        Some(next)
    }

    async fn update_port_status(
        &self,
        port: &str,
        status: String,
        tone: McuStatusTone,
        telemetry: Option<ScrubbedText>,
        keep_existing_telemetry: bool,
    ) -> Option<Vec<McuPortView>> {
        let _guard = self.ports_lock.lock().await;
        let mut next = (**self.ports_rx.borrow()).clone();
        let entry = next.iter_mut().find(|item| item.port == port)?;
        entry.last_status = Some(status);
        entry.last_status_tone = Some(tone);
        if !keep_existing_telemetry || telemetry.is_some() {
            entry.last_telemetry = telemetry;
        }
        let _ = self.ports_tx.send(Arc::new(next.clone()));
        Some(next)
    }

    pub async fn execute_command(&self, port: &str, command: McuCommand) -> Vec<UiEvent> {
        let mut emitted = Vec::new();
        if self.kill_switch.is_halted() {
            if let Some(ports) = self
                .update_port_status(port, "halted".to_string(), McuStatusTone::Bad, None, true)
                .await
            {
                emitted.push(UiEvent::McuPortsUpdated { ports });
            }
            emitted.push(UiEvent::Error {
                message: self
                    .redactor
                    .scrub("MCU command refused: fleet is halted"),
            });
            return emitted;
        }

        let serial_port = match SerialPortPath::parse(port) {
            Ok(parsed) => parsed,
            Err(_) => {
                emitted.push(UiEvent::Error {
                    message: self
                        .redactor
                        .scrub(&format!("invalid serial port path: {port}")),
                });
                return emitted;
            }
        };

        let is_discovered = self
            .snapshot()
            .iter()
            .any(|entry| entry.port == serial_port.as_str());
        if !is_discovered {
            emitted.push(UiEvent::Error {
                message: self
                    .redactor
                    .scrub(&format!("MCU port not discovered: {}", serial_port.as_str())),
            });
            return emitted;
        }

        match McuBridge::send_command_to_port(&serial_port, &command, self.io_timeout).await {
            Ok(telemetry) => {
                let (status, tone, last_telemetry, err_msg) =
                    format_mcu_telemetry(telemetry, &self.redactor);
                let keep_existing = last_telemetry.is_none() && err_msg.is_none();
                if let Some(ports) = self
                    .update_port_status(
                        serial_port.as_str(),
                        status,
                        tone,
                        last_telemetry,
                        keep_existing,
                    )
                    .await
                {
                    emitted.push(UiEvent::McuPortsUpdated { ports });
                }
                if let Some(msg) = err_msg {
                    emitted.push(UiEvent::Error { message: msg });
                }
            }
            Err(McuError::Timeout(_)) => {
                if let Some(ports) = self
                    .update_port_status(
                        serial_port.as_str(),
                        "timeout".to_string(),
                        McuStatusTone::Bad,
                        None,
                        true,
                    )
                    .await
                {
                    emitted.push(UiEvent::McuPortsUpdated { ports });
                }
                emitted.push(UiEvent::Error {
                    message: self
                        .redactor
                        .scrub(&format!("MCU timeout on {}", serial_port.as_str())),
                });
            }
            Err(err) => {
                let scrubbed = self.redactor.scrub(&err.to_string());
                if let Some(ports) = self
                    .update_port_status(
                        serial_port.as_str(),
                        format!("error: {}", scrubbed.as_str()),
                        McuStatusTone::Bad,
                        None,
                        true,
                    )
                    .await
                {
                    emitted.push(UiEvent::McuPortsUpdated { ports });
                }
                emitted.push(UiEvent::Error { message: scrubbed });
            }
        }
        emitted
    }

    pub fn shutdown(&self) {
        if let Ok(mut guard) = self.scan_task.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
    }
}

pub struct BrainConfig {
    pub fleet_id: FleetId,
    pub manifest: Option<AutarkyManifest>,
    pub state_dir: Option<PathBuf>,
    pub brain_mesh_addr: Option<MeshBindAddr>,
    pub brain_pubkey: [u8; 32],
    pub vault_name: String,
    pub local_spoke_id: SpokeId,
    pub enable_orca_polling: bool,
    pub orca_poll_interval: Duration,
    pub enable_background_probes: bool,
    pub secret_refresh_interval: Duration,
    pub kill_switch: Option<KillSwitchLatch>,
    pub pair_ledger: Option<PairTokenLedger>,
    pub mesh_handle: Option<Arc<MeshServerHandle>>,
    pub allowlist: Option<PeerAllowlist>,
    pub allowlist_path: Option<PathBuf>,
    pub decisions: Option<Arc<DecisionEngine>>,
    pub voice_runtime: Option<VoiceRuntime>,
    pub voice_output: Option<CpalOutputHandle>,
    pub orca_provider: Option<Arc<OrcaProvider>>,
    pub secret_vault: Option<Arc<SecretVault>>,
    pub lazy_secret_vault: Option<oneshot::Receiver<Option<Arc<SecretVault>>>>,
    pub screen_inspector: Option<Arc<dyn WindowInspector>>,
    pub screen_capturer: Option<Arc<dyn FrameCapturer>>,
    pub screen_triage_backend: Option<Arc<dyn ScreenTriageBackend>>,
    pub clef_model_path: Option<PathBuf>,
    pub clef_mmproj_path: Option<PathBuf>,
    pub clef_endpoint: Option<String>,
    pub clef_auth: Option<EndpointAuth>,
    pub local_desktop_session: Option<Arc<SpokeDesktopSession>>,
    pub vlm_model: Option<Arc<dyn VisionToolModel>>,
    pub vlm_config: Option<VlmRuntimeConfig>,
    pub screen_watcher_enabled: bool,
    pub screen_poll_interval: Duration,
    pub mcu_port_scanner: Option<McuPortScanner>,
    pub mcu_scan_interval: Duration,
    pub mcu_io_timeout: Duration,
    pub remote_task_timeout: Duration,
    pub redactor: SecretRedactor,
}

impl Default for BrainConfig {
    fn default() -> Self {
        Self {
            fleet_id: FleetId::default_fleet(),
            manifest: None,
            state_dir: None,
            brain_mesh_addr: None,
            brain_pubkey: [0u8; 32],
            vault_name: "Autarky".to_string(),
            local_spoke_id: SpokeId::parse("local").expect("valid default spoke id"),
            enable_orca_polling: false,
            orca_poll_interval: Duration::from_secs(15),
            enable_background_probes: false,
            secret_refresh_interval: SECRET_REFRESH_INTERVAL,
            kill_switch: None,
            pair_ledger: None,
            mesh_handle: None,
            allowlist: None,
            allowlist_path: None,
            decisions: None,
            voice_runtime: None,
            voice_output: None,
            orca_provider: None,
            secret_vault: None,
            lazy_secret_vault: None,
            screen_inspector: None,
            screen_capturer: None,
            screen_triage_backend: None,
            clef_model_path: None,
            clef_mmproj_path: None,
            clef_endpoint: None,
            clef_auth: None,
            local_desktop_session: None,
            vlm_model: None,
            vlm_config: None,
            screen_watcher_enabled: false,
            screen_poll_interval: DEFAULT_SCREEN_POLL_INTERVAL,
            mcu_port_scanner: None,
            mcu_scan_interval: USB_SCAN_INTERVAL,
            mcu_io_timeout: DEFAULT_MCU_IO_TIMEOUT,
            remote_task_timeout: default_remote_task_timeout(),
            redactor: SecretRedactor::with_default_blocklist(),
        }
    }
}

#[derive(Clone)]
pub struct BrainRuntime {
    fleet_id: FleetId,
    local_spoke_id: SpokeId,
    pub kill_switch: KillSwitchLatch,
    pub registry: FleetRegistryActor,
    pub discovery: DiscoveryActor,
    pub sessions: SessionHubActor,
    pub voice: VoiceTurnActor,
    pub secrets: SecretPlaneActor,
    pub screen_watcher: ScreenWatcherActor,
    pub mcu: McuActor,
    pub workers: NodeWorkerPool,
    dispatcher: FleetDispatcher,
    _mesh_handle: Option<Arc<MeshServerHandle>>,
    mesh_bridge_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    redactor: SecretRedactor,
    events_tx: broadcast::Sender<UiEvent>,
}

impl BrainRuntime {
    pub fn spawn(config: BrainConfig) -> Self {
        let fleet_id = config.fleet_id;
        let kill_switch = config.kill_switch.unwrap_or_default();
        let (events_tx, _) = broadcast::channel(128);
        let (registry, binding_refs) = FleetRegistryActor::spawn_for_fleet(
            fleet_id.clone(),
            config.manifest.as_ref(),
            config.brain_mesh_addr,
            config.brain_pubkey,
            &config.local_spoke_id,
            config.state_dir.as_deref(),
            config.pair_ledger,
        );
        let usb_interval = config.enable_background_probes.then_some(USB_SCAN_INTERVAL);
        let discovery = DiscoveryActor::spawn_with_registry(
            Vec::new(),
            Some(config.local_spoke_id.clone()),
            Some(events_tx.clone()),
            usb_interval,
            Some(registry.subscribe_snapshot()),
        );
        let orca_provider = config.orca_provider.or_else(|| {
            config.enable_orca_polling.then(|| {
                let orca_cfg = OrcaProviderConfig::local_default(config.local_spoke_id.clone())
                    .with_redactor(config.redactor.clone());
                Arc::new(OrcaProvider::new(orca_cfg))
            })
        });
        let fleet = if config.enable_orca_polling {
            orca_provider.as_ref().map(|provider| {
                let mut agent_fleet = AgentFleet::new().with_redactor(config.redactor.clone());
                agent_fleet.register(provider.clone());
                Arc::new(agent_fleet)
            })
        } else {
            None
        };
        let sessions = SessionHubActor::spawn(
            fleet,
            kill_switch.clone(),
            registry.clone(),
            events_tx.clone(),
            config.orca_poll_interval,
        );
        let shared_vault_slot = Arc::new(Mutex::new(config.secret_vault.clone()));
        let checkpoint_store = config
            .state_dir
            .as_ref()
            .map(|dir| Arc::new(TaskCheckpointStore::new(dir.clone())));
        let vlm_uses_local_vram = config
            .vlm_config
            .as_ref()
            .is_none_or(|c| c.endpoint.is_none());
        let vlm_client_slot = Arc::new(AsyncMutex::new(config.vlm_model.map(|client| {
            CachedVlmClient {
                client,
                uses_local_vram: vlm_uses_local_vram,
            }
        })));
        let vlm_residency_mode = config
            .vlm_config
            .as_ref()
            .map(|c| c.residency_mode)
            .unwrap_or(VlmResidencyMode::Auto);
        let screen_watcher = ScreenWatcherActor::spawn(
            ScreenWatcherInit {
                local_spoke_id: Some(config.local_spoke_id.clone()),
                inspector: config.screen_inspector,
                capturer: config.screen_capturer,
                triage_backend: config.screen_triage_backend,
                clef_model_path: config.clef_model_path,
                clef_mmproj_path: config.clef_mmproj_path,
                clef_endpoint: config.clef_endpoint,
                clef_auth: config.clef_auth.unwrap_or_default(),
                secret_vault: Arc::clone(&shared_vault_slot),
                vlm_client_slot: Arc::clone(&vlm_client_slot),
                vlm_residency_mode,
                poll_interval: config.screen_poll_interval,
                kill_switch: kill_switch.clone(),
                redactor: config.redactor.clone(),
                events_tx: events_tx.clone(),
            },
            config.screen_watcher_enabled,
        );
        if let Some(ref session) = config.local_desktop_session {
            let snap = session.probe_capabilities();
            let caps = MeshCapabilities {
                tier: DeviceTier::TierACompute,
                profile: autarky_runtime::enabled_profile().to_string(),
                window_system: snap.window_system,
                session_boot_id: snap.session_boot_id,
                displays: snap.displays,
                can_capture_screen: snap.can_capture_screen,
                can_inject_input: snap.can_inject_input,
                can_render_overlay: snap.can_render_overlay,
                keyboard_layout: snap.keyboard_layout,
                permissions: snap.permissions,
            };
            let local_reg = registry.clone();
            let local_spoke = config.local_spoke_id.clone();
            let local_events = events_tx.clone();
            tokio::spawn(async move {
                if let Some(detail) = local_reg.update_capabilities(local_spoke.clone(), caps).await {
                    let _ = local_events.send(UiEvent::CapabilitiesUpdated {
                        spoke_id: local_spoke,
                        detail: Box::new(detail),
                    });
                }
            });
        }
        let worker_deps = Arc::new(WorkerExecutionDeps {
            fleet_id: fleet_id.clone(),
            local_spoke_id: config.local_spoke_id.clone(),
            kill_switch: kill_switch.clone(),
            registry: registry.clone(),
            screen_watcher: screen_watcher.clone(),
            orca_provider,
            mesh_handle: config.mesh_handle.as_ref().map(Arc::downgrade),
            checkpoint_store,
            local_desktop_session: config.local_desktop_session,
            vlm_client_slot,
            vlm_config: config.vlm_config,
            secret_vault: Arc::clone(&shared_vault_slot),
            redactor: config.redactor.clone(),
            events_tx: events_tx.clone(),
            remote_task_timeout: config.remote_task_timeout,
        });
        let workers = NodeWorkerPool::new(Arc::clone(&worker_deps));
        let dispatcher = FleetDispatcher::new(worker_deps, workers.clone(), config.decisions);
        let voice_ctx = VoiceTurnCtx {
            kill_switch: kill_switch.clone(),
            dispatcher: dispatcher.clone(),
            workers: workers.clone(),
            redactor: config.redactor.clone(),
            events_tx: events_tx.clone(),
        };
        let voice = VoiceTurnActor::spawn(
            config.voice_runtime,
            config.voice_output,
            Some(voice_ctx),
        );
        let secrets = SecretPlaneActor::spawn_with_lazy_vault(SecretPlaneSpawnArgs {
            vault_name: config.vault_name,
            bindings: binding_refs,
            vault: config.secret_vault,
            lazy_vault_rx: config.lazy_secret_vault,
            shared_vault_slot,
            events_tx: Some(events_tx.clone()),
            enable_refresh: config.enable_background_probes,
            refresh_interval: config.secret_refresh_interval,
        });
        let mcu_scanner = config.mcu_port_scanner.or_else(|| {
            config
                .enable_background_probes
                .then(|| -> McuPortScanner { Arc::new(McuBridge::scan_usb_serial_ports) })
        });
        let mcu_scan_interval = config
            .enable_background_probes
            .then_some(config.mcu_scan_interval);
        let mcu = McuActor::spawn(
            mcu_scanner,
            mcu_scan_interval,
            events_tx.clone(),
            config.mcu_io_timeout,
            kill_switch.clone(),
            config.redactor.clone(),
        );

        let mesh_bridge_task = if let Some(mesh_handle) = &config.mesh_handle {
            let mut mesh_rx = mesh_handle.subscribe_events();
            let mesh_broadcast = Arc::downgrade(mesh_handle);
            let mesh_registry = registry.clone();
            let mesh_secrets = secrets.clone();
            let mesh_voice = voice.clone();
            let mesh_workers = workers.clone();
            let mesh_screen = screen_watcher.clone();
            let mesh_kill_switch = kill_switch.clone();
            let mesh_events_tx = events_tx.clone();
            let mesh_allowlist = config.allowlist;
            let mesh_allowlist_path = config.allowlist_path;
            Some(tokio::spawn(async move {
                loop {
                    match mesh_rx.recv().await {
                        Ok(MeshEvent::PeerPaired {
                            spoke_id,
                            pubkey: _,
                            tier,
                            peer_mesh_ip,
                        }) => {
                            if let (Some(allowlist), Some(path)) =
                                (&mesh_allowlist, &mesh_allowlist_path)
                            {
                                let allowlist = allowlist.clone();
                                let path = path.clone();
                                match tokio::task::spawn_blocking(move || {
                                    allowlist.save_atomic(&path)
                                })
                                .await
                                {
                                    Ok(Ok(())) => {}
                                    Ok(Err(err)) => {
                                        eprintln!("failed to save allowlist: {err}");
                                    }
                                    Err(err) => {
                                        eprintln!("allowlist save task failed: {err}");
                                    }
                                }
                            }
                            let health = mesh_secrets.snapshot().bindings.clone();
                            let devices = mesh_registry
                                .upsert_peer_online(spoke_id, tier, peer_mesh_ip, health)
                                .await;
                            let _ = mesh_events_tx.send(UiEvent::LibraryUpdated { devices });
                        }
                        Ok(MeshEvent::PeerConnected {
                            spoke_id,
                            peer_mesh_ip,
                        }) => {
                            if let Some(devices) = mesh_registry
                                .update_peer_online(spoke_id, true, peer_mesh_ip)
                                .await
                            {
                                let _ = mesh_events_tx.send(UiEvent::LibraryUpdated { devices });
                            }
                        }
                        Ok(MeshEvent::PeerDisconnected { spoke_id }) => {
                            if let Some(devices) =
                                mesh_registry.update_peer_online(spoke_id, false, None).await
                            {
                                let _ = mesh_events_tx.send(UiEvent::LibraryUpdated { devices });
                            }
                        }
                        Ok(MeshEvent::Heartbeat {
                            spoke_id,
                            uptime_ms: _,
                            halted: _,
                        }) => {
                            if let Some(devices) =
                                mesh_registry.update_peer_online(spoke_id, true, None).await
                            {
                                let _ = mesh_events_tx.send(UiEvent::LibraryUpdated { devices });
                            }
                        }
                        Ok(MeshEvent::HaltReceived { epoch, source }) => {
                            mesh_voice.force_stop_now();
                            mesh_workers.halt_all(epoch);
                            let paused_screen = mesh_screen.pause_on_halt().await;
                            if let Some(mesh) = mesh_broadcast.upgrade() {
                                mesh.broadcast_halt(source, epoch);
                            }
                            let state = mesh_kill_switch.snapshot();
                            let _ = mesh_events_tx.send(UiEvent::KillSwitchChanged { state });
                            let _ = mesh_events_tx.send(UiEvent::VoiceStateChanged {
                                listening: false,
                                speaking: false,
                            });
                            if let Some(status) = paused_screen {
                                let _ = mesh_events_tx
                                    .send(UiEvent::ScreenWatcherUpdated { status });
                            }
                        }
                        Ok(MeshEvent::PeerCapabilitiesUpdated {
                            spoke_id,
                            capabilities,
                        }) => {
                            if let Some(detail) = mesh_registry
                                .update_capabilities(spoke_id.clone(), capabilities)
                                .await
                            {
                                let _ = mesh_events_tx.send(UiEvent::CapabilitiesUpdated {
                                    spoke_id,
                                    detail: Box::new(detail),
                                });
                            }
                        }
                        Ok(MeshEvent::PeerUserTakeover { spoke_id, at_ms: _ }) => {
                            mesh_workers.notify_user_takeover(&spoke_id);
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }))
        } else {
            None
        };

        let local_spoke_id = config.local_spoke_id;
        Self {
            fleet_id,
            local_spoke_id,
            kill_switch,
            registry,
            discovery,
            sessions,
            voice,
            secrets,
            screen_watcher,
            mcu,
            workers,
            dispatcher,
            _mesh_handle: config.mesh_handle,
            mesh_bridge_task: Arc::new(Mutex::new(mesh_bridge_task)),
            redactor: config.redactor,
            events_tx,
        }
    }

    pub fn fleet_id(&self) -> &FleetId {
        &self.fleet_id
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<UiEvent> {
        self.events_tx.subscribe()
    }

    pub fn publish_event(&self, event: UiEvent) {
        let _ = self.events_tx.send(event);
    }

    pub async fn update_local_capabilities(&self, capabilities: MeshCapabilities) {
        if let Some(detail) = self
            .registry
            .update_capabilities(self.local_spoke_id.clone(), capabilities)
            .await
        {
            let _ = self.events_tx.send(UiEvent::CapabilitiesUpdated {
                spoke_id: self.local_spoke_id.clone(),
                detail: Box::new(detail),
            });
        }
    }

    pub async fn shutdown(&self) {
        if let Ok(mut guard) = self.mesh_bridge_task.lock() {
            if let Some(task) = guard.take() {
                task.abort();
            }
        }
        self.workers.shutdown().await;
        self.mcu.shutdown();
        self.screen_watcher.shutdown().await;
        self.voice.shutdown().await;
    }

    fn merge_worker_summary(&self, card: &mut DeviceCardView) {
        let summary = self.workers.summary_for(&card.id);
        card.evaristo_active = summary.busy;
        card.evaristo = summary;
    }

    pub fn ui_snapshot(&self) -> UiSnapshot {
        let reg = self.registry.snapshot();
        let nearby = self.discovery.snapshot();
        let sessions = self.sessions.snapshot();
        let voice = self.voice.snapshot();
        let secret_plane = self.secrets.snapshot();
        let screen_watcher = self.screen_watcher.snapshot();
        let mcu_ports = self.mcu.snapshot();
        let mut library = reg.library.clone();
        for card in &mut library {
            self.merge_worker_summary(card);
        }

        UiSnapshot {
            version: reg.version,
            fleet_id: self.fleet_id.clone(),
            theme: reg.theme,
            kill_switch: self.kill_switch.snapshot(),
            secret_plane: (*secret_plane).clone(),
            screen_watcher: (*screen_watcher).clone(),
            mcu_ports: (*mcu_ports).clone(),
            library,
            nearby: (*nearby).clone(),
            sessions: (*sessions).clone(),
            recent_turns: voice.turns.iter().cloned().collect(),
            security_badge: SECURITY_BADGE.to_string(),
            redaction_rules: autarky_core::BlockedAppSet::security_defaults().summary_labels(),
            retention_policy_summary: "Ephemeral in-RAM frames; scrubbed checkpoints only".to_string(),
        }
    }

    pub fn device_detail(&self, spoke_id: &str) -> Option<DeviceDetailView> {
        let mut detail = self.registry.snapshot().details.get(spoke_id).cloned()?;
        self.merge_worker_summary(&mut detail.card);
        detail.recent_tasks = self.workers.recent_tasks_for(&detail.card.id);
        detail.secret_health = self.secrets.snapshot().bindings.clone();
        Some(detail)
    }

    pub async fn handle_ui_command(&self, cmd: UiCommand) -> Vec<UiEvent> {
        let mut emitted = Vec::new();
        match cmd {
            UiCommand::SetRoute { spoke_id, route } => {
                if let Some(devices) = self.registry.set_route(spoke_id.clone(), route).await {
                    emitted.push(UiEvent::LibraryUpdated { devices });
                } else {
                    emitted.push(UiEvent::Error {
                        message: self
                            .redactor
                            .scrub(&format!("unknown spoke {}", spoke_id.as_str())),
                    });
                }
            }
            UiCommand::StartPair { class } => match self.registry.issue_pair(class).await {
                Some((uri, shell_command)) => {
                    emitted.push(UiEvent::PairInviteIssued { uri, shell_command });
                }
                None => {
                    emitted.push(UiEvent::Error {
                        message: self.redactor.scrub(
                            "mesh server is disabled; connect Cloudflare One 100.96.x.x or pass --mesh-bind to mint pairing invites",
                        ),
                    });
                }
            },
            UiCommand::PairNearby { candidate_id, name } => {
                let (taken, remaining) = self.discovery.take_candidate(candidate_id.clone()).await;
                if let Some(candidate) = taken {
                    let spoke_id = match SpokeId::parse(&candidate.candidate_id) {
                        Ok(id) => id,
                        Err(_) => {
                            emitted.push(UiEvent::Error {
                                message: self
                                    .redactor
                                    .scrub(&format!("invalid candidate id {candidate_id}")),
                            });
                            return self.broadcast(emitted);
                        }
                    };
                    let tier = tier_for_class(candidate.class);
                    let card_name = if name.trim().is_empty() {
                        candidate.suggested_name
                    } else {
                        name.trim().to_string()
                    };
                    let aliases = build_node_aliases(
                        &spoke_id,
                        &card_name,
                        Some(&candidate.endpoint_hint),
                        &[],
                    );
                    let mut card = DeviceCardView {
                        id: spoke_id,
                        name: card_name,
                        ordinal: None,
                        aliases,
                        class: candidate.class,
                        tier,
                        online: true,
                        mesh_ip: MeshIpAddr::parse(&candidate.endpoint_hint)
                            .ok()
                            .map(|ip| ip.ipv4().to_string()),
                        local_host: Some(candidate.endpoint_hint),
                        active_transport: String::new(),
                        route_policy: if tier == DeviceTier::TierCMicrocontroller {
                            RoutePolicy::LocalOnly
                        } else {
                            RoutePolicy::Automatic {
                                prefer: RoutePreference::LocalFirst,
                            }
                        },
                        latency_ms: None,
                        active_orca_sessions: 0,
                        evaristo_active: false,
                        evaristo: NodeEvaristoSummary::default(),
                    };
                    card.active_transport = transport_label(&card);
                    let health = self.secrets.snapshot().bindings.clone();
                    let devices = self.registry.add_device(card, health).await;
                    emitted.push(UiEvent::NearbyUpdated {
                        candidates: remaining,
                    });
                    emitted.push(UiEvent::LibraryUpdated { devices });
                } else {
                    emitted.push(UiEvent::Error {
                        message: self
                            .redactor
                            .scrub(&format!("candidate {candidate_id} not found")),
                    });
                }
            }
            UiCommand::ToggleMic => {
                let halted = self.kill_switch.is_halted();
                let (listening, speaking) = self.voice.toggle_mic(halted).await;
                emitted.push(UiEvent::VoiceStateChanged {
                    listening,
                    speaking,
                });
            }
            UiCommand::TriggerKillSwitch => {
                self.voice.force_stop_now();
                emitted.extend(self.dispatcher.execute_halt(HaltSource::UiButton).await);
            }
            UiCommand::ResetKillSwitch => {
                let state = self.kill_switch.reset();
                emitted.push(UiEvent::KillSwitchChanged { state });
            }
            UiCommand::SetTheme { theme } => {
                self.registry.set_theme(theme).await;
                emitted.push(UiEvent::ThemeChanged { theme });
            }
            UiCommand::BroadcastCommand { text, target_spoke } => {
                let started = std::time::Instant::now();
                let scrubbed = self.redactor.scrub(&text);
                let (outcome_label, dispatch_events) = self
                    .dispatcher
                    .submit_utterance(&scrubbed, target_spoke, TaskOrigin::QuickBar)
                    .await;
                emitted.extend(dispatch_events);
                if outcome_label == "halt_automation" {
                    self.voice.force_stop_now();
                }
                let latency_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
                if let Some(turn) = self
                    .voice
                    .record_turn(scrubbed, outcome_label, latency_ms)
                    .await
                {
                    emitted.push(UiEvent::TurnRecorded { turn });
                }
            }
            UiCommand::DispatchNodeTask {
                spoke_id,
                intent,
                instruction,
            } => {
                let dispatch_events = self
                    .dispatcher
                    .dispatch_direct(spoke_id, intent, instruction, TaskOrigin::DeviceSheet)
                    .await;
                emitted.extend(dispatch_events);
            }
            UiCommand::CancelNodeTask { spoke_id, task_id } => {
                let _ = self.workers.cancel(&spoke_id, task_id);
            }
            UiCommand::StartDesktopTask {
                target,
                instruction,
            } => {
                let scrubbed = self.redactor.scrub(&instruction);
                if let Err(err) = self
                    .workers
                    .start_desktop_task(target, scrubbed, TaskOrigin::DeviceSheet)
                {
                    emitted.push(UiEvent::Error {
                        message: self.redactor.scrub(&err),
                    });
                }
            }
            UiCommand::PauseNodeTask { spoke_id, task_id } => {
                if !self
                    .workers
                    .send_desktop_control(&spoke_id, task_id, TaskControlCmd::Pause)
                {
                    emitted.push(UiEvent::Error {
                        message: self.redactor.scrub(&format!(
                            "no active desktop task #{} on {}",
                            task_id.0,
                            spoke_id.as_str()
                        )),
                    });
                }
            }
            UiCommand::ResumeNodeTask { spoke_id, task_id } => {
                if self.kill_switch.is_halted() {
                    emitted.push(UiEvent::Error {
                        message: self
                            .redactor
                            .scrub("fleet is halted; reset kill-switch before resuming"),
                    });
                } else if let Err(err) = self.workers.resume_desktop_task(&spoke_id, task_id) {
                    emitted.push(UiEvent::Error {
                        message: self.redactor.scrub(&err),
                    });
                }
            }
            UiCommand::SteerNodeTask {
                spoke_id,
                task_id,
                correction,
            } => {
                let scrubbed = self.redactor.scrub(&correction).as_str().to_string();
                if let Err(err) = self
                    .workers
                    .steer_desktop_task(&spoke_id, task_id, scrubbed)
                {
                    emitted.push(UiEvent::Error {
                        message: self.redactor.scrub(&err),
                    });
                }
            }
            UiCommand::ResolveConsent {
                spoke_id,
                task_id,
                consent_id,
                decision,
            } => {
                if !self.workers.send_desktop_control(
                    &spoke_id,
                    task_id,
                    TaskControlCmd::ResolveConsent {
                        consent_id,
                        decision,
                    },
                ) {
                    emitted.push(UiEvent::Error {
                        message: self.redactor.scrub(&format!(
                            "no active consent task #{} on {}",
                            task_id.0,
                            spoke_id.as_str()
                        )),
                    });
                }
            }
            UiCommand::ClearOverlays {
                spoke_id,
                display_id,
            } => match self.workers.clear_overlays(&spoke_id, display_id).await {
                Ok(()) => {
                    emitted.push(UiEvent::OverlaysCleared {
                        spoke_id,
                        display_id,
                    });
                }
                Err(err) => {
                    emitted.push(UiEvent::Error {
                        message: self.redactor.scrub(&err),
                    });
                }
            },
            UiCommand::ToggleScreenWatcher { enabled } => {
                let status = self.screen_watcher.set_enabled(enabled).await;
                emitted.push(UiEvent::ScreenWatcherUpdated { status });
            }
            UiCommand::PingMcu { port } => {
                emitted.extend(self.mcu.execute_command(&port, McuCommand::Ping).await);
            }
            UiCommand::SetMcuPin { port, pin, high } => {
                emitted.extend(
                    self.mcu
                        .execute_command(&port, McuCommand::SetPin { pin, high })
                        .await,
                );
            }
        }
        self.broadcast(emitted)
    }

    fn broadcast(&self, events: Vec<UiEvent>) -> Vec<UiEvent> {
        for event in &events {
            let _ = self.events_tx.send(event.clone());
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use autarky_runtime::voice::{
        AudioPlaybackSink, MockVoiceBackend, DEFAULT_PLAYBACK_CAPACITY_SAMPLES,
    };

    #[test]
    fn echo_bleed_below_barge_in_threshold_is_ignored_and_loud_speech_interrupts() {
        let kill_switch = KillSwitchLatch::new();
        let (sink, _ring) =
            AudioPlaybackSink::new_headless(DEFAULT_PLAYBACK_CAPACITY_SAMPLES, kill_switch)
                .expect("headless playback");
        let runtime = VoiceRuntime::with_mock(
            MockVoiceBackend::new("hi", vec![]),
            sink.clone(),
            SecretRedactor::with_default_blocklist(),
        );
        let handle = runtime.handle();
        let mut vad = VadUtteranceDetector::new(VadConfig::default());
        let speaking_flag = AtomicBool::new(true);
        let speaking_until_ms = AtomicU64::new(5_000);
        let threshold = autarky_runtime::voice::DEFAULT_BARGE_IN_RMS_THRESHOLD;

        let echo = vec![0.05f32; 1_600];
        assert!(process_mic_chunk(
            &echo,
            &mut vad,
            &speaking_flag,
            &speaking_until_ms,
            1_000,
            threshold,
            &handle,
        )
        .is_none());
        assert_eq!(sink.interrupt_count(), 0);
        assert!(!vad.is_in_speech());

        speaking_flag.store(false, Ordering::Release);
        assert!(process_mic_chunk(
            &echo,
            &mut vad,
            &speaking_flag,
            &speaking_until_ms,
            4_999,
            threshold,
            &handle,
        )
        .is_none());
        assert_eq!(sink.interrupt_count(), 0);
        assert!(!vad.is_in_speech());

        let loud_speech = vec![0.25f32; 1_600];
        assert!(process_mic_chunk(
            &loud_speech,
            &mut vad,
            &speaking_flag,
            &speaking_until_ms,
            4_999,
            threshold,
            &handle,
        )
        .is_none());
        assert_eq!(sink.interrupt_count(), 1);
        assert_eq!(speaking_until_ms.load(Ordering::Acquire), 0);
        assert!(vad.is_in_speech());
    }

    #[test]
    fn echo_chunk_clears_stale_vad_state_without_phantom_utterance() {
        let kill_switch = KillSwitchLatch::new();
        let (sink, _ring) =
            AudioPlaybackSink::new_headless(DEFAULT_PLAYBACK_CAPACITY_SAMPLES, kill_switch)
                .expect("headless playback");
        let runtime = VoiceRuntime::with_mock(
            MockVoiceBackend::new("hi", vec![]),
            sink,
            SecretRedactor::with_default_blocklist(),
        );
        let handle = runtime.handle();
        let mut vad = VadUtteranceDetector::new(VadConfig {
            speech_threshold: 0.05,
            silence_hangover_ms: 100,
            min_speech_ms: 100,
            pre_roll_ms: 100,
            max_utterance_secs: 5,
        });
        let speaking_flag = AtomicBool::new(false);
        let speaking_until_ms = AtomicU64::new(0);
        let threshold = autarky_runtime::voice::DEFAULT_BARGE_IN_RMS_THRESHOLD;

        let pre_tts_speech = vec![0.25f32; 3_200];
        assert!(process_mic_chunk(
            &pre_tts_speech,
            &mut vad,
            &speaking_flag,
            &speaking_until_ms,
            100,
            threshold,
            &handle,
        )
        .is_none());
        assert!(vad.is_in_speech());

        speaking_flag.store(true, Ordering::Release);
        let echo = vec![0.05f32; 1_600];
        assert!(process_mic_chunk(
            &echo,
            &mut vad,
            &speaking_flag,
            &speaking_until_ms,
            200,
            threshold,
            &handle,
        )
        .is_none());
        assert!(!vad.is_in_speech(), "ignored echo must reset stale VAD state");

        speaking_flag.store(false, Ordering::Release);
        let silence = vec![0.0f32; 3_200];
        assert!(
            process_mic_chunk(
                &silence,
                &mut vad,
                &speaking_flag,
                &speaking_until_ms,
                300,
                threshold,
                &handle,
            )
            .is_none(),
            "silence after playback must not emit a phantom pre-TTS utterance"
        );

        let pre_barge_speech = vec![0.20f32; 3_200];
        assert!(process_mic_chunk(
            &pre_barge_speech,
            &mut vad,
            &speaking_flag,
            &speaking_until_ms,
            400,
            threshold,
            &handle,
        )
        .is_none());
        assert!(vad.is_in_speech());

        speaking_flag.store(true, Ordering::Release);
        let barge_speech = vec![0.30f32; 1_600];
        assert!(process_mic_chunk(
            &barge_speech,
            &mut vad,
            &speaking_flag,
            &speaking_until_ms,
            500,
            threshold,
            &handle,
        )
        .is_none());
        let finalized = process_mic_chunk(
            &silence,
            &mut vad,
            &speaking_flag,
            &speaking_until_ms,
            600,
            threshold,
            &handle,
        )
        .expect("barge-in utterance finalizes");
        assert_eq!(
            finalized.len(),
            barge_speech.len() + silence.len(),
            "barge-in must not stitch pre-TTS speech from before vad.reset()"
        );
    }

    #[test]
    fn post_push_barge_in_clears_speaking_drain_window_instead_of_rearming() {
        let kill_switch = KillSwitchLatch::new();
        let (sink, _ring) =
            AudioPlaybackSink::new_headless(DEFAULT_PLAYBACK_CAPACITY_SAMPLES, kill_switch)
                .expect("headless playback");
        let runtime = VoiceRuntime::with_mock(
            MockVoiceBackend::new("hi", vec![]),
            sink.clone(),
            SecretRedactor::with_default_blocklist(),
        );
        let handle = runtime.handle();
        let speaking_until_ms = AtomicU64::new(9_999);

        assert_eq!(sink.push_pcm(TurnId(1), &[0.2f32; 24_000]), 24_000);
        update_speaking_drain_window(
            &speaking_until_ms,
            Some(&handle),
            TurnId(1),
            24_000,
            false,
            1_000,
        );
        assert_eq!(speaking_until_ms.load(Ordering::Acquire), 2_000);

        sink.interrupt_barge_in(TurnId(2));
        update_speaking_drain_window(
            &speaking_until_ms,
            Some(&handle),
            TurnId(1),
            24_000,
            false,
            1_050,
        );
        assert_eq!(
            speaking_until_ms.load(Ordering::Acquire),
            0,
            "post-push barge-in must clear drain window instead of re-arming"
        );
    }

    #[test]
    fn build_pair_shell_command_uses_honest_commands() {
        let uri = "evaristo://pair?token=pk_abc&brain=100.96.0.2:7421&exp=9999&tier=tier-a&pk=00";
        for class in [
            DeviceClass::MacStudioOrBook,
            DeviceClass::LinuxOmarchy,
            DeviceClass::WindowsPc,
            DeviceClass::Server,
            DeviceClass::RaspberryPi,
        ] {
            let cmd = build_pair_shell_command(class, uri, "brain-mac");
            assert_eq!(cmd, format!("autarky-one spoke join \"{uri}\""));
        }
        let mcu_cmd = build_pair_shell_command(DeviceClass::Microcontroller, uri, "brain-mac");
        assert_eq!(
            mcu_cmd,
            "Connect MCU via USB to Brain host (brain-mac); auto-detected in Nearby"
        );
    }

    #[tokio::test]
    async fn screen_watcher_stores_errors_separately_and_clears_on_verdict() {
        use autarky_runtime::screen::{
            CapturedFrame, ScreenFuture, WindowCaptureMetadata,
        };

        struct ToggleInspector {
            fail: Arc<AtomicBool>,
        }
        impl WindowInspector for ToggleInspector {
            fn active_window(
                &self,
            ) -> ScreenFuture<'_, Result<WindowCaptureMetadata, ScreenCaptureError>> {
                let should_fail = self.fail.load(Ordering::Acquire);
                Box::pin(async move {
                    if should_fail {
                        return Err(ScreenCaptureError::CommandFailed("inspector boom".to_string()));
                    }
                    Ok(WindowCaptureMetadata {
                        app_name: "1Password".to_string(),
                        bundle_id: Some("com.1password.1password".to_string()),
                        window_title: "Vault".to_string(),
                        private_browsing: false,
                    })
                })
            }
        }

        struct UnusedCapturer;
        impl FrameCapturer for UnusedCapturer {
            fn capture_jpeg(&self) -> ScreenFuture<'_, Result<CapturedFrame, ScreenCaptureError>> {
                Box::pin(async { Err(ScreenCaptureError::InvalidJpeg) })
            }
        }

        let fail = Arc::new(AtomicBool::new(true));
        let (events_tx, _) = broadcast::channel(8);
        let watcher = ScreenWatcherActor::spawn(
            ScreenWatcherInit {
                local_spoke_id: None,
                inspector: Some(Arc::new(ToggleInspector {
                    fail: Arc::clone(&fail),
                })),
                capturer: Some(Arc::new(UnusedCapturer)),
                triage_backend: None,
                clef_model_path: None,
                clef_mmproj_path: None,
                clef_endpoint: Some("http://127.0.0.1:9".to_string()),
                clef_auth: EndpointAuth::None,
                secret_vault: Arc::new(Mutex::new(None)),
                vlm_client_slot: Arc::new(AsyncMutex::new(None)),
                vlm_residency_mode: VlmResidencyMode::Auto,
                poll_interval: Duration::from_secs(60),
                kill_switch: KillSwitchLatch::new(),
                redactor: SecretRedactor::with_default_blocklist(),
                events_tx,
            },
            false,
        );

        let err_status = watcher.triage_once().await;
        assert!(err_status.last_verdict.is_none());
        assert!(err_status
            .last_error
            .as_ref()
            .is_some_and(|e| e.as_str().contains("inspector boom")));

        fail.store(false, Ordering::Release);
        let ok_status = watcher.triage_once().await;
        assert!(ok_status.last_error.is_none());
        assert!(ok_status
            .last_verdict
            .as_ref()
            .is_some_and(|v| v.blocked_by_privacy));

        watcher.shutdown().await;
    }

    #[tokio::test]
    async fn screen_watcher_shutdown_cancels_inflight_triage_promptly() {
        use autarky_runtime::screen::{CapturedFrame, ScreenFuture, WindowCaptureMetadata};

        struct SlowInspector;
        impl WindowInspector for SlowInspector {
            fn active_window(
                &self,
            ) -> ScreenFuture<'_, Result<WindowCaptureMetadata, ScreenCaptureError>> {
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    Ok(WindowCaptureMetadata {
                        app_name: "Terminal".to_string(),
                        bundle_id: Some("com.apple.Terminal".to_string()),
                        window_title: "slow".to_string(),
                        private_browsing: false,
                    })
                })
            }
        }

        struct UnusedCapturer;
        impl FrameCapturer for UnusedCapturer {
            fn capture_jpeg(&self) -> ScreenFuture<'_, Result<CapturedFrame, ScreenCaptureError>> {
                Box::pin(async { Err(ScreenCaptureError::InvalidJpeg) })
            }
        }

        let (events_tx, _) = broadcast::channel(8);
        let watcher = ScreenWatcherActor::spawn(
            ScreenWatcherInit {
                local_spoke_id: None,
                inspector: Some(Arc::new(SlowInspector)),
                capturer: Some(Arc::new(UnusedCapturer)),
                triage_backend: None,
                clef_model_path: None,
                clef_mmproj_path: None,
                clef_endpoint: Some("http://127.0.0.1:9".to_string()),
                clef_auth: EndpointAuth::None,
                secret_vault: Arc::new(Mutex::new(None)),
                vlm_client_slot: Arc::new(AsyncMutex::new(None)),
                vlm_residency_mode: VlmResidencyMode::Auto,
                poll_interval: Duration::from_millis(50),
                kill_switch: KillSwitchLatch::new(),
                redactor: SecretRedactor::with_default_blocklist(),
                events_tx,
            },
            false,
        );

        let _ = watcher.set_enabled(true).await;
        let _ = watcher.set_enabled(true).await;
        let triage_task = {
            let w = watcher.clone();
            tokio::spawn(async move { w.triage_once().await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;

        let shutdown_res = tokio::time::timeout(Duration::from_secs(2), watcher.shutdown()).await;
        assert!(shutdown_res.is_ok(), "shutdown must not stall behind slow triage");
        let triage_res = tokio::time::timeout(Duration::from_secs(2), triage_task).await;
        assert!(triage_res.is_ok(), "inflight triage must cancel on shutdown");
    }

    #[test]
    fn short_confirmation_matches_fleet_dispatcher_outcomes() {
        assert_eq!(
            short_confirmation_for_outcome("dispatched:1", SpokenLang::En),
            "Task dispatched."
        );
        assert_eq!(
            short_confirmation_for_outcome("dispatched:1", SpokenLang::Es),
            "Tarea enviada."
        );
        assert_eq!(
            short_confirmation_for_outcome("dispatched:3", SpokenLang::En),
            "Dispatched 3 tasks."
        );
        assert_eq!(
            short_confirmation_for_outcome("dispatched:3", SpokenLang::Es),
            "Enviadas 3 tareas."
        );
        assert_eq!(
            short_confirmation_for_outcome("halted", SpokenLang::En),
            "Halt active."
        );
        assert_eq!(
            short_confirmation_for_outcome("halted", SpokenLang::Es),
            "Paro activo."
        );
        assert_eq!(
            short_confirmation_for_outcome("halt_automation", SpokenLang::En),
            "Halt active."
        );
        assert_eq!(
            short_confirmation_for_outcome("halt_automation", SpokenLang::Es),
            "Paro activo."
        );
        assert_eq!(
            short_confirmation_for_outcome("clarify:[\"node1\",\"node2\"]", SpokenLang::En),
            "Which node did you mean?"
        );
        assert_eq!(
            short_confirmation_for_outcome("clarify:[\"node1\",\"node2\"]", SpokenLang::Es),
            "A que nodo te refieres?"
        );
        assert_eq!(
            short_confirmation_for_outcome("abstain", SpokenLang::En),
            "Could you repeat that?"
        );
        assert_eq!(
            short_confirmation_for_outcome("abstain", SpokenLang::Es),
            "Puedes repetir eso?"
        );
        assert_eq!(
            short_confirmation_for_outcome("decision_unavailable", SpokenLang::En),
            "Decision engine unavailable."
        );
        assert_eq!(
            short_confirmation_for_outcome("decision_unavailable", SpokenLang::Es),
            "Motor de decisiones no disponible."
        );
    }

    #[tokio::test]
    async fn secret_plane_wakes_immediately_when_lazy_vault_resolves() {
        use autarky_runtime::secrets::{
            HealthCheckFuture, ResolveFuture, SecretResolverBackend,
        };

        struct HealthyBackend;
        impl SecretResolverBackend for HealthyBackend {
            fn backend_label(&self) -> &'static str {
                "test-healthy"
            }
            fn resolve_all<'a>(&'a self, _refs: &'a [OpSecretRef]) -> ResolveFuture<'a> {
                Box::pin(async { Ok(Vec::new()) })
            }
            fn health_check(&self) -> HealthCheckFuture<'_> {
                Box::pin(async { Ok(true) })
            }
        }

        let (tx, rx) = oneshot::channel();
        let (events_tx, mut events_rx) = broadcast::channel(8);
        let secret_plane = SecretPlaneActor::spawn_with_lazy_vault(SecretPlaneSpawnArgs {
            vault_name: "Autarky".to_string(),
            bindings: vec![OpSecretRef::parse("op://Autarky/Test/token").unwrap()],
            vault: None,
            lazy_vault_rx: Some(rx),
            shared_vault_slot: Arc::new(Mutex::new(None)),
            events_tx: Some(events_tx),
            enable_refresh: true,
            refresh_interval: Duration::from_secs(60),
        });
        let vault = Arc::new(
            SecretVault::open_with_backend(
                "Autarky",
                SecretRedactor::with_default_blocklist(),
                Arc::new(HealthyBackend),
            )
            .expect("open test vault"),
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = tx.send(Some(vault));

        let woke = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(UiEvent::SecretPlaneUpdated { secret_plane }) = events_rx.recv().await {
                    if secret_plane.bindings.iter().all(|b| b.healthy) {
                        return true;
                    }
                }
            }
        })
        .await;
        assert!(woke.is_ok(), "lazy vault must refresh immediately instead of waiting 60s");
        assert!(secret_plane.snapshot().bindings.iter().all(|b| b.healthy));
    }
}
