use anyhow::{bail, Context, Result};
use autarky_core::{
    FleetId, FleetIntent, KillSwitchLatch, MeshBindAddr, PairInviteUri, SpokeId, TaskId,
};
use autarky_runtime::fs_util::atomic_write_private;
use autarky_runtime::mcu::McuBridge;
use autarky_runtime::mesh::{
    decode_pubkey_hex, encode_pubkey_hex, MeshClient, MeshClientFrame, MeshError, PeerIdentity,
    RemoteTaskOutcome, RemoteTaskProgress, RemoteTaskRequest,
};
#[cfg(feature = "spoke")]
use autarky_core::{BlockedAppSet, SecretRedactor};
#[cfg(feature = "spoke")]
use autarky_runtime::orca::{AgentProvider, OrcaProvider, OrcaProviderConfig};
#[cfg(feature = "spoke")]
use autarky_runtime::screen::{
    capture_redacted_local_frame, FrameCapturer, LocalScreenCaptureOutcome, MacOsScreenCapturer,
    MacOsWindowInspector, WindowInspector,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::Future;
#[cfg(any(test, feature = "test-support"))]
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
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
    initial_backoff: Duration,
    max_backoff: Duration,
    hooks: SpokeRuntimeHooks,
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

async fn execute_spoke_task(
    spoke_id: &SpokeId,
    request: RemoteTaskRequest,
    kill_switch: &KillSwitchLatch,
    started: Instant,
    hooks: &SpokeRuntimeHooks,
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
        RemoteTaskRequest::ProbeCapabilities
        | RemoteTaskRequest::ObserveDisplay { .. }
        | RemoteTaskRequest::InspectFocus { .. }
        | RemoteTaskRequest::ExecuteDesktopAction { .. }
        | RemoteTaskRequest::UpdateOverlay { .. } => RemoteTaskOutcome::Unsupported {
            reason: "desktop control RPC handled in P4-5".to_string(),
        },
    }
}

async fn drive_single_connection<F>(
    client: MeshClient,
    kill_switch: &KillSwitchLatch,
    started: Instant,
    heartbeat_secs: u64,
    hooks: &SpokeRuntimeHooks,
    shutdown: &mut std::pin::Pin<&mut F>,
) -> ConnectionExit
where
    F: Future<Output = ()>,
{
    let (mut reader, tx) = client.split();
    let spoke_id = reader.spoke_id().clone();
    let (halt_tx, _) = watch::channel(kill_switch.snapshot().epoch);
    let (done_tx, mut done_rx) = mpsc::channel::<TaskId>(64);
    let mut active_tasks: HashMap<TaskId, watch::Sender<bool>> = HashMap::new();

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
                tokio::spawn(async move {
                    let _ = task_tx
                        .send_task_progress(task_id, RemoteTaskProgress::Started)
                        .await;
                    let outcome = tokio::select! {
                        res = execute_spoke_task(&task_spoke, request, &task_ks, started, &task_hooks) => res,
                        _ = wait_for_cancel(&mut cancel_rx) => RemoteTaskOutcome::Cancelled,
                        _ = wait_for_halt(&mut halt_rx, &task_ks) => RemoteTaskOutcome::Halted,
                    };
                    let _ = task_tx.send_task_result(task_id, outcome).await;
                    let _ = task_done.send(task_id).await;
                });
            }
            SpokeLoopEvent::Frame(Ok(MeshClientFrame::TaskCancel { task_id, reason: _ })) => {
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

    for cancel_tx in active_tasks.values() {
        let _ = cancel_tx.send(true);
    }
    exit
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

        match drive_single_connection(
            client,
            &kill_switch,
            started,
            heartbeat_secs,
            &spec.hooks,
            &mut shutdown,
        )
        .await
        {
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
