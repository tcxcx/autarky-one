use anyhow::{bail, Context, Result};
use autarky_core::{AutarkyManifest, DeviceClass, FleetId, KillSwitchLatch};
#[cfg(feature = "webui")]
use autarky_core::{DeviceTier, MeshBindAddr};
#[cfg(feature = "spoke")]
use autarky_core::SpokeId;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[cfg(feature = "webui")]
use autarky_one::fleet_env::{
    default_mesh_port_for, default_ui_port_for, list_running_fleets, resolve_fleet_environment,
    RuntimeDescriptor, RUNTIME_DESCRIPTOR_FILE,
};

fn parse_fleet_id_arg(raw: &str) -> Result<FleetId, String> {
    FleetId::parse(raw).map_err(|err| err.to_string())
}

#[derive(Debug, Parser)]
#[command(name = "autarky-one", version, about = "Autarky One fleet control plane")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, clap::Args)]
struct BrainCliArgs {
    #[arg(long, value_parser = parse_fleet_id_arg)]
    fleet: Option<FleetId>,
    #[arg(long)]
    ui_port: Option<u16>,
    #[arg(long)]
    mesh_bind: Option<String>,
    #[arg(long)]
    manifest: Option<PathBuf>,
    #[arg(long)]
    local_spoke: Option<String>,
    #[arg(long)]
    state_dir: Option<PathBuf>,
    #[arg(long)]
    no_llm: bool,
    #[arg(long)]
    decisions_endpoint: Option<String>,
    #[arg(long)]
    voice: bool,
    #[arg(long)]
    screen_watcher: bool,
    #[arg(long)]
    clef_model: Option<PathBuf>,
    #[arg(long)]
    clef_mmproj: Option<PathBuf>,
    #[arg(long)]
    clef_endpoint: Option<String>,
    #[arg(long)]
    clef_api_key_env: Option<String>,
    #[arg(long)]
    clef_api_key_ref: Option<String>,
    #[arg(long)]
    decisions_api_key_env: Option<String>,
    #[arg(long)]
    decisions_api_key_ref: Option<String>,
    #[arg(long)]
    vlm_model: Option<PathBuf>,
    #[arg(long)]
    vlm_mmproj: Option<PathBuf>,
    #[arg(long)]
    vlm_endpoint: Option<String>,
    #[arg(long)]
    vlm_api_key_env: Option<String>,
    #[arg(long)]
    vlm_api_key_ref: Option<String>,
    #[arg(long, default_value = "auto")]
    vlm_residency: String,
}

#[derive(Debug, Subcommand)]
enum Command {
    Brain(Box<BrainCliArgs>),
    Fleet {
        #[command(subcommand)]
        action: FleetCommand,
    },
    Mcu {
        #[command(subcommand)]
        action: McuCliCommand,
    },
    Spoke {
        #[command(subcommand)]
        action: SpokeCommand,
    },
    Pair {
        #[arg(long, value_parser = parse_fleet_id_arg)]
        fleet: Option<FleetId>,
        #[arg(long, default_value = "tier-a")]
        class: String,
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    Secrets {
        #[command(subcommand)]
        action: SecretsCommand,
    },
    Doctor {
        #[arg(long, value_parser = parse_fleet_id_arg)]
        fleet: Option<FleetId>,
        #[arg(long)]
        manifest: Option<PathBuf>,
        #[arg(long)]
        local_spoke: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum FleetCommand {
    List {
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum McuCliCommand {
    Scan,
    Ping {
        port: String,
        #[arg(long, default_value_t = 2000)]
        timeout_ms: u64,
    },
    SetPin {
        port: String,
        pin: u8,
        state: String,
        #[arg(long, default_value_t = 2000)]
        timeout_ms: u64,
    },
}

#[derive(Debug, Subcommand)]
enum SpokeCommand {
    Join {
        pair_uri: String,
        #[arg(long, value_parser = parse_fleet_id_arg)]
        fleet: Option<FleetId>,
        #[arg(long)]
        spoke_id: Option<String>,
        #[arg(long)]
        state_dir: Option<PathBuf>,
        #[arg(long, default_value_t = 5)]
        heartbeat_secs: u64,
    },
    Connect {
        #[arg(long, value_parser = parse_fleet_id_arg)]
        fleet: Option<FleetId>,
        #[arg(long)]
        state_dir: Option<PathBuf>,
        #[arg(long, default_value_t = 5)]
        heartbeat_secs: u64,
    },
}

#[derive(Debug, Subcommand)]
enum SecretsCommand {
    Bootstrap {
        #[arg(long, default_value = "Autarky")]
        vault: String,
        #[arg(long, default_value = "autarky-one")]
        service_account: String,
    },
    Status,
}

#[cfg(feature = "webui")]
struct RuntimeFileGuard(PathBuf);

#[cfg(feature = "webui")]
impl Drop for RuntimeFileGuard {
    fn drop(&mut self) {
        let Ok(raw) = std::fs::read_to_string(&self.0) else {
            return;
        };
        let Ok(desc) = serde_json::from_str::<RuntimeDescriptor>(&raw) else {
            return;
        };
        if desc.pid == std::process::id() {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

#[cfg(feature = "webui")]
fn write_runtime_descriptor(
    dir: &std::path::Path,
    desc: &RuntimeDescriptor,
) -> Result<RuntimeFileGuard> {
    let path = dir.join(RUNTIME_DESCRIPTOR_FILE);
    let body = serde_json::to_vec(desc).context("serialize runtime descriptor")?;
    autarky_runtime::fs_util::atomic_write_private(&path, &body)
        .with_context(|| format!("write runtime descriptor {}", path.display()))?;
    Ok(RuntimeFileGuard(path))
}

#[cfg(feature = "webui")]
fn parse_mesh_ipv4_from_output(output: &str) -> Option<autarky_core::MeshIpAddr> {
    let mut tokens = output.split_whitespace();
    while let Some(token) = tokens.next() {
        if token != "inet" {
            continue;
        }
        let Some(raw) = tokens.next() else {
            break;
        };
        let without_prefix = raw.split('/').next().unwrap_or(raw);
        let cleaned = without_prefix.trim_matches(|c: char| !c.is_ascii_digit() && c != '.');
        if let Ok(ip) = autarky_core::MeshIpAddr::parse(cleaned) {
            return Some(ip);
        }
    }
    None
}

#[cfg(feature = "webui")]
fn detect_local_mesh_ipv4() -> Option<autarky_core::MeshIpAddr> {
    for (cmd, args) in [
        ("ifconfig", &[][..]),
        ("ip", &["-4", "addr", "show"][..]),
    ] {
        let Ok(out) = std::process::Command::new(cmd).args(args).output() else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        if let Some(ip) = parse_mesh_ipv4_from_output(&text) {
            return Some(ip);
        }
    }
    None
}

#[cfg(feature = "webui")]
fn resolve_voice_worker_config() -> Option<autarky_runtime::voice::VoiceWorkerConfig> {
    let python = autarky_runtime::voice::VoiceWorkerConfig::resolve_python_from_env()?;
    let models_dir = std::env::var_os("AUTARKY_VOICE_MODELS_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".cache/autarky-one/models"))
        })?;
    let config = autarky_runtime::voice::VoiceWorkerConfig::new(
        python,
        models_dir.join("sherpa/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8"),
        models_dir.join("kokoro/kokoro-v1.0.int8.onnx"),
        models_dir.join("kokoro/voices-v1.0.bin"),
    );
    config.validate().ok()?;
    Some(config)
}

fn parse_device_class(raw: &str) -> Result<DeviceClass> {
    match raw {
        "tier-a" | "linux" | "omarchy" | "linux_omarchy" | "linux_desktop" => {
            Ok(DeviceClass::LinuxOmarchy)
        }
        "mac" | "darwin" | "mac_os" | "mac_studio_or_book" => Ok(DeviceClass::MacStudioOrBook),
        "windows" | "win32" | "windows_pc" => Ok(DeviceClass::WindowsPc),
        "server" => Ok(DeviceClass::Server),
        "tier-b" | "pi" | "raspberry-pi" | "raspberry_pi" => Ok(DeviceClass::RaspberryPi),
        "tier-c" | "mcu" | "microcontroller" => Ok(DeviceClass::Microcontroller),
        other => bail!(
            "unknown device class {other:?}; expected tier-a, mac, linux, windows, server, tier-b, raspberry_pi, or tier-c"
        ),
    }
}

fn load_manifest(path: &PathBuf) -> Result<AutarkyManifest> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("read manifest {}", path.display()))?;
    AutarkyManifest::parse_json(&raw)
        .with_context(|| format!("parse manifest {}", path.display()))
}

#[cfg(feature = "spoke")]
fn normalize_host_token(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    trimmed.strip_suffix(".local").unwrap_or(&trimmed).to_string()
}

#[cfg(feature = "spoke")]
fn local_hostname() -> Option<String> {
    if let Some(h) = std::env::var_os("HOSTNAME") {
        let norm = normalize_host_token(&h.to_string_lossy());
        if !norm.is_empty() {
            return Some(norm);
        }
    }
    let out = std::process::Command::new("hostname").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let norm = normalize_host_token(&String::from_utf8_lossy(&out.stdout));
    (!norm.is_empty()).then_some(norm)
}

#[cfg(feature = "spoke")]
fn device_os_matches_rust_os(device_os: autarky_core::DeviceOs, rust_os: &str) -> bool {
    matches!(
        (device_os, rust_os),
        (autarky_core::DeviceOs::Darwin, "macos")
            | (autarky_core::DeviceOs::Linux, "linux")
            | (autarky_core::DeviceOs::Win32, "windows")
    )
}

#[cfg(feature = "spoke")]
fn host_token_matches(id_norm: &str, host_norm: &str) -> bool {
    if id_norm == host_norm {
        return true;
    }
    let starts_delimited = |long: &str, short: &str| {
        long.strip_prefix(short)
            .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('.'))
    };
    starts_delimited(host_norm, id_norm) || starts_delimited(id_norm, host_norm)
}

#[cfg(feature = "spoke")]
fn derive_local_spoke_id_for_os(
    manifest: Option<&AutarkyManifest>,
    explicit_local_spoke: Option<&str>,
    rust_os: &str,
    hostname: Option<&str>,
) -> Result<SpokeId> {
    if let Some(raw) = explicit_local_spoke {
        return SpokeId::parse(raw).context("parse --local-spoke");
    }
    if let Some(m) = manifest {
        let os_matches: Vec<_> = m
            .spokes
            .values()
            .filter(|s| device_os_matches_rust_os(s.os, rust_os))
            .collect();

        if let Some(host) = hostname.map(normalize_host_token).filter(|h| !h.is_empty()) {
            if let Some(spoke) = os_matches
                .iter()
                .find(|s| host_token_matches(&normalize_host_token(s.id.as_str()), &host))
            {
                return Ok(spoke.id.clone());
            }
        }

        if let Some(non_hub) = os_matches.iter().find(|s| s.id != m.hub.host_spoke_id) {
            return Ok(non_hub.id.clone());
        }
        if let Some(first_os) = os_matches.first() {
            return Ok(first_os.id.clone());
        }
        if let Some(first) = m.spokes.keys().next() {
            return Ok(first.clone());
        }
        bail!("manifest contains no spokes");
    }
    Ok(SpokeId::parse("local").expect("valid fallback spoke id"))
}

#[cfg(feature = "spoke")]
fn derive_local_spoke_id(
    manifest: Option<&AutarkyManifest>,
    explicit_local_spoke: Option<&str>,
) -> Result<SpokeId> {
    let host = local_hostname();
    derive_local_spoke_id_for_os(
        manifest,
        explicit_local_spoke,
        std::env::consts::OS,
        host.as_deref(),
    )
}

#[cfg(feature = "webui")]
struct BrainRunArgs {
    fleet_id: FleetId,
    ui_port: Option<u16>,
    mesh_bind: Option<String>,
    manifest_path: Option<PathBuf>,
    local_spoke_override: Option<String>,
    state_dir_override: Option<PathBuf>,
    no_llm: bool,
    decisions_endpoint: Option<String>,
    decisions_api_key_env: Option<String>,
    decisions_api_key_ref: Option<String>,
    enable_voice: bool,
    screen_watcher_enabled: bool,
    clef_model_path: Option<PathBuf>,
    clef_mmproj_path: Option<PathBuf>,
    clef_endpoint: Option<String>,
    clef_api_key_env: Option<String>,
    clef_api_key_ref: Option<String>,
    vlm_model_path: Option<PathBuf>,
    vlm_mmproj_path: Option<PathBuf>,
    vlm_endpoint: Option<String>,
    vlm_api_key_env: Option<String>,
    vlm_api_key_ref: Option<String>,
    vlm_residency: String,
}

#[cfg(feature = "webui")]
fn resolve_endpoint_auth(
    env_var: Option<String>,
    op_ref: Option<String>,
    label: &str,
) -> Result<autarky_runtime::secrets::EndpointAuth> {
    use autarky_core::OpSecretRef;
    use autarky_runtime::secrets::EndpointAuth;

    match (env_var, op_ref) {
        (Some(_), Some(_)) => {
            bail!("pass at most one of --{label}-api-key-env or --{label}-api-key-ref")
        }
        (Some(name), None) => Ok(EndpointAuth::EnvVar(name)),
        (None, Some(raw)) => {
            let parsed = OpSecretRef::parse(&raw)
                .with_context(|| format!("parse --{label}-api-key-ref"))?;
            Ok(EndpointAuth::OpRef(parsed))
        }
        (None, None) => Ok(EndpointAuth::None),
    }
}

#[cfg(feature = "webui")]
fn parse_vlm_residency_mode(raw: &str) -> Result<autarky_runtime::vision_agent::VlmResidencyMode> {
    use autarky_runtime::vision_agent::VlmResidencyMode;
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" => Ok(VlmResidencyMode::Auto),
        "co-resident" | "co_resident" | "coresident" => Ok(VlmResidencyMode::CoResident),
        "exclusive-swap" | "exclusive_swap" | "exclusive" => Ok(VlmResidencyMode::ExclusiveSwap),
        other => bail!(
            "invalid --vlm-residency {other:?}; expected auto, co-resident, or exclusive-swap"
        ),
    }
}

#[cfg(feature = "webui")]
async fn run_brain(args: BrainRunArgs) -> Result<()> {
    let BrainRunArgs {
        fleet_id,
        ui_port,
        mesh_bind,
        manifest_path,
        local_spoke_override,
        state_dir_override,
        no_llm,
        decisions_endpoint,
        decisions_api_key_env,
        decisions_api_key_ref,
        enable_voice,
        screen_watcher_enabled,
        clef_model_path,
        clef_mmproj_path,
        clef_endpoint,
        clef_api_key_env,
        clef_api_key_ref,
        vlm_model_path,
        vlm_mmproj_path,
        vlm_endpoint,
        vlm_api_key_env,
        vlm_api_key_ref,
        vlm_residency,
    } = args;
    use autarky_core::{BlockedAppSet, SecretRedactor};
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    use autarky_core::PermissionState;
    use autarky_one::actors::{BrainConfig, BrainRuntime};
    use autarky_one::web;
    use autarky_one::workers::VlmRuntimeConfig;
    use autarky_runtime::decisions::{
        default_qwen3_model_path, locate_llama_server, DecisionEngine, DecisionEngineConfig,
    };
    use autarky_runtime::desktop::{default_platform_stack, SpokeDesktopSession};
    use autarky_runtime::fleet_lock::FleetLockGuard;
    use autarky_runtime::mesh::{MeshServer, PairTokenLedger, PeerAllowlist, PeerIdentity};
    use autarky_runtime::secrets::SecretVault;
    use autarky_runtime::voice::{
        AudioPlaybackSink, VoiceRuntime, DEFAULT_PLAYBACK_CAPACITY_SAMPLES,
    };
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::Arc;

    let decisions_auth =
        resolve_endpoint_auth(decisions_api_key_env, decisions_api_key_ref, "decisions")?;
    let clef_auth = resolve_endpoint_auth(clef_api_key_env, clef_api_key_ref, "clef")?;
    let vlm_auth = resolve_endpoint_auth(vlm_api_key_env, vlm_api_key_ref, "vlm")?;
    let residency_mode = parse_vlm_residency_mode(&vlm_residency)?;

    let paths = resolve_fleet_environment(&fleet_id, state_dir_override);
    let _fleet_lock = FleetLockGuard::acquire(&paths.lock_file).with_context(|| {
        format!(
            "acquire fleet lock for fleet={}",
            fleet_id.as_str()
        )
    })?;
    let manifest = manifest_path.as_ref().map(load_manifest).transpose()?;
    let local_spoke_id =
        derive_local_spoke_id(manifest.as_ref(), local_spoke_override.as_deref())?;
    let state_dir = paths.state_dir.clone();
    let identity_path = paths.identity_file.clone();
    let allowlist_path = paths.allowlist_file.clone();
    let identity = PeerIdentity::load_or_generate(&identity_path)
        .with_context(|| format!("load or generate {}", identity_path.display()))?;
    let allowlist = PeerAllowlist::load_or_empty(&allowlist_path)
        .with_context(|| format!("load allowlist {}", allowlist_path.display()))?;
    let kill_switch = KillSwitchLatch::new();
    let pair_ledger = PairTokenLedger::new();
    let redactor = SecretRedactor::with_default_blocklist();
    let vault_name = "Autarky".to_string();

    let resolved_ui_port = ui_port.unwrap_or_else(|| default_ui_port_for(&fleet_id));
    let resolved_mesh_port = default_mesh_port_for(&fleet_id);
    let resolved_mesh_bind = match mesh_bind.as_deref() {
        Some(raw) => Some(MeshBindAddr::parse(raw).context("parse --mesh-bind")?),
        None => detect_local_mesh_ipv4().map(|ip| MeshBindAddr::new(ip, resolved_mesh_port)),
    };
    let mesh_handle = match resolved_mesh_bind {
        Some(bind_addr) => {
            let server = MeshServer::bind_with_idle_timeout(
                bind_addr,
                identity.clone(),
                allowlist.clone(),
                pair_ledger.clone(),
                kill_switch.clone(),
                DeviceTier::TierACompute,
                MeshServer::DEFAULT_IDLE_TIMEOUT,
            )
            .await
            .with_context(|| format!("bind mesh server on {}", bind_addr.socket_addr()))?;
            let handle = Arc::new(server.spawn().context("spawn mesh server")?);
            println!("mesh listening on {}", handle.local_addr());
            Some(handle)
        }
        None => {
            eprintln!(
                "mesh disabled: no local 100.96.0.0/12 interface detected and --mesh-bind not provided"
            );
            None
        }
    };

    let advertise_mesh_addr = match mesh_handle.as_ref() {
        Some(handle) => match handle.local_addr() {
            SocketAddr::V4(v4) => Some(
                MeshBindAddr::from_socket(v4)
                    .context("convert bound mesh socket addr to MeshBindAddr")?,
            ),
            SocketAddr::V6(v6) => {
                bail!("mesh server bound unexpected IPv6 address {v6}")
            }
        },
        None => None,
    };

    let decisions = if no_llm {
        println!("decisions disabled (--no-llm)");
        None
    } else if let Some(endpoint) = decisions_endpoint.as_deref() {
        let cfg = DecisionEngineConfig::phase1_qwen3_local();
        match DecisionEngine::with_endpoint_auth(
            endpoint,
            decisions_auth.clone(),
            None,
            cfg,
            kill_switch.clone(),
        ) {
            Ok(engine) => {
                println!(
                    "decisions engine=external endpoint={}",
                    engine.endpoint_url().unwrap_or(endpoint)
                );
                Some(Arc::new(engine))
            }
            Err(err) => {
                eprintln!("decisions endpoint invalid ({err}); continuing without llm");
                None
            }
        }
    } else {
        let llama_bin = locate_llama_server(None);
        let model_path = default_qwen3_model_path();
        match (llama_bin, model_path.is_file()) {
            (Some(bin), true) => {
                let cfg = DecisionEngineConfig::phase1_qwen3_local()
                    .with_llama_server_bin(bin)
                    .with_model_path(model_path);
                match DecisionEngine::start_with_llama(cfg, kill_switch.clone()).await {
                    Ok(engine) => {
                        println!(
                            "decisions engine=qwen3-1.7b endpoint={}",
                            engine.endpoint_url().unwrap_or("unknown")
                        );
                        Some(Arc::new(engine))
                    }
                    Err(err) => {
                        eprintln!("decisions startup failed ({err}); continuing without local llm");
                        None
                    }
                }
            }
            (None, _) => {
                eprintln!("decisions disabled: llama-server binary not found");
                None
            }
            (_, false) => {
                eprintln!(
                    "decisions disabled: Qwen3 model not found at {}",
                    model_path.display()
                );
                None
            }
        }
    };

    let (voice_runtime, voice_output, _headless_ring) = if enable_voice {
        match resolve_voice_worker_config() {
            Some(cfg) => {
                let sink_init = match AudioPlaybackSink::new_with_cpal(
                    DEFAULT_PLAYBACK_CAPACITY_SAMPLES,
                    kill_switch.clone(),
                ) {
                    Ok((sink, handle)) => Ok((sink, Some(handle), None)),
                    Err(cpal_err) => {
                        eprintln!(
                            "voice speaker output unavailable ({cpal_err}); falling back to headless playback"
                        );
                        AudioPlaybackSink::new_headless(
                            DEFAULT_PLAYBACK_CAPACITY_SAMPLES,
                            kill_switch.clone(),
                        )
                        .map(|(sink, ring)| (sink, None, Some(ring)))
                    }
                };
                match sink_init {
                    Ok((sink, cpal_handle, headless_ring)) => {
                        let red = redactor.clone();
                        match tokio::task::spawn_blocking(move || {
                            VoiceRuntime::with_persistent_onnx(cfg, sink, red)
                        })
                        .await
                        {
                            Ok(Ok(vr)) => {
                                println!("voice runtime=persistent-onnx");
                                (Some(vr), cpal_handle, headless_ring)
                            }
                            Ok(Err(err)) => {
                                eprintln!("voice startup failed ({err}); continuing without voice");
                                (None, None, None)
                            }
                            Err(err) => {
                                eprintln!(
                                    "voice startup task failed ({err}); continuing without voice"
                                );
                                (None, None, None)
                            }
                        }
                    }
                    Err(err) => {
                        eprintln!("voice playback init failed ({err}); continuing without voice");
                        (None, None, None)
                    }
                }
            }
            None => {
                eprintln!(
                    "voice disabled: python3 or local Parakeet/Kokoro ONNX models not found"
                );
                (None, None, None)
            }
        }
    } else {
        (None, None, None)
    };

    let (lazy_vault_tx, lazy_vault_rx) = tokio::sync::oneshot::channel();
    {
        let bg_vault_name = vault_name.clone();
        let bg_redactor = redactor.clone();
        let _ = std::thread::Builder::new()
            .name("autarky-keychain-open".to_string())
            .spawn(move || {
                let loaded = match SecretVault::open_from_keychain(&bg_vault_name, bg_redactor.clone()) {
                    Ok(vault) => Some(Arc::new(vault)),
                    Err(err) => {
                        let scrubbed = bg_redactor.scrub(&err.to_string());
                        eprintln!("secret vault unavailable: {}", scrubbed.as_str());
                        None
                    }
                };
                let _ = lazy_vault_tx.send(loaded);
            });
    }

    let (obs, act, ov) = default_platform_stack();
    let local_desktop_session = Arc::new(SpokeDesktopSession::new(
        obs,
        act,
        ov,
        kill_switch.clone(),
        BlockedAppSet::security_defaults(),
        Arc::new(redactor.clone()),
    ));
    #[cfg(target_os = "macos")]
    let local_takeover_monitor = if autarky_runtime::desktop::is_gui_session()
        && local_desktop_session
            .probe_capabilities()
            .permissions
            .listen_input
            == PermissionState::Granted
    {
        match autarky_runtime::desktop::macos::MacOsTakeoverMonitor::start(
            local_desktop_session.takeover_counter(),
            kill_switch.clone(),
        ) {
            Ok(mon) => Some(mon),
            Err(err) => {
                eprintln!("local takeover monitor disabled: {err}");
                None
            }
        }
    } else {
        None
    };
    #[cfg(target_os = "windows")]
    let local_takeover_monitor = if autarky_runtime::desktop::is_gui_session()
        && local_desktop_session
            .probe_capabilities()
            .permissions
            .listen_input
            == PermissionState::Granted
    {
        match autarky_runtime::desktop::WindowsTakeoverMonitor::start(
            local_desktop_session.takeover_counter(),
            kill_switch.clone(),
        ) {
            Ok(mon) => Some(mon),
            Err(err) => {
                eprintln!("local takeover monitor disabled: {err}");
                None
            }
        }
    } else {
        None
    };

    let local_spoke_for_takeover = local_spoke_id.clone();
    let vlm_config = VlmRuntimeConfig {
        endpoint: vlm_endpoint,
        model_path: vlm_model_path,
        mmproj_path: vlm_mmproj_path,
        auth: vlm_auth,
        residency_mode,
        ..VlmRuntimeConfig::default()
    };

    let runtime = BrainRuntime::spawn(BrainConfig {
        fleet_id: fleet_id.clone(),
        manifest,
        state_dir: Some(state_dir.clone()),
        brain_mesh_addr: advertise_mesh_addr,
        brain_pubkey: identity.public_key_bytes(),
        vault_name,
        local_spoke_id,
        enable_orca_polling: true,
        enable_background_probes: true,
        kill_switch: Some(kill_switch),
        pair_ledger: Some(pair_ledger),
        mesh_handle,
        allowlist: Some(allowlist),
        allowlist_path: Some(allowlist_path),
        decisions,
        voice_runtime,
        voice_output,
        secret_vault: None,
        lazy_secret_vault: Some(lazy_vault_rx),
        clef_model_path,
        clef_mmproj_path,
        clef_endpoint,
        clef_auth: Some(clef_auth),
        local_desktop_session: Some(Arc::clone(&local_desktop_session)),
        vlm_config: Some(vlm_config),
        screen_watcher_enabled,
        redactor,
        ..BrainConfig::default()
    });

    let takeover_poll_task = {
        let runtime_for_caps = runtime.clone();
        let workers = runtime.workers.clone();
        let session = Arc::clone(&local_desktop_session);
        let takeover_gen = session.takeover_counter();
        let mut last_gen = takeover_gen.load(std::sync::atomic::Ordering::Acquire);
        let mut last_display_gen = autarky_runtime::desktop::display_config_generation();
        let mut pending_display_reprobe_at: Option<tokio::time::Instant> = None;
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_millis(25));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                let current = takeover_gen.load(std::sync::atomic::Ordering::Acquire);
                if current != last_gen {
                    last_gen = current;
                    let _ = session.release_all_held_now();
                    workers.notify_user_takeover(&local_spoke_for_takeover);
                }
                let current_display_gen = autarky_runtime::desktop::display_config_generation();
                if current_display_gen != last_display_gen {
                    last_display_gen = current_display_gen;
                    pending_display_reprobe_at =
                        Some(tokio::time::Instant::now() + std::time::Duration::from_millis(150));
                }
                if let Some(deadline) = pending_display_reprobe_at {
                    if tokio::time::Instant::now() >= deadline {
                        pending_display_reprobe_at = None;
                        let session_probe = Arc::clone(&session);
                        if let Ok(snap) =
                            tokio::task::spawn_blocking(move || session_probe.probe_capabilities())
                                .await
                        {
                            let caps = autarky_runtime::mesh::MeshCapabilities {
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
                            runtime_for_caps.update_local_capabilities(caps).await;
                        }
                    }
                }
            }
        })
    };

    let ui_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), resolved_ui_port);
    let server = web::start_server(ui_addr, runtime.clone())
        .await
        .context("start localhost webui server")?;

    let mesh_label = advertise_mesh_addr
        .map(|addr| addr.socket_addr().to_string())
        .unwrap_or_else(|| "disabled".to_string());
    let _runtime_guard = write_runtime_descriptor(
        &state_dir,
        &RuntimeDescriptor {
            fleet_id: fleet_id.clone(),
            ui_port: server.addr.port(),
            launch_token: server.launch_token.clone(),
            mesh_bind: advertise_mesh_addr.map(|addr| addr.socket_addr().to_string()),
            pid: std::process::id(),
        },
    )?;

    println!(
        "autarky-one brain fleet={} ui={} mesh={}",
        fleet_id.as_str(),
        server.launch_url,
        mesh_label
    );

    autarky_one::shutdown_signal().await;
    takeover_poll_task.abort();
    let _ = local_desktop_session.release_all_held_now();
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    drop(local_takeover_monitor);
    runtime.shutdown().await;
    server.shutdown_graceful().await;
    drop(runtime);
    Ok(())
}

#[cfg(not(feature = "webui"))]
async fn run_brain() -> Result<()> {
    bail!("autarky-one brain requires the brain-full/webui feature profile");
}

#[cfg(feature = "edge")]
fn parse_pin_state(raw: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "high" | "1" | "on" | "true" => Ok(true),
        "low" | "0" | "off" | "false" => Ok(false),
        other => bail!("invalid pin state {other:?}; expected high or low"),
    }
}

#[cfg(feature = "edge")]
async fn run_mcu(action: McuCliCommand) -> Result<()> {
    use autarky_core::SerialPortPath;
    use autarky_runtime::mcu::{McuBridge, McuCommand, McuTelemetry};
    use std::time::Duration;

    match action {
        McuCliCommand::Scan => {
            let ports = McuBridge::scan_usb_serial_ports();
            if ports.is_empty() {
                println!("No USB serial MCU bridges detected.");
            } else {
                for dev in ports {
                    println!("{} ({})", dev.port.as_str(), dev.label);
                }
            }
        }
        McuCliCommand::Ping { port, timeout_ms } => {
            if timeout_ms == 0 {
                bail!("--timeout-ms must be greater than zero");
            }
            let serial_port = SerialPortPath::parse(&port).context("parse serial port path")?;
            let reply = McuBridge::send_command_to_port(
                &serial_port,
                &McuCommand::Ping,
                Duration::from_millis(timeout_ms),
            )
            .await
            .with_context(|| format!("ping MCU on {}", serial_port.as_str()))?;
            match reply {
                McuTelemetry::Pong => println!("pong"),
                other => println!("{other:?}"),
            }
        }
        McuCliCommand::SetPin {
            port,
            pin,
            state,
            timeout_ms,
        } => {
            if timeout_ms == 0 {
                bail!("--timeout-ms must be greater than zero");
            }
            let serial_port = SerialPortPath::parse(&port).context("parse serial port path")?;
            let high = parse_pin_state(&state)?;
            let reply = McuBridge::send_command_to_port(
                &serial_port,
                &McuCommand::SetPin { pin, high },
                Duration::from_millis(timeout_ms),
            )
            .await
            .with_context(|| format!("set pin {pin} on {}", serial_port.as_str()))?;
            match reply {
                McuTelemetry::PinState { pin, high } => {
                    println!("pin_state pin={pin} high={high}");
                }
                other => println!("{other:?}"),
            }
        }
    }
    Ok(())
}

#[cfg(not(feature = "edge"))]
async fn run_mcu(_action: McuCliCommand) -> Result<()> {
    bail!("autarky-one mcu requires the edge, spoke, or brain-full profile");
}

#[cfg(feature = "edge")]
async fn run_spoke_join(
    pair_uri: String,
    fleet: Option<FleetId>,
    spoke_id_override: Option<String>,
    state_dir_override: Option<PathBuf>,
    heartbeat_secs: u64,
) -> Result<()> {
    autarky_one::spoke::run_spoke_join(
        &pair_uri,
        spoke_id_override,
        fleet,
        state_dir_override,
        heartbeat_secs,
    )
    .await
}

#[cfg(not(feature = "edge"))]
async fn run_spoke_join(
    _pair_uri: String,
    _fleet: Option<FleetId>,
    _spoke_id: Option<String>,
    _state_dir: Option<PathBuf>,
    _heartbeat_secs: u64,
) -> Result<()> {
    bail!("autarky-one spoke join requires the edge, spoke, or brain-full profile");
}

#[cfg(feature = "edge")]
async fn run_spoke_connect(
    fleet: Option<FleetId>,
    state_dir_override: Option<PathBuf>,
    heartbeat_secs: u64,
) -> Result<()> {
    autarky_one::spoke::run_spoke_connect(fleet, state_dir_override, heartbeat_secs).await
}

#[cfg(not(feature = "edge"))]
async fn run_spoke_connect(
    _fleet: Option<FleetId>,
    _state_dir: Option<PathBuf>,
    _heartbeat_secs: u64,
) -> Result<()> {
    bail!("autarky-one spoke connect requires the edge, spoke, or brain-full profile");
}

#[cfg(feature = "webui")]
async fn run_fleet_list(state_dir_override: Option<PathBuf>) -> Result<()> {
    let base = state_dir_override.unwrap_or_else(autarky_one::resolve_base_state_dir);
    let fleets = list_running_fleets(&base);
    if fleets.is_empty() {
        println!("No running fleets found.");
    } else {
        for info in fleets {
            println!(
                "fleet={} ui=http://127.0.0.1:{} mesh={} pid={} state={}",
                info.fleet_id.as_str(),
                info.ui_port,
                info.mesh_bind.as_deref().unwrap_or("disabled"),
                info.pid,
                info.state_dir.display()
            );
        }
    }
    Ok(())
}

#[cfg(not(feature = "webui"))]
async fn run_fleet_list(_state_dir_override: Option<PathBuf>) -> Result<()> {
    bail!("autarky-one fleet list requires the brain-full/webui profile");
}

#[cfg(feature = "webui")]
async fn run_pair(
    fleet_id: FleetId,
    class: &str,
    state_dir_override: Option<PathBuf>,
) -> Result<()> {
    use autarky_core::UiCommand;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::{header, HeaderValue};
    use tokio_tungstenite::tungstenite::Message;

    let device_class = parse_device_class(class)?;
    let paths = resolve_fleet_environment(&fleet_id, state_dir_override);
    let desc_path = paths.runtime_descriptor;
    let raw = std::fs::read_to_string(&desc_path).with_context(|| {
        format!(
            "no running brain descriptor at {}; start `autarky-one brain --fleet {}` first",
            desc_path.display(),
            fleet_id.as_str()
        )
    })?;
    let desc: RuntimeDescriptor =
        serde_json::from_str(&raw).context("parse running brain descriptor")?;

    let ws_url = format!(
        "ws://127.0.0.1:{}/ws?token={}",
        desc.ui_port, desc.launch_token
    );
    let origin = format!("http://127.0.0.1:{}", desc.ui_port);
    let mut req = ws_url.into_client_request().context("build ws request")?;
    req.headers_mut().insert(
        header::ORIGIN,
        HeaderValue::from_str(&origin).context("origin header")?,
    );

    let (ws_stream, _) = tokio_tungstenite::connect_async(req)
        .await
        .context("connect to running brain websocket")?;
    let (mut write, mut read) = ws_stream.split();
    let payload = serde_json::to_string(&UiCommand::StartPair {
        class: device_class,
    })
    .context("serialize start_pair command")?;
    write
        .send(Message::Text(payload.into()))
        .await
        .context("send start_pair command")?;

    let (uri, shell_command) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let msg = read
                .next()
                .await
                .context("brain websocket closed before pair invite")?
                .context("read pair invite frame")?;
            match msg {
                Message::Ping(_) | Message::Pong(_) => continue,
                Message::Text(t) => {
                    let value: serde_json::Value =
                        serde_json::from_str(&t).context("parse brain event json")?;
                    match value["type"].as_str() {
                        Some("pair_invite_issued") => {
                            let uri = value["uri"].as_str().context("missing uri field")?;
                            let shell_command = value["shellCommand"]
                                .as_str()
                                .context("missing shellCommand field")?;
                            return Ok((uri.to_string(), shell_command.to_string()));
                        }
                        Some("error") => {
                            let err = value["message"].as_str().unwrap_or("unknown brain error");
                            bail!("brain rejected pair request: {err}");
                        }
                        _ => continue,
                    }
                }
                Message::Close(_) => bail!("brain websocket closed before pair invite"),
                _ => continue,
            }
        }
    })
    .await
    .context("timed out waiting for pair_invite_issued")??;
    println!("pair_uri={uri}");
    println!("install={shell_command}");
    Ok(())
}

#[cfg(not(feature = "webui"))]
async fn run_pair(_fleet_id: FleetId, class: &str, _state_dir: Option<PathBuf>) -> Result<()> {
    let _ = parse_device_class(class)?;
    bail!("autarky-one pair requires a running brain with the brain-full/webui profile");
}

#[cfg(feature = "edge")]
async fn run_secrets(action: SecretsCommand) -> Result<()> {
    use autarky_runtime::secrets::SecretVault;

    match action {
        SecretsCommand::Bootstrap {
            vault,
            service_account,
        } => {
            let outcome = SecretVault::bootstrap_dedicated_vault(&vault, &service_account)
                .await
                .context("bootstrap 1Password dedicated vault")?;
            println!("secrets bootstrap outcome={outcome:?}");
        }
        SecretsCommand::Status => {
            let ssh = SecretVault::probe_ssh_agent();
            println!(
                "secrets backend=op-cli ssh_agent_available={} platform={} socket={}",
                ssh.available,
                ssh.platform,
                ssh.socket_path.as_deref().unwrap_or("none")
            );
        }
    }
    Ok(())
}

#[cfg(not(feature = "edge"))]
async fn run_secrets(_action: SecretsCommand) -> Result<()> {
    bail!("autarky-one secrets requires the edge, spoke, or brain-full profile");
}

async fn run_doctor(
    fleet: Option<FleetId>,
    manifest_path: Option<PathBuf>,
    local_spoke_override: Option<String>,
) -> Result<()> {
    let fleet_id = fleet.unwrap_or_else(FleetId::default_fleet);
    let manifest = manifest_path.as_ref().map(load_manifest).transpose()?;
    let latch = KillSwitchLatch::new();
    let profile = autarky_runtime::enabled_profile();
    println!(
        "profile={profile} fleet={} halted={}",
        fleet_id.as_str(),
        latch.is_halted()
    );

    #[cfg(feature = "edge")]
    {
        let ssh = autarky_runtime::secrets::SecretVault::probe_ssh_agent();
        let op_found = std::process::Command::new("op")
            .arg("--version")
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string());
        println!(
            "secrets op={} ssh_agent_available={} platform={} socket={}",
            op_found.as_deref().unwrap_or("missing"),
            ssh.available,
            ssh.platform,
            ssh.socket_path.as_deref().unwrap_or("none")
        );
    }

    #[cfg(feature = "spoke")]
    {
        let spoke_id =
            derive_local_spoke_id(manifest.as_ref(), local_spoke_override.as_deref())?;
        println!("local_spoke={}", spoke_id.as_str());
        let cfg = autarky_runtime::orca::OrcaProviderConfig::local_default(spoke_id);
        let provider = autarky_runtime::orca::OrcaProvider::new(cfg);
        if let Some(endpoint) = provider.endpoints().first() {
            match provider.probe_status(endpoint).await {
                Ok(status) => println!("orca={}", status.as_str()),
                Err(err) => println!("orca=unavailable ({err})"),
            }
        }
    }

    #[cfg(not(feature = "spoke"))]
    let _ = local_spoke_override;

    #[cfg(feature = "brain-full")]
    {
        let llama_bin = autarky_runtime::decisions::locate_llama_server(None);
        let model_path = autarky_runtime::decisions::default_qwen3_model_path();
        println!(
            "decisions llama_server={} qwen3_model_present={} path={}",
            llama_bin
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "missing".to_string()),
            model_path.exists(),
            model_path.display()
        );
    }

    if let (Some(path), Some(loaded)) = (manifest_path, manifest) {
        println!(
            "manifest=ok path={} spokes={} repos={} secrets={}",
            path.display(),
            loaded.spokes.len(),
            loaded.repos.len(),
            loaded.secrets.len()
        );
    }

    Ok(())
}

async fn async_main(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Brain(boxed) => {
            let BrainCliArgs {
                fleet,
                ui_port,
                mesh_bind,
                manifest,
                local_spoke,
                state_dir,
                no_llm,
                decisions_endpoint,
                voice,
                screen_watcher,
                clef_model,
                clef_mmproj,
                clef_endpoint,
                clef_api_key_env,
                clef_api_key_ref,
                decisions_api_key_env,
                decisions_api_key_ref,
                vlm_model,
                vlm_mmproj,
                vlm_endpoint,
                vlm_api_key_env,
                vlm_api_key_ref,
                vlm_residency,
            } = *boxed;
            let fleet_id = fleet.unwrap_or_else(FleetId::default_fleet);
            #[cfg(feature = "webui")]
            {
                run_brain(BrainRunArgs {
                    fleet_id,
                    ui_port,
                    mesh_bind,
                    manifest_path: manifest,
                    local_spoke_override: local_spoke,
                    state_dir_override: state_dir,
                    no_llm,
                    decisions_endpoint,
                    decisions_api_key_env,
                    decisions_api_key_ref,
                    enable_voice: voice,
                    screen_watcher_enabled: screen_watcher,
                    clef_model_path: clef_model,
                    clef_mmproj_path: clef_mmproj,
                    clef_endpoint,
                    clef_api_key_env,
                    clef_api_key_ref,
                    vlm_model_path: vlm_model,
                    vlm_mmproj_path: vlm_mmproj,
                    vlm_endpoint,
                    vlm_api_key_env,
                    vlm_api_key_ref,
                    vlm_residency,
                })
                .await
            }
            #[cfg(not(feature = "webui"))]
            {
                let _ = (
                    fleet_id,
                    ui_port,
                    mesh_bind,
                    manifest,
                    local_spoke,
                    state_dir,
                    no_llm,
                    decisions_endpoint,
                    voice,
                    screen_watcher,
                    clef_model,
                    clef_mmproj,
                    clef_endpoint,
                    clef_api_key_env,
                    clef_api_key_ref,
                    decisions_api_key_env,
                    decisions_api_key_ref,
                    vlm_model,
                    vlm_mmproj,
                    vlm_endpoint,
                    vlm_api_key_env,
                    vlm_api_key_ref,
                    vlm_residency,
                );
                run_brain().await
            }
        }
        Command::Fleet { action } => match action {
            FleetCommand::List { state_dir } => run_fleet_list(state_dir).await,
        },
        Command::Mcu { action } => run_mcu(action).await,
        Command::Spoke { action } => match action {
            SpokeCommand::Join {
                pair_uri,
                fleet,
                spoke_id,
                state_dir,
                heartbeat_secs,
            } => run_spoke_join(pair_uri, fleet, spoke_id, state_dir, heartbeat_secs).await,
            SpokeCommand::Connect {
                fleet,
                state_dir,
                heartbeat_secs,
            } => run_spoke_connect(fleet, state_dir, heartbeat_secs).await,
        },
        Command::Pair {
            fleet,
            class,
            state_dir,
        } => run_pair(fleet.unwrap_or_else(FleetId::default_fleet), &class, state_dir).await,
        Command::Secrets { action } => run_secrets(action).await,
        Command::Doctor {
            fleet,
            manifest,
            local_spoke,
        } => run_doctor(fleet, manifest, local_spoke).await,
    }
}

#[cfg(all(target_os = "macos", feature = "spoke"))]
struct StopMacOsLoopGuard;

#[cfg(all(target_os = "macos", feature = "spoke"))]
impl Drop for StopMacOsLoopGuard {
    fn drop(&mut self) {
        autarky_runtime::desktop::stop_macos_app_loop();
    }
}

fn run_on_tokio(cli: Cli) -> Result<()> {
    #[cfg(any(feature = "webui", feature = "edge"))]
    {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("build tokio runtime")?
            .block_on(async_main(cli))
    }
    #[cfg(not(any(feature = "webui", feature = "edge")))]
    {
        let _ = cli;
        bail!("autarky-one requires edge, spoke, or brain-full feature profile")
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    #[cfg(all(target_os = "macos", feature = "spoke"))]
    {
        let needs_gui_loop = matches!(
            cli.command,
            Command::Brain { .. } | Command::Spoke { .. }
        ) && autarky_runtime::desktop::is_gui_session();

        if needs_gui_loop {
            autarky_runtime::desktop::init_macos_app_accessory();
            let worker = std::thread::Builder::new()
                .name("autarky-tokio-main".to_string())
                .spawn(move || {
                    let _stop_guard = StopMacOsLoopGuard;
                    run_on_tokio(cli)
                })
                .context("spawn autarky-tokio-main thread")?;
            autarky_runtime::desktop::run_macos_app_loop();
            return match worker.join() {
                Ok(res) => res,
                Err(_) => bail!("autarky-tokio-main thread panicked"),
            };
        }
    }

    run_on_tokio(cli)
}

#[cfg(all(test, feature = "webui", unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn write_runtime_descriptor_enforces_modes_and_ignores_symlink_tmp() {
        let base = std::env::temp_dir().join(format!("autarky-desc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let state_dir = base.join("state");
        let victim = base.join("victim.txt");
        std::fs::create_dir_all(&base).expect("create base dir");
        std::fs::write(&victim, b"untouched").expect("write victim");

        let desc = RuntimeDescriptor {
            fleet_id: FleetId::default_fleet(),
            ui_port: 7420,
            launch_token: "tok".to_string(),
            mesh_bind: Some("100.96.0.2:7421".to_string()),
            pid: std::process::id(),
        };

        let guard = write_runtime_descriptor(&state_dir, &desc).expect("fresh write");
        let dir_mode = std::fs::metadata(&state_dir)
            .expect("dir meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        let file_mode = std::fs::metadata(&guard.0)
            .expect("file meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);
        let guard_path = guard.0.clone();
        drop(guard);
        assert!(!guard_path.exists());

        let other_desc = RuntimeDescriptor {
            fleet_id: FleetId::default_fleet(),
            ui_port: 7420,
            launch_token: "tok".to_string(),
            mesh_bind: None,
            pid: std::process::id().wrapping_add(1),
        };
        let other_guard = write_runtime_descriptor(&state_dir, &other_desc).expect("other pid");
        let written = std::fs::read_to_string(&other_guard.0).expect("read other desc");
        assert!(written.contains("\"meshBind\":null"), "got {written}");
        let other_path = other_guard.0.clone();
        drop(other_guard);
        assert!(other_path.exists());

        let planted_tmp = state_dir.join("brain-runtime.json.tmp");
        std::os::unix::fs::symlink(&victim, &planted_tmp).expect("plant symlink");
        let guard2 = write_runtime_descriptor(&state_dir, &desc).expect("write with planted tmp");
        assert_eq!(std::fs::read(&victim).expect("read victim"), b"untouched");
        assert!(guard2.0.exists());
        drop(guard2);

        let symlink_dir = base.join("symlink-state");
        std::os::unix::fs::symlink(&state_dir, &symlink_dir).expect("plant dir symlink");
        assert!(write_runtime_descriptor(&symlink_dir, &desc).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn parse_device_class_accepts_raspberry_pi_aliases() {
        assert_eq!(
            parse_device_class("raspberry_pi").expect("underscore"),
            DeviceClass::RaspberryPi
        );
        assert_eq!(
            parse_device_class("raspberry-pi").expect("hyphen"),
            DeviceClass::RaspberryPi
        );
    }

    #[test]
    fn parse_mesh_ipv4_matches_only_cloudflare_one_cidr() {
        let non_mesh = "lo0: inet 127.0.0.1 netmask 0xff000000\nen0: inet 192.168.1.42/24 brd 192.168.1.255";
        assert_eq!(parse_mesh_ipv4_from_output(non_mesh), None);

        let peer_only = "utun4: inet 192.168.1.5 --> 100.96.0.1 netmask 0xffffffff";
        assert_eq!(parse_mesh_ipv4_from_output(peer_only), None);

        let with_mesh = "en0: inet 192.168.1.42\nutun4: inet 100.96.0.2 --> 100.96.0.1";
        let found = parse_mesh_ipv4_from_output(with_mesh).expect("finds mesh ip");
        assert_eq!(found.ipv4().to_string(), "100.96.0.2");
    }

    #[test]
    fn cli_parses_spoke_join_and_connect_and_rejects_bare_spoke() {
        let join_cli = Cli::try_parse_from([
            "autarky-one",
            "spoke",
            "join",
            "evaristo://pair?token=pk_abc&brain=100.96.0.2:7421&exp=9999&tier=tier-b&pk=00",
            "--spoke-id",
            "pi-lab",
            "--heartbeat-secs",
            "5",
        ])
        .expect("parse spoke join");
        assert!(matches!(
            join_cli.command,
            Command::Spoke {
                action: SpokeCommand::Join { .. },
            }
        ));

        let connect_cli = Cli::try_parse_from([
            "autarky-one",
            "spoke",
            "connect",
            "--heartbeat-secs",
            "3",
        ])
        .expect("parse spoke connect");
        assert!(matches!(
            connect_cli.command,
            Command::Spoke {
                action: SpokeCommand::Connect {
                    heartbeat_secs: 3,
                    ..
                },
            }
        ));

        assert!(
            Cli::try_parse_from(["autarky-one", "spoke"]).is_err(),
            "bare spoke without subcommand must fail"
        );
        assert!(
            Cli::try_parse_from([
                "autarky-one",
                "spoke",
                "--id",
                "pi-lab",
                "--mesh-bind",
                "100.96.0.5:7421",
            ])
            .is_err(),
            "removed legacy spoke flags must fail"
        );
    }

    #[test]
    fn derive_local_spoke_id_selects_non_hub_os_match_and_honors_override() {
        let manifest_json = r#"{
            "schemaVersion": 1,
            "meshProvider": "cloudflare-one",
            "syncIntervalSec": 120,
            "hub": {
                "hostSpokeId": "node2-mac",
                "host": "100.96.0.3",
                "user": "hub-user",
                "bareRoot": "/srv/autarky-bare",
                "transport": { "kind": "openssh-git-shell", "port": 22, "gitShellPath": "/usr/bin/git-shell" }
            },
            "compute": {
                "spokeId": "node3-omarchy",
                "host": "100.96.0.4",
                "user": "compute-user",
                "transport": "openssh",
                "port": 22
            },
            "spokes": {
                "autarky-hub": { "id": "autarky-hub", "os": "linux", "dualBootPair": null },
                "node1-mac": { "id": "node1-mac", "os": "darwin", "dualBootPair": null },
                "node2-mac": { "id": "node2-mac", "os": "darwin", "dualBootPair": null },
                "node3-win": { "id": "node3-win", "os": "win32", "dualBootPair": "node3-omarchy" },
                "node3-omarchy": { "id": "node3-omarchy", "os": "linux", "dualBootPair": "node3-win" }
            },
            "repos": {},
            "deskflow": null
        }"#;
        let manifest = AutarkyManifest::parse_json(manifest_json).expect("valid manifest");

        let mac_pick = derive_local_spoke_id_for_os(Some(&manifest), None, "macos", Some("workstation.local"))
            .expect("macos pick");
        assert_eq!(mac_pick.as_str(), "node1-mac");

        let mac_host_pick = derive_local_spoke_id_for_os(Some(&manifest), None, "macos", Some("node2-mac.local"))
            .expect("macos host match");
        assert_eq!(mac_host_pick.as_str(), "node2-mac");

        let explicit_pick = derive_local_spoke_id_for_os(Some(&manifest), Some("node3-omarchy"), "macos", None)
            .expect("explicit pick");
        assert_eq!(explicit_pick.as_str(), "node3-omarchy");

        assert!(!host_token_matches("node1", "node10-mac"));
        assert!(host_token_matches("node1", "node1-mac"));
        assert!(host_token_matches("node2-mac", "node2-mac"));
    }
}
