use crate::secrecy::{OpSecretRef, SecretError};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use thiserror::Error;
use ts_rs::TS;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum FleetError {
    #[error("invalid spoke id {0:?}")]
    InvalidSpokeId(String),
    #[error("invalid repo id {0:?}")]
    InvalidRepoId(String),
    #[error("invalid serial port path {0:?}")]
    InvalidSerialPortPath(String),
    #[error("invalid ip address {0:?}")]
    InvalidIpAddress(String),
    #[error("ip {0} is outside cloudflare one mesh 100.96.0.0/12")]
    OutsideCloudflareMesh(Ipv4Addr),
    #[error("invalid mesh socket address {0:?}")]
    InvalidMeshSocketAddr(String),
    #[error("invalid pair invite uri {0:?}")]
    InvalidPairInviteUri(String),
    #[error("invalid manifest: {0}")]
    InvalidManifest(String),
    #[error("plaintext secret rejected in manifest key {0:?}")]
    PlaintextSecretInManifest(String),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SpokeId(String);

impl SpokeId {
    pub fn parse(raw: &str) -> Result<Self, FleetError> {
        let valid = !raw.is_empty()
            && raw.len() <= 63
            && !raw.starts_with('-')
            && !raw.ends_with('-')
            && raw
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if valid {
            Ok(Self(raw.to_string()))
        } else {
            Err(FleetError::InvalidSpokeId(raw.to_string()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Serialize for SpokeId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SpokeId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        SpokeId::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl TS for SpokeId {
    type WithoutGenerics = Self;
    fn name() -> String {
        "string".to_string()
    }
    fn inline() -> String {
        "string".to_string()
    }
    fn inline_flattened() -> String {
        "string".to_string()
    }
    fn decl() -> String {
        String::new()
    }
    fn decl_concrete() -> String {
        String::new()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RepoId(String);

impl RepoId {
    pub fn parse(raw: &str) -> Result<Self, FleetError> {
        let valid = !raw.is_empty()
            && raw.len() <= 63
            && raw
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
        if valid {
            Ok(Self(raw.to_string()))
        } else {
            Err(FleetError::InvalidRepoId(raw.to_string()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for RepoId {
    type Error = FleetError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<RepoId> for String {
    fn from(value: RepoId) -> Self {
        value.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SerialPortPath(String);

impl SerialPortPath {
    pub fn parse(raw: &str) -> Result<Self, FleetError> {
        let is_unix = (raw.starts_with("/dev/cu.") || raw.starts_with("/dev/tty"))
            && raw.len() > "/dev/tty".len()
            && !raw.contains("..");
        let is_windows = raw
            .strip_prefix("COM")
            .map(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
            .unwrap_or(false);
        if is_unix || is_windows {
            Ok(Self(raw.to_string()))
        } else {
            Err(FleetError::InvalidSerialPortPath(raw.to_string()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SerialPortPath {
    type Error = FleetError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<SerialPortPath> for String {
    fn from(value: SerialPortPath) -> Self {
        value.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct MeshIpAddr(Ipv4Addr);

impl MeshIpAddr {
    pub const CIDR_NETWORK: u32 = 0x6460_0000;
    pub const CIDR_MASK: u32 = 0xFFF0_0000;

    pub fn try_new(ip: Ipv4Addr) -> Result<Self, FleetError> {
        if (u32::from(ip) & Self::CIDR_MASK) == Self::CIDR_NETWORK {
            Ok(Self(ip))
        } else {
            Err(FleetError::OutsideCloudflareMesh(ip))
        }
    }

    pub fn parse(raw: &str) -> Result<Self, FleetError> {
        let ip: Ipv4Addr = raw
            .parse()
            .map_err(|_| FleetError::InvalidIpAddress(raw.to_string()))?;
        Self::try_new(ip)
    }

    pub const fn ipv4(self) -> Ipv4Addr {
        self.0
    }
}

impl TryFrom<String> for MeshIpAddr {
    type Error = FleetError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        MeshIpAddr::parse(&value)
    }
}

impl From<MeshIpAddr> for String {
    fn from(value: MeshIpAddr) -> Self {
        value.0.to_string()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MeshBindAddr(SocketAddrV4);

impl MeshBindAddr {
    pub fn new(ip: MeshIpAddr, port: u16) -> Self {
        Self(SocketAddrV4::new(ip.ipv4(), port))
    }

    pub fn parse(raw: &str) -> Result<Self, FleetError> {
        let addr: SocketAddrV4 = raw
            .parse()
            .map_err(|_| FleetError::InvalidMeshSocketAddr(raw.to_string()))?;
        Self::from_socket(addr)
    }

    pub fn from_socket(addr: SocketAddrV4) -> Result<Self, FleetError> {
        let ip = MeshIpAddr::try_new(*addr.ip())?;
        Ok(Self::new(ip, addr.port()))
    }

    pub fn socket_addr(self) -> SocketAddr {
        SocketAddr::V4(self.0)
    }

    pub fn ip(self) -> MeshIpAddr {
        MeshIpAddr(*self.0.ip())
    }

    pub fn port(self) -> u16 {
        self.0.port()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PairTokenId(String);

impl PairTokenId {
    pub fn parse(raw: &str) -> Result<Self, FleetError> {
        if raw.is_empty() || raw.len() > 128 || raw.chars().any(char::is_whitespace) {
            return Err(FleetError::InvalidPairInviteUri(raw.to_string()));
        }
        Ok(Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for PairTokenId {
    type Error = FleetError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<PairTokenId> for String {
    fn from(value: PairTokenId) -> Self {
        value.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairInviteUri {
    pub token_id: PairTokenId,
    pub brain_addr: MeshBindAddr,
    pub expires_at_ms: u64,
    pub tier: DeviceTier,
    pub brain_pubkey: [u8; 32],
}

impl PairInviteUri {
    pub fn format(&self) -> String {
        let tier = match self.tier {
            DeviceTier::TierACompute => "tier-a",
            DeviceTier::TierBEdgeSbc => "tier-b",
            DeviceTier::TierCMicrocontroller => "tier-c",
        };
        format!(
            "evaristo://pair?token={}&brain={}:{}&exp={}&tier={}&pk={}",
            self.token_id.as_str(),
            self.brain_addr.ip().ipv4(),
            self.brain_addr.port(),
            self.expires_at_ms,
            tier,
            encode_pubkey_hex(&self.brain_pubkey)
        )
    }

    pub fn parse(uri: &str) -> Result<Self, FleetError> {
        let query = uri
            .strip_prefix("evaristo://pair?")
            .ok_or_else(|| FleetError::InvalidPairInviteUri(uri.to_string()))?;
        let mut token = None;
        let mut brain = None;
        let mut exp = None;
        let mut tier = None;
        let mut brain_pubkey = None;

        for pair in query.split('&') {
            let (k, v) = pair
                .split_once('=')
                .ok_or_else(|| FleetError::InvalidPairInviteUri(uri.to_string()))?;
            match k {
                "token" => token = Some(PairTokenId::parse(v)?),
                "brain" => brain = Some(MeshBindAddr::parse(v)?),
                "exp" => {
                    exp = Some(
                        v.parse::<u64>()
                            .map_err(|_| FleetError::InvalidPairInviteUri(uri.to_string()))?,
                    )
                }
                "tier" => {
                    tier = Some(match v {
                        "tier-a" => DeviceTier::TierACompute,
                        "tier-b" => DeviceTier::TierBEdgeSbc,
                        "tier-c" => DeviceTier::TierCMicrocontroller,
                        _ => return Err(FleetError::InvalidPairInviteUri(uri.to_string())),
                    })
                }
                "pk" => {
                    brain_pubkey = Some(
                        decode_pubkey_hex(v)
                            .map_err(|()| FleetError::InvalidPairInviteUri(uri.to_string()))?,
                    )
                }
                _ => {}
            }
        }

        Ok(Self {
            token_id: token.ok_or_else(|| FleetError::InvalidPairInviteUri(uri.to_string()))?,
            brain_addr: brain.ok_or_else(|| FleetError::InvalidPairInviteUri(uri.to_string()))?,
            expires_at_ms: exp.ok_or_else(|| FleetError::InvalidPairInviteUri(uri.to_string()))?,
            tier: tier.unwrap_or(DeviceTier::TierACompute),
            brain_pubkey: brain_pubkey
                .ok_or_else(|| FleetError::InvalidPairInviteUri(uri.to_string()))?,
        })
    }
}

fn encode_pubkey_hex(bytes: &[u8; 32]) -> String {
    const HEX: [char; 16] = [
        '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f',
    ];
    let mut out = String::with_capacity(64);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize]);
        out.push(HEX[(byte & 0x0f) as usize]);
    }
    out
}

fn decode_pubkey_hex(raw: &str) -> Result<[u8; 32], ()> {
    if raw.len() != 64 {
        return Err(());
    }
    let bytes = raw.as_bytes();
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = match bytes[i * 2] {
            b'0'..=b'9' => bytes[i * 2] - b'0',
            b'a'..=b'f' => bytes[i * 2] - b'a' + 10,
            b'A'..=b'F' => bytes[i * 2] - b'A' + 10,
            _ => return Err(()),
        };
        let lo = match bytes[i * 2 + 1] {
            b'0'..=b'9' => bytes[i * 2 + 1] - b'0',
            b'a'..=b'f' => bytes[i * 2 + 1] - b'a' + 10,
            b'A'..=b'F' => bytes[i * 2 + 1] - b'A' + 10,
            _ => return Err(()),
        };
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum HaltSource {
    LocalHotkey = 1,
    UiButton = 2,
    VoiceCommand = 3,
    BrainBroadcast = 4,
    PanicGuard = 5,
}

impl HaltSource {
    fn from_tag(tag: u64) -> Option<Self> {
        match tag {
            1 => Some(Self::LocalHotkey),
            2 => Some(Self::UiButton),
            3 => Some(Self::VoiceCommand),
            4 => Some(Self::BrainBroadcast),
            5 => Some(Self::PanicGuard),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct KillSwitchState {
    pub halted: bool,
    #[ts(type = "number")]
    pub epoch: u64,
    pub source: Option<HaltSource>,
}

#[derive(Clone, Debug)]
pub struct KillSwitchLatch {
    word: Arc<AtomicU64>,
}

impl Default for KillSwitchLatch {
    fn default() -> Self {
        Self::new()
    }
}

impl KillSwitchLatch {
    const HALTED_BIT: u64 = 1 << 63;
    const SOURCE_SHIFT: u32 = 60;
    const SOURCE_MASK: u64 = 0b111 << Self::SOURCE_SHIFT;
    const EPOCH_MASK: u64 = (1u64 << Self::SOURCE_SHIFT) - 1;

    pub fn new() -> Self {
        Self {
            word: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn trip(&self, source: HaltSource) -> KillSwitchState {
        let mut next_word = 0u64;
        let _ = self
            .word
            .try_update(Ordering::AcqRel, Ordering::Acquire, |prev| {
                let epoch = (prev & Self::EPOCH_MASK)
                    .saturating_add(1)
                    .min(Self::EPOCH_MASK);
                let tag = (source as u64) << Self::SOURCE_SHIFT;
                next_word = Self::HALTED_BIT | tag | epoch;
                Some(next_word)
            });
        Self::decode(next_word)
    }

    pub fn trip_with_epoch(
        &self,
        source: HaltSource,
        incoming_epoch: u64,
    ) -> (KillSwitchState, bool) {
        if incoming_epoch == 0 || incoming_epoch >= Self::EPOCH_MASK {
            return (self.snapshot(), false);
        }
        let mut next_word = 0u64;
        let mut transitioned = false;
        let _ = self
            .word
            .try_update(Ordering::AcqRel, Ordering::Acquire, |prev| {
                let prev_epoch = prev & Self::EPOCH_MASK;
                if incoming_epoch <= prev_epoch {
                    next_word = prev;
                    transitioned = false;
                    return None;
                }
                let tag = (source as u64) << Self::SOURCE_SHIFT;
                next_word = Self::HALTED_BIT | tag | incoming_epoch;
                transitioned = true;
                Some(next_word)
            });
        (Self::decode(next_word), transitioned)
    }

    pub fn reset(&self) -> KillSwitchState {
        let mut next_word = 0u64;
        let _ = self
            .word
            .try_update(Ordering::AcqRel, Ordering::Acquire, |prev| {
                let epoch = (prev & Self::EPOCH_MASK)
                    .saturating_add(1)
                    .min(Self::EPOCH_MASK);
                next_word = epoch;
                Some(next_word)
            });
        Self::decode(next_word)
    }

    #[inline]
    pub fn is_halted(&self) -> bool {
        (self.word.load(Ordering::Acquire) & Self::HALTED_BIT) != 0
    }

    pub fn snapshot(&self) -> KillSwitchState {
        Self::decode(self.word.load(Ordering::Acquire))
    }

    fn decode(word: u64) -> KillSwitchState {
        let halted = (word & Self::HALTED_BIT) != 0;
        let source = if halted {
            HaltSource::from_tag((word & Self::SOURCE_MASK) >> Self::SOURCE_SHIFT)
        } else {
            None
        };
        let epoch = word & Self::EPOCH_MASK;
        KillSwitchState {
            halted,
            epoch,
            source,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DeviceTier {
    TierACompute,
    TierBEdgeSbc,
    TierCMicrocontroller,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DeviceClass {
    MacStudioOrBook,
    LinuxOmarchy,
    WindowsPc,
    RaspberryPi,
    Microcontroller,
    Server,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DeviceOs {
    Darwin,
    Win32,
    Linux,
    BareMetal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RoutePreference {
    LocalFirst,
    CloudflareOneFirst,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum RoutePolicy {
    Automatic { prefer: RoutePreference },
    CloudflareOneOnly,
    LocalOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteProbeState {
    pub mesh_addr: Option<MeshBindAddr>,
    pub mesh_rtt_ms: Option<u16>,
    pub local_host: Option<String>,
    pub local_rtt_ms: Option<u16>,
    pub bridge_spoke: Option<SpokeId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedRoute {
    CloudflareOne { addr: MeshBindAddr, rtt_ms: Option<u16> },
    LocalMdns { host: String, rtt_ms: Option<u16> },
    BridgeSerial { bridge_spoke: SpokeId },
    Offline,
}

pub fn resolve_route(
    tier: DeviceTier,
    policy: RoutePolicy,
    probes: &RouteProbeState,
) -> ResolvedRoute {
    if tier == DeviceTier::TierCMicrocontroller {
        return match &probes.bridge_spoke {
            Some(bridge) => ResolvedRoute::BridgeSerial {
                bridge_spoke: bridge.clone(),
            },
            None => ResolvedRoute::Offline,
        };
    }

    let mesh = probes.mesh_addr.map(|addr| ResolvedRoute::CloudflareOne {
        addr,
        rtt_ms: probes.mesh_rtt_ms,
    });
    let local = probes.local_host.as_ref().map(|host| ResolvedRoute::LocalMdns {
        host: host.clone(),
        rtt_ms: probes.local_rtt_ms,
    });

    match policy {
        RoutePolicy::CloudflareOneOnly => mesh.unwrap_or(ResolvedRoute::Offline),
        RoutePolicy::LocalOnly => local.unwrap_or(ResolvedRoute::Offline),
        RoutePolicy::Automatic {
            prefer: RoutePreference::LocalFirst,
        } => local.or(mesh).unwrap_or(ResolvedRoute::Offline),
        RoutePolicy::Automatic {
            prefer: RoutePreference::CloudflareOneFirst,
        } => mesh.or(local).unwrap_or(ResolvedRoute::Offline),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DualBootPair {
    pub first: SpokeId,
    pub second: SpokeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopologyNode {
    pub id: SpokeId,
    pub display_name: String,
    pub ordinal: Option<u8>,
    pub aliases: Vec<String>,
    pub dual_boot_pair: Option<SpokeId>,
    pub online: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FleetRoster {
    pub generation: u64,
    pub nodes: Vec<TopologyNode>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubSpec {
    pub host_spoke_id: SpokeId,
    pub host: MeshIpAddr,
    pub user: String,
    pub bare_root: String,
    pub port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComputeSpec {
    pub spoke_id: SpokeId,
    pub host: MeshIpAddr,
    pub user: String,
    pub port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestSpoke {
    pub id: SpokeId,
    pub os: DeviceOs,
    pub dual_boot_pair: Option<SpokeId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoSpec {
    pub id: RepoId,
    pub bare_name: String,
    pub shared_branches: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeskflowScreen {
    pub name: String,
    pub spokes: Vec<SpokeId>,
    pub hotkey: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeskflowSpec {
    pub server_spoke_id: SpokeId,
    pub server_host: String,
    pub port: u16,
    pub screens: Vec<DeskflowScreen>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutarkyManifest {
    pub sync_interval_sec: u32,
    pub hub: HubSpec,
    pub compute: Option<ComputeSpec>,
    pub spokes: BTreeMap<SpokeId, ManifestSpoke>,
    pub repos: BTreeMap<RepoId, RepoSpec>,
    pub deskflow: Option<DeskflowSpec>,
    pub secrets: BTreeMap<String, OpSecretRef>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawManifestV1 {
    schema_version: u32,
    mesh_provider: String,
    sync_interval_sec: u32,
    hub: RawHub,
    compute: Option<RawCompute>,
    spokes: BTreeMap<String, RawSpoke>,
    repos: BTreeMap<String, RawRepo>,
    deskflow: Option<RawDeskflow>,
    #[serde(default)]
    secrets: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawHub {
    host_spoke_id: String,
    host: String,
    user: String,
    bare_root: String,
    transport: RawHubTransport,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawHubTransport {
    port: u16,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCompute {
    spoke_id: String,
    host: String,
    user: String,
    port: u16,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSpoke {
    id: String,
    os: String,
    dual_boot_pair: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRepo {
    id: String,
    bare_name: String,
    shared_branches: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDeskflow {
    server_spoke_id: String,
    server_host: String,
    port: u16,
    screens: Vec<RawDeskflowScreen>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDeskflowScreen {
    name: String,
    spokes: Vec<String>,
    hotkey: String,
}

impl AutarkyManifest {
    pub fn parse_json(raw_json: &str) -> Result<Self, FleetError> {
        let raw: RawManifestV1 = serde_json::from_str(raw_json)
            .map_err(|e| FleetError::InvalidManifest(e.to_string()))?;

        if raw.schema_version != 1 {
            return Err(FleetError::InvalidManifest(format!(
                "unsupported schemaVersion {}",
                raw.schema_version
            )));
        }
        if raw.mesh_provider != "cloudflare-one" {
            return Err(FleetError::InvalidManifest(format!(
                "unsupported meshProvider {:?}",
                raw.mesh_provider
            )));
        }

        let mut spokes = BTreeMap::new();
        for (key, value) in raw.spokes {
            if key != value.id {
                return Err(FleetError::InvalidManifest(format!(
                    "spoke key {key:?} mismatches id {:?}",
                    value.id
                )));
            }
            let id = SpokeId::parse(&value.id)?;
            let os = match value.os.as_str() {
                "darwin" => DeviceOs::Darwin,
                "win32" => DeviceOs::Win32,
                "linux" => DeviceOs::Linux,
                "bare-metal" => DeviceOs::BareMetal,
                other => {
                    return Err(FleetError::InvalidManifest(format!(
                        "unknown os {other:?} for spoke {}",
                        value.id
                    )))
                }
            };
            let dual_boot_pair = value
                .dual_boot_pair
                .as_deref()
                .map(SpokeId::parse)
                .transpose()?;
            spokes.insert(
                id.clone(),
                ManifestSpoke {
                    id,
                    os,
                    dual_boot_pair,
                },
            );
        }

        for (id, spoke) in &spokes {
            if let Some(pair_id) = &spoke.dual_boot_pair {
                if pair_id == id {
                    return Err(FleetError::InvalidManifest(format!(
                        "spoke {} cannot dualBootPair with itself",
                        id.as_str()
                    )));
                }
                let partner = spokes.get(pair_id).ok_or_else(|| {
                    FleetError::InvalidManifest(format!(
                        "spoke {} dualBootPair {:?} missing from spokes",
                        id.as_str(),
                        pair_id.as_str()
                    ))
                })?;
                if partner.dual_boot_pair.as_ref() != Some(id) {
                    return Err(FleetError::InvalidManifest(format!(
                        "asymmetric dualBootPair between {} and {}",
                        id.as_str(),
                        pair_id.as_str()
                    )));
                }
            }
        }

        let hub_spoke_id = SpokeId::parse(&raw.hub.host_spoke_id)?;
        if !spokes.contains_key(&hub_spoke_id) {
            return Err(FleetError::InvalidManifest(format!(
                "hub.hostSpokeId {:?} missing from spokes",
                hub_spoke_id.as_str()
            )));
        }
        let hub_ip: IpAddr = raw
            .hub
            .host
            .parse()
            .map_err(|_| FleetError::InvalidIpAddress(raw.hub.host.clone()))?;
        let IpAddr::V4(hub_v4) = hub_ip else {
            return Err(FleetError::InvalidIpAddress(raw.hub.host));
        };
        let hub = HubSpec {
            host_spoke_id: hub_spoke_id,
            host: MeshIpAddr::try_new(hub_v4)?,
            user: raw.hub.user,
            bare_root: raw.hub.bare_root,
            port: raw.hub.transport.port,
        };

        let compute = match raw.compute {
            Some(c) => {
                let spoke_id = SpokeId::parse(&c.spoke_id)?;
                if !spokes.contains_key(&spoke_id) {
                    return Err(FleetError::InvalidManifest(format!(
                        "compute.spokeId {:?} missing from spokes",
                        spoke_id.as_str()
                    )));
                }
                let host = MeshIpAddr::parse(&c.host)?;
                Some(ComputeSpec {
                    spoke_id,
                    host,
                    user: c.user,
                    port: c.port,
                })
            }
            None => None,
        };

        let mut repos = BTreeMap::new();
        for (key, value) in raw.repos {
            if key != value.id {
                return Err(FleetError::InvalidManifest(format!(
                    "repo key {key:?} mismatches id {:?}",
                    value.id
                )));
            }
            let id = RepoId::parse(&value.id)?;
            repos.insert(
                id.clone(),
                RepoSpec {
                    id,
                    bare_name: value.bare_name,
                    shared_branches: value.shared_branches,
                },
            );
        }

        let deskflow = match raw.deskflow {
            Some(d) => {
                let server_spoke_id = SpokeId::parse(&d.server_spoke_id)?;
                if !spokes.contains_key(&server_spoke_id) {
                    return Err(FleetError::InvalidManifest(format!(
                        "deskflow.serverSpokeId {:?} missing from spokes",
                        server_spoke_id.as_str()
                    )));
                }
                let mut screens = Vec::with_capacity(d.screens.len());
                for screen in d.screens {
                    let mut screen_spokes = Vec::with_capacity(screen.spokes.len());
                    for s in screen.spokes {
                        let spoke_id = SpokeId::parse(&s)?;
                        if !spokes.contains_key(&spoke_id) {
                            return Err(FleetError::InvalidManifest(format!(
                                "deskflow screen {:?} spoke {:?} missing from spokes",
                                screen.name,
                                spoke_id.as_str()
                            )));
                        }
                        screen_spokes.push(spoke_id);
                    }
                    screens.push(DeskflowScreen {
                        name: screen.name,
                        spokes: screen_spokes,
                        hotkey: screen.hotkey,
                    });
                }
                Some(DeskflowSpec {
                    server_spoke_id,
                    server_host: d.server_host,
                    port: d.port,
                    screens,
                })
            }
            None => None,
        };

        let mut secrets = BTreeMap::new();
        for (name, value) in raw.secrets {
            let parsed = OpSecretRef::parse(&value).map_err(|err| match err {
                SecretError::ReservedVaultRejected { .. } => {
                    FleetError::InvalidManifest(err.to_string())
                }
                _ => FleetError::PlaintextSecretInManifest(name.clone()),
            })?;
            secrets.insert(name, parsed);
        }

        Ok(Self {
            sync_interval_sec: raw.sync_interval_sec,
            hub,
            compute,
            spokes,
            repos,
            deskflow,
            secrets,
        })
    }

    pub fn dual_boot_pairs(&self) -> Vec<DualBootPair> {
        let mut pairs = Vec::new();
        for (id, spoke) in &self.spokes {
            if let Some(pair) = &spoke.dual_boot_pair {
                if id < pair {
                    pairs.push(DualBootPair {
                        first: id.clone(),
                        second: pair.clone(),
                    });
                }
            }
        }
        pairs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mesh_ip_and_bind_accept_only_100_96_0_0_12() {
        assert!(MeshIpAddr::parse("100.96.0.2").is_ok());
        assert!(MeshIpAddr::parse("100.111.255.254").is_ok());
        assert!(MeshIpAddr::parse("100.95.255.255").is_err());
        assert!(MeshIpAddr::parse("100.112.0.1").is_err());
        assert!(MeshIpAddr::parse("0.0.0.0").is_err());
        assert!(MeshIpAddr::parse("127.0.0.1").is_err());
        assert!(MeshIpAddr::parse("192.168.1.10").is_err());
        assert!(MeshBindAddr::parse("100.96.0.2:7421").is_ok());
        assert!(MeshBindAddr::parse("0.0.0.0:7421").is_err());
    }

    #[test]
    fn pair_invite_uri_round_trips() {
        let invite = PairInviteUri {
            token_id: PairTokenId::parse("tok_abc123").expect("token"),
            brain_addr: MeshBindAddr::parse("100.96.0.2:7421").expect("addr"),
            expires_at_ms: 1_900_000_000_000,
            tier: DeviceTier::TierBEdgeSbc,
            brain_pubkey: [0xab; 32],
        };
        let encoded = invite.format();
        assert!(encoded.contains("&pk="));
        let decoded = PairInviteUri::parse(&encoded).expect("decoded");
        assert_eq!(decoded, invite);

        let missing_pk =
            "evaristo://pair?token=tok_abc123&brain=100.96.0.2:7421&exp=1900000000000&tier=tier-b";
        assert!(PairInviteUri::parse(missing_pk).is_err());

        let short_pk = "evaristo://pair?token=tok_abc123&brain=100.96.0.2:7421&exp=1900000000000&tier=tier-b&pk=abcd";
        assert!(PairInviteUri::parse(short_pk).is_err());

        let non_hex_pk = format!(
            "evaristo://pair?token=tok_abc123&brain=100.96.0.2:7421&exp=1900000000000&tier=tier-b&pk={}",
            "z".repeat(64)
        );
        assert!(PairInviteUri::parse(&non_hex_pk).is_err());
    }

    #[test]
    fn kill_switch_latch_packs_state_and_monotonic_epoch() {
        let latch = KillSwitchLatch::new();
        assert!(!latch.is_halted());
        assert_eq!(latch.snapshot().epoch, 0);

        let tripped = latch.trip(HaltSource::LocalHotkey);
        assert!(tripped.halted);
        assert_eq!(tripped.source, Some(HaltSource::LocalHotkey));
        assert_eq!(tripped.epoch, 1);

        let reset = latch.reset();
        assert!(!reset.halted);
        assert_eq!(reset.source, None);
        assert_eq!(reset.epoch, 2);

        let (zero_epoch, zero_moved) = latch.trip_with_epoch(HaltSource::BrainBroadcast, 0);
        assert!(!zero_epoch.halted);
        assert!(!zero_moved);
        assert_eq!(zero_epoch.epoch, 2);

        let (stale_eq, stale_eq_moved) = latch.trip_with_epoch(HaltSource::BrainBroadcast, 2);
        assert!(!stale_eq.halted);
        assert!(!stale_eq_moved);
        assert_eq!(stale_eq.epoch, 2);

        let (high_bit, high_moved) = latch.trip_with_epoch(HaltSource::BrainBroadcast, 1 << 60);
        assert!(!high_bit.halted);
        assert!(!high_moved);

        let (sentinel, sentinel_moved) =
            latch.trip_with_epoch(HaltSource::BrainBroadcast, KillSwitchLatch::EPOCH_MASK);
        assert!(!sentinel.halted);
        assert!(!sentinel_moved);

        let (newer, newer_moved) = latch.trip_with_epoch(HaltSource::BrainBroadcast, 3);
        assert!(newer.halted);
        assert!(newer_moved);
        assert_eq!(newer.source, Some(HaltSource::BrainBroadcast));
        assert_eq!(newer.epoch, 3);

        let (ignored, ignored_moved) = latch.trip_with_epoch(HaltSource::VoiceCommand, 2);
        assert!(ignored.halted);
        assert!(!ignored_moved);
        assert_eq!(ignored.source, Some(HaltSource::BrainBroadcast));
        assert_eq!(ignored.epoch, 3);
    }

    #[test]
    fn resolve_route_respects_policy_and_tier() {
        let both = RouteProbeState {
            mesh_addr: Some(MeshBindAddr::parse("100.96.0.3:7421").expect("mesh")),
            mesh_rtt_ms: Some(12),
            local_host: Some("node2.local".to_string()),
            local_rtt_ms: Some(1),
            bridge_spoke: None,
        };

        assert!(matches!(
            resolve_route(
                DeviceTier::TierACompute,
                RoutePolicy::Automatic {
                    prefer: RoutePreference::LocalFirst
                },
                &both
            ),
            ResolvedRoute::LocalMdns { .. }
        ));
        assert!(matches!(
            resolve_route(
                DeviceTier::TierACompute,
                RoutePolicy::Automatic {
                    prefer: RoutePreference::CloudflareOneFirst
                },
                &both
            ),
            ResolvedRoute::CloudflareOne { .. }
        ));

        let mesh_only = RouteProbeState {
            local_host: None,
            ..both.clone()
        };
        assert!(matches!(
            resolve_route(
                DeviceTier::TierACompute,
                RoutePolicy::Automatic {
                    prefer: RoutePreference::LocalFirst
                },
                &mesh_only
            ),
            ResolvedRoute::CloudflareOne { .. }
        ));
        assert_eq!(
            resolve_route(DeviceTier::TierACompute, RoutePolicy::LocalOnly, &mesh_only),
            ResolvedRoute::Offline
        );

        let mcu = RouteProbeState {
            bridge_spoke: Some(SpokeId::parse("node2-mac").expect("spoke")),
            ..mesh_only
        };
        assert!(matches!(
            resolve_route(
                DeviceTier::TierCMicrocontroller,
                RoutePolicy::CloudflareOneOnly,
                &mcu
            ),
            ResolvedRoute::BridgeSerial { .. }
        ));
    }

    #[test]
    fn parses_vendored_autarky_manifest_fixture() {
        let raw = include_str!("../tests/fixtures/autarky.manifest.json");
        let manifest = AutarkyManifest::parse_json(raw).expect("parse manifest");
        assert_eq!(manifest.hub.host_spoke_id.as_str(), "node2-mac");
        assert_eq!(manifest.hub.host.ipv4(), Ipv4Addr::new(100, 96, 0, 3));
        assert_eq!(manifest.spokes.len(), 5);
        assert_eq!(manifest.repos.len(), 4);
        assert_eq!(manifest.dual_boot_pairs().len(), 1);
    }

    #[test]
    fn serde_validates_repo_serial_and_pair_token_ids() {
        assert!(serde_json::from_str::<SerialPortPath>("\"../../etc/passwd\"").is_err());
        assert!(serde_json::from_str::<SerialPortPath>("\"/dev/cu.usbserial-1410\"").is_ok());
        assert!(serde_json::from_str::<RepoId>("\"UPPER_CASE\"").is_err());
        assert!(serde_json::from_str::<PairTokenId>("\"has space\"").is_err());
    }

    #[test]
    fn manifest_rejects_asymmetric_dual_boot_missing_screen_spoke_reserved_vault_and_plaintext() {
        let asymmetric = r#"{
            "schemaVersion": 1,
            "meshProvider": "cloudflare-one",
            "syncIntervalSec": 60,
            "hub": { "hostSpokeId": "node1-mac", "host": "100.96.0.2", "user": "u", "bareRoot": "/tmp", "transport": { "port": 22 } },
            "spokes": {
                "node1-mac": { "id": "node1-mac", "os": "darwin", "dualBootPair": "node2-mac" },
                "node2-mac": { "id": "node2-mac", "os": "darwin", "dualBootPair": null }
            },
            "repos": {}
        }"#;
        assert!(AutarkyManifest::parse_json(asymmetric).is_err());

        let missing_screen_spoke = r#"{
            "schemaVersion": 1,
            "meshProvider": "cloudflare-one",
            "syncIntervalSec": 60,
            "hub": { "hostSpokeId": "node1-mac", "host": "100.96.0.2", "user": "u", "bareRoot": "/tmp", "transport": { "port": 22 } },
            "spokes": {
                "node1-mac": { "id": "node1-mac", "os": "darwin", "dualBootPair": null }
            },
            "repos": {},
            "deskflow": {
                "serverSpokeId": "node1-mac",
                "serverHost": "node1.local",
                "port": 24800,
                "screens": [{ "name": "ghost", "spokes": ["ghost-node"], "hotkey": "Control+Alt+9" }]
            }
        }"#;
        assert!(matches!(
            AutarkyManifest::parse_json(missing_screen_spoke),
            Err(FleetError::InvalidManifest(_))
        ));

        let reserved_vault = r#"{
            "schemaVersion": 1,
            "meshProvider": "cloudflare-one",
            "syncIntervalSec": 60,
            "hub": { "hostSpokeId": "node1-mac", "host": "100.96.0.2", "user": "u", "bareRoot": "/tmp", "transport": { "port": 22 } },
            "spokes": {
                "node1-mac": { "id": "node1-mac", "os": "darwin", "dualBootPair": null }
            },
            "repos": {},
            "secrets": {
                "api": "op://Personal/api/key"
            }
        }"#;
        assert!(matches!(
            AutarkyManifest::parse_json(reserved_vault),
            Err(FleetError::InvalidManifest(_))
        ));

        let plaintext = r#"{
            "schemaVersion": 1,
            "meshProvider": "cloudflare-one",
            "syncIntervalSec": 60,
            "hub": { "hostSpokeId": "node1-mac", "host": "100.96.0.2", "user": "u", "bareRoot": "/tmp", "transport": { "port": 22 } },
            "spokes": {
                "node1-mac": { "id": "node1-mac", "os": "darwin", "dualBootPair": null }
            },
            "repos": {},
            "secrets": {
                "api": "raw-secret-value"
            }
        }"#;
        assert!(matches!(
            AutarkyManifest::parse_json(plaintext),
            Err(FleetError::PlaintextSecretInManifest(k)) if k == "api"
        ));
    }
}
