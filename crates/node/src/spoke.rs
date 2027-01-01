use anyhow::{bail, Context, Result};
use autarky_core::{KillSwitchLatch, MeshBindAddr, PairInviteUri, SpokeId};
use autarky_runtime::fs_util::atomic_write_private;
use autarky_runtime::mesh::{
    decode_pubkey_hex, encode_pubkey_hex, MeshClient, MeshClientFrame, MeshError, PeerIdentity,
};
use serde::{Deserialize, Serialize};
use std::future::Future;
#[cfg(any(test, feature = "test-support"))]
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const SPOKE_IDENTITY_FILE: &str = "spoke-identity.key";
const SPOKE_ENROLLMENT_FILE: &str = "brain-enrollment.json";
const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_secs(1);
const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrainEnrollment {
    pub brain_addr: String,
    pub brain_pubkey_hex: String,
    pub spoke_id: String,
}

impl BrainEnrollment {
    fn from_parts(brain_addr: MeshBindAddr, brain_pubkey: &[u8; 32], spoke_id: &SpokeId) -> Self {
        Self {
            brain_addr: brain_addr.socket_addr().to_string(),
            brain_pubkey_hex: encode_pubkey_hex(brain_pubkey),
            spoke_id: spoke_id.as_str().to_string(),
        }
    }

    fn parse_parts(&self) -> Result<(MeshBindAddr, [u8; 32], SpokeId)> {
        let brain_addr = MeshBindAddr::parse(&self.brain_addr)
            .with_context(|| format!("invalid enrollment brainAddr {:?}", self.brain_addr))?;
        let brain_pubkey = decode_pubkey_hex(&self.brain_pubkey_hex)
            .context("invalid enrollment brainPubkeyHex")?;
        let spoke_id = SpokeId::parse(&self.spoke_id)
            .with_context(|| format!("invalid enrollment spokeId {:?}", self.spoke_id))?;
        Ok((brain_addr, brain_pubkey, spoke_id))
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
    pair_uri: &str,
    spoke_id_override: Option<String>,
    state_dir: &Path,
) -> Result<(PairInviteUri, PeerIdentity, SpokeId)> {
    let invite = PairInviteUri::parse(pair_uri).context("parse pair invite URI")?;
    let identity_path = state_dir.join(SPOKE_IDENTITY_FILE);
    let identity = PeerIdentity::load_or_generate(&identity_path)
        .with_context(|| format!("load or generate {}", identity_path.display()))?;
    let spoke_id = match spoke_id_override {
        Some(raw) => SpokeId::parse(&raw).context("parse --spoke-id")?,
        None => default_spoke_id(&identity.public_key_bytes()),
    };
    Ok((invite, identity, spoke_id))
}

struct ReconnectSpec {
    brain_addr: MeshBindAddr,
    #[cfg(any(test, feature = "test-support"))]
    connect_override: Option<SocketAddr>,
    brain_pubkey: [u8; 32],
    identity: PeerIdentity,
    spoke_id: SpokeId,
    initial_backoff: Duration,
    max_backoff: Duration,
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
    state_dir: Option<PathBuf>,
    heartbeat_secs: u64,
) -> Result<()> {
    let dir = crate::resolve_state_dir(state_dir);
    let (invite, identity, spoke_id) = prepare_spoke_join(uri, spoke_id, &dir)?;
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
        initial_backoff: DEFAULT_INITIAL_BACKOFF,
        max_backoff: DEFAULT_MAX_BACKOFF,
    };
    persist_enrollment(&dir, &spec)?;
    println!(
        "paired spoke id={} brain={}",
        client.spoke_id().as_str(),
        invite.brain_addr.socket_addr()
    );
    run_connected_spoke_loop(Some(client), spec, heartbeat_secs, crate::shutdown_signal()).await
}

pub async fn run_spoke_connect(state_dir: Option<PathBuf>, heartbeat_secs: u64) -> Result<()> {
    let dir = crate::resolve_state_dir(state_dir);
    let enrollment = load_enrollment(&dir)?;
    let (brain_addr, brain_pubkey, spoke_id) = enrollment.parse_parts()?;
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
        initial_backoff: DEFAULT_INITIAL_BACKOFF,
        max_backoff: DEFAULT_MAX_BACKOFF,
    };
    run_connected_spoke_loop(None, spec, heartbeat_secs, crate::shutdown_signal()).await
}

#[cfg(any(test, feature = "test-support"))]
pub struct TestReconnectOptions {
    pub connect_override: SocketAddr,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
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
    let (invite, identity, spoke_id) = prepare_spoke_join(uri, spoke_id, &state_dir)?;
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
        initial_backoff: options.initial_backoff,
        max_backoff: options.max_backoff,
    };
    persist_enrollment(&state_dir, &spec)?;
    println!(
        "paired spoke id={} brain={}",
        client.spoke_id().as_str(),
        invite.brain_addr.socket_addr()
    );
    run_connected_spoke_loop(Some(client), spec, heartbeat_secs, shutdown).await
}

fn persist_enrollment(state_dir: &Path, spec: &ReconnectSpec) -> Result<()> {
    let enrollment =
        BrainEnrollment::from_parts(spec.brain_addr, &spec.brain_pubkey, &spec.spoke_id);
    save_enrollment(state_dir, &enrollment)
}

enum ConnectionExit {
    Shutdown,
    Disconnected(String),
}

async fn drive_single_connection<F>(
    mut client: MeshClient,
    kill_switch: &KillSwitchLatch,
    started: Instant,
    heartbeat_secs: u64,
    shutdown: &mut std::pin::Pin<&mut F>,
) -> ConnectionExit
where
    F: Future<Output = ()>,
{
    let mut ticker = tokio::time::interval(Duration::from_secs(heartbeat_secs.max(1)));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    enum SpokeLoopEvent {
        Shutdown,
        HeartbeatTick,
        Frame(Result<MeshClientFrame, MeshError>),
    }

    loop {
        let ev = tokio::select! {
            _ = &mut *shutdown => SpokeLoopEvent::Shutdown,
            _ = ticker.tick() => SpokeLoopEvent::HeartbeatTick,
            frame = client.recv_frame() => SpokeLoopEvent::Frame(frame),
        };
        match ev {
            SpokeLoopEvent::Shutdown => return ConnectionExit::Shutdown,
            SpokeLoopEvent::HeartbeatTick => {
                let uptime_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                let assigned_spoke_id = client.spoke_id().clone();
                if let Err(err) = client
                    .send_heartbeat(assigned_spoke_id, uptime_ms, kill_switch.is_halted())
                    .await
                {
                    return ConnectionExit::Disconnected(format!("send heartbeat failed: {err}"));
                }
            }
            SpokeLoopEvent::Frame(Ok(MeshClientFrame::HaltImmediate { source, epoch })) => {
                let (state, _) = kill_switch.trip_with_epoch(source, epoch);
                eprintln!(
                    "HALT received source={source:?} epoch={} halted={}",
                    state.epoch, state.halted
                );
            }
            SpokeLoopEvent::Frame(Ok(MeshClientFrame::Error { message })) => {
                eprintln!("brain mesh error: {message}");
            }
            SpokeLoopEvent::Frame(Ok(_)) => {}
            SpokeLoopEvent::Frame(Err(err)) => {
                return ConnectionExit::Disconnected(err.to_string());
            }
        }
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

        match drive_single_connection(client, &kill_switch, started, heartbeat_secs, &mut shutdown)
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
    fn brain_enrollment_round_trips() {
        let brain_addr = MeshBindAddr::parse("100.96.0.2:7421").expect("valid mesh addr");
        let brain_pubkey = [0xab; 32];
        let spoke_id = SpokeId::parse("pi-node").expect("valid spoke id");
        let enrollment = BrainEnrollment::from_parts(brain_addr, &brain_pubkey, &spoke_id);
        let json = serde_json::to_string(&enrollment).expect("serialize");
        let parsed: BrainEnrollment = serde_json::from_str(&json).expect("deserialize");
        let (addr, pk, id) = parsed.parse_parts().expect("parse parts");
        assert_eq!(addr, brain_addr);
        assert_eq!(pk, brain_pubkey);
        assert_eq!(id, spoke_id);
    }
}
