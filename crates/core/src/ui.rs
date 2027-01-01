use crate::decisions::{DecisionSource, FleetIntent};
use crate::desktop::{
    ConsentDecision, DesktopTarget, DisplayDescriptor, DisplayId, PermissionPosture, SessionBootId,
};
use crate::fleet::{
    DeviceClass, DeviceTier, FleetId, KillSwitchState, RoutePolicy, SpokeId,
};
use crate::screen::{McuPortView, ScreenWatcherStatus};
use crate::secrecy::ScrubbedText;
use crate::tasks::{BatchId, NodeEvaristoSummary, NodeTaskView, TaskId};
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

#[derive(Clone, Debug, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCardView {
    pub id: SpokeId,
    pub name: String,
    pub ordinal: Option<u8>,
    pub aliases: Vec<String>,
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
    pub evaristo: NodeEvaristoSummary,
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

#[derive(Clone, Debug, PartialEq, Serialize, TS)]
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
    pub recent_tasks: Vec<NodeTaskView>,
    pub security_footer: String,
    pub session_boot_id: Option<SessionBootId>,
    pub displays: Vec<DisplayDescriptor>,
    pub permissions: PermissionPosture,
    pub can_capture_screen: bool,
    pub can_inject_input: bool,
    pub can_render_overlay: bool,
    pub keyboard_layout: Option<String>,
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
        #[serde(default)]
        target_spoke: Option<SpokeId>,
    },
    DispatchNodeTask {
        #[serde(default)]
        spoke_id: Option<SpokeId>,
        intent: FleetIntent,
        #[serde(default)]
        instruction: Option<String>,
    },
    CancelNodeTask {
        spoke_id: SpokeId,
        task_id: TaskId,
    },
    StartDesktopTask {
        target: DesktopTarget,
        instruction: String,
    },
    PauseNodeTask {
        spoke_id: SpokeId,
        task_id: TaskId,
    },
    ResumeNodeTask {
        spoke_id: SpokeId,
        task_id: TaskId,
    },
    SteerNodeTask {
        spoke_id: SpokeId,
        task_id: TaskId,
        correction: String,
    },
    ResolveConsent {
        spoke_id: SpokeId,
        task_id: TaskId,
        #[ts(type = "number")]
        consent_id: u64,
        decision: ConsentDecision,
    },
    ClearOverlays {
        spoke_id: SpokeId,
        #[serde(default)]
        display_id: Option<DisplayId>,
    },
    ToggleScreenWatcher {
        enabled: bool,
    },
    PingMcu {
        port: String,
    },
    SetMcuPin {
        port: String,
        pin: u8,
        high: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, TS)]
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
    ScreenWatcherUpdated {
        status: ScreenWatcherStatus,
    },
    McuPortsUpdated {
        ports: Vec<McuPortView>,
    },
    FleetDispatchPlanned {
        batch_id: BatchId,
        source: DecisionSource,
        target_spokes: Vec<SpokeId>,
        focus_sheet: Option<SpokeId>,
    },
    NodeTaskUpdated {
        spoke_id: SpokeId,
        summary: Box<NodeEvaristoSummary>,
        task: NodeTaskView,
    },
    CapabilitiesUpdated {
        spoke_id: SpokeId,
        detail: Box<DeviceDetailView>,
    },
    OverlaysCleared {
        spoke_id: SpokeId,
        display_id: Option<DisplayId>,
    },
    Error {
        message: ScrubbedText,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct UiSnapshot {
    #[ts(type = "number")]
    pub version: u64,
    pub fleet_id: FleetId,
    pub theme: ThemePreset,
    pub kill_switch: KillSwitchState,
    pub secret_plane: SecretPlaneStatus,
    pub screen_watcher: ScreenWatcherStatus,
    pub mcu_ports: Vec<McuPortView>,
    pub library: Vec<DeviceCardView>,
    pub nearby: Vec<NearbyCandidateView>,
    pub sessions: Vec<SessionSummaryView>,
    pub recent_turns: Vec<TurnSummary>,
    pub security_badge: String,
    pub redaction_rules: Vec<String>,
    pub retention_policy_summary: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::{HaltSource, RoutePreference};
    use crate::tasks::{NodeTaskStatus, TaskExecutionLocation, TaskOrigin};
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
        crate::screen::ScreenAction::export_all_to(&out_dir).expect("ScreenAction");
        crate::screen::ScreenTriageView::export_all_to(&out_dir).expect("ScreenTriageView");
        ScreenWatcherStatus::export_all_to(&out_dir).expect("ScreenWatcherStatus");
        crate::screen::McuStatusTone::export_all_to(&out_dir).expect("McuStatusTone");
        McuPortView::export_all_to(&out_dir).expect("McuPortView");
        BatchId::export_all_to(&out_dir).expect("BatchId");
        DecisionSource::export_all_to(&out_dir).expect("DecisionSource");
        FleetIntent::export_all_to(&out_dir).expect("FleetIntent");
        crate::desktop::DisplayId::export_all_to(&out_dir).expect("DisplayId");
        SessionBootId::export_all_to(&out_dir).expect("SessionBootId");
        DesktopTarget::export_all_to(&out_dir).expect("DesktopTarget");
        crate::desktop::GlobalCgPoint::export_all_to(&out_dir).expect("GlobalCgPoint");
        crate::desktop::GlobalCgRect::export_all_to(&out_dir).expect("GlobalCgRect");
        crate::desktop::CapturePixelRect::export_all_to(&out_dir).expect("CapturePixelRect");
        crate::desktop::CoordinateSpace::export_all_to(&out_dir).expect("CoordinateSpace");
        crate::desktop::EncodedContentRect::export_all_to(&out_dir).expect("EncodedContentRect");
        crate::desktop::FrameTransform::export_all_to(&out_dir).expect("FrameTransform");
        DisplayDescriptor::export_all_to(&out_dir).expect("DisplayDescriptor");
        crate::desktop::WindowSystem::export_all_to(&out_dir).expect("WindowSystem");
        crate::desktop::PermissionState::export_all_to(&out_dir).expect("PermissionState");
        PermissionPosture::export_all_to(&out_dir).expect("PermissionPosture");
        crate::desktop::VisibleWindowInfo::export_all_to(&out_dir).expect("VisibleWindowInfo");
        crate::desktop::RedactedRegion::export_all_to(&out_dir).expect("RedactedRegion");
        crate::desktop::FocusEditability::export_all_to(&out_dir).expect("FocusEditability");
        crate::desktop::FocusedElementInfo::export_all_to(&out_dir).expect("FocusedElementInfo");
        crate::desktop::ObservationMeta::export_all_to(&out_dir).expect("ObservationMeta");
        crate::desktop::MouseButton::export_all_to(&out_dir).expect("MouseButton");
        crate::desktop::NamedKey::export_all_to(&out_dir).expect("NamedKey");
        crate::desktop::KeyModifiers::export_all_to(&out_dir).expect("KeyModifiers");
        crate::desktop::DesktopAction::export_all_to(&out_dir).expect("DesktopAction");
        crate::desktop::HeldInput::export_all_to(&out_dir).expect("HeldInput");
        crate::desktop::HeldInputState::export_all_to(&out_dir).expect("HeldInputState");
        crate::desktop::ActionError::export_all_to(&out_dir).expect("ActionError");
        crate::desktop::DesktopActionResult::export_all_to(&out_dir).expect("DesktopActionResult");
        crate::desktop::OverlayId::export_all_to(&out_dir).expect("OverlayId");
        crate::desktop::OverlayItem::export_all_to(&out_dir).expect("OverlayItem");
        crate::desktop::OverlayCommand::export_all_to(&out_dir).expect("OverlayCommand");
        ConsentDecision::export_all_to(&out_dir).expect("ConsentDecision");
        crate::desktop::PendingConsentView::export_all_to(&out_dir).expect("PendingConsentView");
        crate::tasks::StepRecord::export_all_to(&out_dir).expect("StepRecord");
        crate::tasks::TaskCorrection::export_all_to(&out_dir).expect("TaskCorrection");
        NodeEvaristoSummary::export_all_to(&out_dir).expect("NodeEvaristoSummary");
        NodeTaskStatus::export_all_to(&out_dir).expect("NodeTaskStatus");
        NodeTaskView::export_all_to(&out_dir).expect("NodeTaskView");
        TaskExecutionLocation::export_all_to(&out_dir).expect("TaskExecutionLocation");
        TaskId::export_all_to(&out_dir).expect("TaskId");
        TaskOrigin::export_all_to(&out_dir).expect("TaskOrigin");
        TurnSummary::export_all_to(&out_dir).expect("TurnSummary");
        UiCommand::export_all_to(&out_dir).expect("UiCommand");
        UiEvent::export_all_to(&out_dir).expect("UiEvent");
        UiSnapshot::export_all_to(&out_dir).expect("UiSnapshot");

        let exports = [
            "ActionError",
            "BatchId",
            "CapabilityAction",
            "CapturePixelRect",
            "ConsentDecision",
            "CoordinateSpace",
            "DecisionSource",
            "DesktopAction",
            "DesktopActionResult",
            "DesktopTarget",
            "DeviceCardView",
            "DeviceClass",
            "DeviceDetailView",
            "DeviceOs",
            "DeviceTier",
            "DiscoverySource",
            "DisplayDescriptor",
            "DisplayId",
            "EncodedContentRect",
            "FleetIntent",
            "FocusEditability",
            "FocusedElementInfo",
            "FrameTransform",
            "GlobalCgPoint",
            "GlobalCgRect",
            "HaltSource",
            "HeldInput",
            "HeldInputState",
            "KeyModifiers",
            "KillSwitchState",
            "McuPortView",
            "McuStatusTone",
            "MouseButton",
            "NamedKey",
            "NearbyCandidateView",
            "NodeEvaristoSummary",
            "NodeTaskStatus",
            "NodeTaskView",
            "ObservationMeta",
            "OverlayCommand",
            "OverlayId",
            "OverlayItem",
            "PendingConsentView",
            "PermissionPosture",
            "PermissionState",
            "RedactedRegion",
            "RoutePolicy",
            "RoutePreference",
            "ScreenAction",
            "ScreenTriageView",
            "ScreenWatcherStatus",
            "ScrubbedText",
            "SecretBindingHealthView",
            "SecretPlaneStatus",
            "SessionBootId",
            "SessionStatus",
            "SessionSummaryView",
            "SpokenLang",
            "StepRecord",
            "TaskCorrection",
            "TaskExecutionLocation",
            "TaskId",
            "TaskOrigin",
            "ThemePreset",
            "TurnId",
            "TurnSummary",
            "UiCommand",
            "UiEvent",
            "UiSnapshot",
            "VisibleWindowInfo",
            "WindowSystem",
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

    #[test]
    fn ui_command_serializes_screen_and_mcu_variants() {
        let toggle = serde_json::to_value(UiCommand::ToggleScreenWatcher { enabled: true })
            .expect("serialize ToggleScreenWatcher");
        assert_eq!(toggle["type"], "toggle_screen_watcher");
        assert_eq!(toggle["enabled"], true);

        let dispatch = serde_json::to_value(UiCommand::DispatchNodeTask {
            spoke_id: Some(SpokeId::parse("node2-mac").expect("spoke")),
            intent: FleetIntent::ScreenTriageActionable,
            instruction: Some("check terminal".to_string()),
        })
        .expect("serialize DispatchNodeTask");
        assert_eq!(dispatch["type"], "dispatch_node_task");
        assert_eq!(dispatch["spokeId"], "node2-mac");
        assert_eq!(dispatch["intent"], "screen_triage");
        assert_eq!(dispatch["instruction"], "check terminal");

        let cancel = serde_json::to_value(UiCommand::CancelNodeTask {
            spoke_id: SpokeId::parse("node2-mac").expect("spoke"),
            task_id: TaskId(9),
        })
        .expect("serialize CancelNodeTask");
        assert_eq!(cancel["type"], "cancel_node_task");
        assert_eq!(cancel["spokeId"], "node2-mac");
        assert_eq!(cancel["taskId"], 9);

        let broadcast = serde_json::to_value(UiCommand::BroadcastCommand {
            text: "run tests".to_string(),
            target_spoke: Some(SpokeId::parse("node1-mac").expect("spoke")),
        })
        .expect("serialize BroadcastCommand");
        assert_eq!(broadcast["type"], "broadcast_command");
        assert_eq!(broadcast["targetSpoke"], "node1-mac");

        let broadcast_legacy: UiCommand = serde_json::from_value(serde_json::json!({
            "type": "broadcast_command",
            "text": "status",
        }))
        .expect("deserialize legacy BroadcastCommand");
        assert_eq!(
            broadcast_legacy,
            UiCommand::BroadcastCommand {
                text: "status".to_string(),
                target_spoke: None,
            }
        );

        let ping = serde_json::to_value(UiCommand::PingMcu {
            port: "/dev/cu.usbmodem1101".to_string(),
        })
        .expect("serialize PingMcu");
        assert_eq!(ping["type"], "ping_mcu");
        assert_eq!(ping["port"], "/dev/cu.usbmodem1101");

        let set_pin = serde_json::to_value(UiCommand::SetMcuPin {
            port: "/dev/cu.usbmodem1101".to_string(),
            pin: 13,
            high: true,
        })
        .expect("serialize SetMcuPin");
        assert_eq!(set_pin["type"], "set_mcu_pin");
        assert_eq!(set_pin["port"], "/dev/cu.usbmodem1101");
        assert_eq!(set_pin["pin"], 13);
        assert_eq!(set_pin["high"], true);

        let roundtrip: UiCommand =
            serde_json::from_value(set_pin).expect("deserialize SetMcuPin");
        assert_eq!(
            roundtrip,
            UiCommand::SetMcuPin {
                port: "/dev/cu.usbmodem1101".to_string(),
                pin: 13,
                high: true,
            }
        );
    }

    #[test]
    fn ui_event_serializes_screen_watcher_and_mcu_ports_updated() {
        let screen_ev = UiEvent::ScreenWatcherUpdated {
            status: ScreenWatcherStatus {
                enabled: true,
                backend: "clef-flash".to_string(),
                blocked_count: 3,
                last_verdict: Some(crate::screen::ScreenTriageView {
                    spoke_id: Some(SpokeId::parse("node1-mac").expect("spoke")),
                    actionable: false,
                    actionable_prob: 0.0,
                    recommended_action: crate::screen::ScreenAction::NoAction,
                    urgency_score: 0.0,
                    app_name: ScrubbedText::from_static("1Password"),
                    summary_label: ScrubbedText::from_static("1Password: blocked by privacy guard"),
                    captured_at_ms: 1_700_000_000_000,
                    latency_ms: 0,
                    blocked_by_privacy: true,
                }),
                last_error: None,
            },
        };
        let screen_json =
            serde_json::to_value(&screen_ev).expect("serialize ScreenWatcherUpdated");
        assert_eq!(screen_json["type"], "screen_watcher_updated");
        assert_eq!(screen_json["status"]["enabled"], true);
        assert_eq!(screen_json["status"]["backend"], "clef-flash");
        assert_eq!(screen_json["status"]["blockedCount"], 3);
        assert!(screen_json["status"]["lastError"].is_null());
        assert_eq!(
            screen_json["status"]["lastVerdict"]["blockedByPrivacy"],
            true
        );
        assert_eq!(
            screen_json["status"]["lastVerdict"]["recommendedAction"],
            "no_action"
        );

        let mcu_ev = UiEvent::McuPortsUpdated {
            ports: vec![McuPortView {
                port: "/dev/cu.usbmodem1101".to_string(),
                label: "cu.usbmodem1101".to_string(),
                last_status: Some("pong".to_string()),
                last_status_tone: Some(crate::screen::McuStatusTone::Ok),
                last_telemetry: Some(ScrubbedText::from_static("temp=23.5C")),
            }],
        };
        let mcu_json = serde_json::to_value(&mcu_ev).expect("serialize McuPortsUpdated");
        assert_eq!(mcu_json["type"], "mcu_ports_updated");
        assert_eq!(mcu_json["ports"][0]["port"], "/dev/cu.usbmodem1101");
        assert_eq!(mcu_json["ports"][0]["label"], "cu.usbmodem1101");
        assert_eq!(mcu_json["ports"][0]["lastStatus"], "pong");
        assert_eq!(mcu_json["ports"][0]["lastStatusTone"], "ok");
        assert_eq!(mcu_json["ports"][0]["lastTelemetry"], "temp=23.5C");

        let planned = UiEvent::FleetDispatchPlanned {
            batch_id: BatchId(12),
            source: DecisionSource::QuickRuleFallback,
            target_spokes: vec![SpokeId::parse("node1-mac").expect("spoke")],
            focus_sheet: Some(SpokeId::parse("node1-mac").expect("spoke")),
        };
        let planned_json = serde_json::to_value(&planned).expect("serialize FleetDispatchPlanned");
        assert_eq!(planned_json["type"], "fleet_dispatch_planned");
        assert_eq!(planned_json["batchId"], 12);
        assert_eq!(planned_json["source"], "quick_rule_fallback");
        assert_eq!(planned_json["targetSpokes"][0], "node1-mac");
        assert_eq!(planned_json["focusSheet"], "node1-mac");

        let task_view = NodeTaskView {
            task_id: TaskId(4),
            batch_id: Some(BatchId(12)),
            spoke_id: SpokeId::parse("node1-mac").expect("spoke"),
            intent: FleetIntent::CheckTests,
            origin: TaskOrigin::QuickBar,
            location: TaskExecutionLocation::LocalBrain,
            status: NodeTaskStatus::Succeeded,
            instruction: ScrubbedText::from_static("run tests"),
            summary: Some(ScrubbedText::from_static("all green")),
            started_at_ms: 10,
            updated_at_ms: 25,
            latency_ms: Some(15),
            target_display: None,
            current_step: None,
            pending_consent: None,
            recent_steps: Vec::new(),
        };
        let updated = UiEvent::NodeTaskUpdated {
            spoke_id: SpokeId::parse("node1-mac").expect("spoke"),
            summary: Box::new(NodeEvaristoSummary {
                busy: false,
                queued_count: 0,
                active_task: None,
                last_completed_task: Some(task_view.clone()),
                last_screen_verdict: None,
            }),
            task: task_view,
        };
        let updated_json = serde_json::to_value(&updated).expect("serialize NodeTaskUpdated");
        assert_eq!(updated_json["type"], "node_task_updated");
        assert_eq!(updated_json["spokeId"], "node1-mac");
        assert_eq!(updated_json["summary"]["busy"], false);
        assert_eq!(updated_json["task"]["status"], "succeeded");
    }
}
