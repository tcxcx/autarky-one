use crate::fleet::{
    DeviceClass, DeviceTier, KillSwitchState, RoutePolicy, SpokeId,
};
use crate::secrecy::ScrubbedText;
use crate::voice::TurnId;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreset {
    TokyoNight,
    Catppuccin,
    Everforest,
    Gruvbox,
    MatteBlack,
    Light,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityAction {
    ScreenShare,
    SshTerminal,
    OrcaSessions,
    DeskflowInput,
    AutarkyGitSync,
    GpioSensors,
    ServicesLogs,
    OtaDeploy,
    SerialMonitor,
    PinControls,
    FlashFirmware,
    TelemetryStream,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DiscoverySource {
    CloudflareOneTeam,
    LanMdns,
    UsbSerial,
    BleBeacon,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Running,
    Idle,
    NeedsAttention,
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCardView {
    pub id: SpokeId,
    pub name: String,
    pub class: DeviceClass,
    pub tier: DeviceTier,
    pub online: bool,
    pub mesh_ip: Option<String>,
    pub local_host: Option<String>,
    pub active_transport: String,
    pub route_policy: RoutePolicy,
    pub latency_ms: Option<u16>,
    pub active_orca_sessions: u16,
    pub evaristo_active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SecretBindingHealthView {
    pub ref_uri: String,
    pub healthy: bool,
    pub rate_limit_remaining: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SecretPlaneStatus {
    pub backend: String,
    pub vault_name: String,
    pub ssh_agent_detected: bool,
    pub rate_limit_remaining: Option<u32>,
    pub bindings: Vec<SecretBindingHealthView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DeviceDetailView {
    pub card: DeviceCardView,
    pub os_summary: String,
    pub chip_summary: Option<String>,
    pub load_pct: Option<u8>,
    pub battery_pct: Option<u8>,
    pub capabilities: Vec<CapabilityAction>,
    pub secret_health: Vec<SecretBindingHealthView>,
    pub dual_boot_pair: Option<SpokeId>,
    pub security_footer: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct NearbyCandidateView {
    pub candidate_id: String,
    pub source: DiscoverySource,
    pub suggested_name: String,
    pub class: DeviceClass,
    pub endpoint_hint: String,
    pub bridge_spoke: Option<SpokeId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummaryView {
    pub session_id: String,
    pub provider: String,
    pub spoke_id: SpokeId,
    pub title: ScrubbedText,
    pub status: SessionStatus,
    pub worktree: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct TurnSummary {
    pub turn_id: TurnId,
    pub transcript: ScrubbedText,
    pub outcome_label: String,
    pub latency_ms: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum UiCommand {
    SetRoute {
        spoke_id: SpokeId,
        route: RoutePolicy,
    },
    StartPair {
        class: DeviceClass,
    },
    PairNearby {
        candidate_id: String,
        name: String,
    },
    ToggleMic,
    TriggerKillSwitch,
    ResetKillSwitch,
    SetTheme {
        theme: ThemePreset,
    },
    BroadcastCommand {
        text: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum UiEvent {
    LibraryUpdated {
        devices: Vec<DeviceCardView>,
    },
    NearbyUpdated {
        candidates: Vec<NearbyCandidateView>,
    },
    SessionsUpdated {
        sessions: Vec<SessionSummaryView>,
    },
    KillSwitchChanged {
        state: KillSwitchState,
    },
    SecretPlaneUpdated {
        secret_plane: SecretPlaneStatus,
    },
    VoiceStateChanged {
        listening: bool,
        speaking: bool,
    },
    PairInviteIssued {
        uri: String,
        shell_command: String,
    },
    ThemeChanged {
        theme: ThemePreset,
    },
    TurnRecorded {
        turn: TurnSummary,
    },
    Error {
        message: ScrubbedText,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct UiSnapshot {
    #[ts(type = "number")]
    pub version: u64,
    pub theme: ThemePreset,
    pub kill_switch: KillSwitchState,
    pub secret_plane: SecretPlaneStatus,
    pub library: Vec<DeviceCardView>,
    pub nearby: Vec<NearbyCandidateView>,
    pub sessions: Vec<SessionSummaryView>,
    pub recent_turns: Vec<TurnSummary>,
    pub security_badge: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::{HaltSource, RoutePreference};
    use crate::voice::SpokenLang;
    use std::path::Path;

    #[test]
    fn export_bindings() {
        let out_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../apps/autarky-central/src/generated");
        std::fs::create_dir_all(&out_dir).expect("create generated dir");

        ScrubbedText::export_all_to(&out_dir).expect("ScrubbedText");
        HaltSource::export_all_to(&out_dir).expect("HaltSource");
        KillSwitchState::export_all_to(&out_dir).expect("KillSwitchState");
        DeviceTier::export_all_to(&out_dir).expect("DeviceTier");
        DeviceClass::export_all_to(&out_dir).expect("DeviceClass");
        crate::fleet::DeviceOs::export_all_to(&out_dir).expect("DeviceOs");
        RoutePreference::export_all_to(&out_dir).expect("RoutePreference");
        RoutePolicy::export_all_to(&out_dir).expect("RoutePolicy");
        SpokenLang::export_all_to(&out_dir).expect("SpokenLang");
        TurnId::export_all_to(&out_dir).expect("TurnId");
        ThemePreset::export_all_to(&out_dir).expect("ThemePreset");
        CapabilityAction::export_all_to(&out_dir).expect("CapabilityAction");
        DiscoverySource::export_all_to(&out_dir).expect("DiscoverySource");
        SessionStatus::export_all_to(&out_dir).expect("SessionStatus");
        DeviceCardView::export_all_to(&out_dir).expect("DeviceCardView");
        DeviceDetailView::export_all_to(&out_dir).expect("DeviceDetailView");
        NearbyCandidateView::export_all_to(&out_dir).expect("NearbyCandidateView");
        SessionSummaryView::export_all_to(&out_dir).expect("SessionSummaryView");
        SecretBindingHealthView::export_all_to(&out_dir).expect("SecretBindingHealthView");
        SecretPlaneStatus::export_all_to(&out_dir).expect("SecretPlaneStatus");
        TurnSummary::export_all_to(&out_dir).expect("TurnSummary");
        UiCommand::export_all_to(&out_dir).expect("UiCommand");
        UiEvent::export_all_to(&out_dir).expect("UiEvent");
        UiSnapshot::export_all_to(&out_dir).expect("UiSnapshot");

        let exports = [
            "CapabilityAction",
            "DeviceCardView",
            "DeviceClass",
            "DeviceDetailView",
            "DeviceOs",
            "DeviceTier",
            "DiscoverySource",
            "HaltSource",
            "KillSwitchState",
            "NearbyCandidateView",
            "RoutePolicy",
            "RoutePreference",
            "ScrubbedText",
            "SecretBindingHealthView",
            "SecretPlaneStatus",
            "SessionStatus",
            "SessionSummaryView",
            "SpokenLang",
            "ThemePreset",
            "TurnId",
            "TurnSummary",
            "UiCommand",
            "UiEvent",
            "UiSnapshot",
        ];

        let mut barrel = String::new();
        for name in exports {
            barrel.push_str(&format!("export type {{ {name} }} from './{name}';\n"));
        }
        std::fs::write(out_dir.join("index.ts"), barrel).expect("write index.ts");
    }

    #[test]
    fn ui_event_serializes_theme_changed_and_turn_recorded() {
        let theme_ev = UiEvent::ThemeChanged {
            theme: ThemePreset::Everforest,
        };
        let theme_json = serde_json::to_value(&theme_ev).expect("serialize ThemeChanged");
        assert_eq!(theme_json["type"], "theme_changed");
        assert_eq!(theme_json["theme"], "everforest");

        let turn_ev = UiEvent::TurnRecorded {
            turn: TurnSummary {
                turn_id: TurnId(42),
                transcript: ScrubbedText::from_static("status on node 2"),
                outcome_label: "status_summary".to_string(),
                latency_ms: 17,
            },
        };
        let turn_json = serde_json::to_value(&turn_ev).expect("serialize TurnRecorded");
        assert_eq!(turn_json["type"], "turn_recorded");
        assert_eq!(turn_json["turn"]["turnId"], 42);
        assert_eq!(turn_json["turn"]["transcript"], "status on node 2");
        assert_eq!(turn_json["turn"]["outcomeLabel"], "status_summary");
        assert_eq!(turn_json["turn"]["latencyMs"], 17);
    }

    #[test]
    fn ui_event_serializes_secret_plane_updated() {
        let ev = UiEvent::SecretPlaneUpdated {
            secret_plane: SecretPlaneStatus {
                backend: "op-cli".to_string(),
                vault_name: "Autarky".to_string(),
                ssh_agent_detected: true,
                rate_limit_remaining: Some(90),
                bindings: vec![SecretBindingHealthView {
                    ref_uri: "op://Autarky/test/token".to_string(),
                    healthy: true,
                    rate_limit_remaining: Some(90),
                }],
            },
        };
        let json = serde_json::to_value(&ev).expect("serialize SecretPlaneUpdated");
        assert_eq!(json["type"], "secret_plane_updated");
        assert_eq!(json["secretPlane"]["backend"], "op-cli");
        assert_eq!(json["secretPlane"]["vaultName"], "Autarky");
        assert_eq!(json["secretPlane"]["sshAgentDetected"], true);
        assert_eq!(json["secretPlane"]["rateLimitRemaining"], 90);
        assert_eq!(
            json["secretPlane"]["bindings"][0]["refUri"],
            "op://Autarky/test/token"
        );
        assert_eq!(json["secretPlane"]["bindings"][0]["healthy"], true);
    }
}
