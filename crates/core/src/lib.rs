pub mod decisions;
pub mod desktop;
pub mod fleet;
pub mod screen;
pub mod secrecy;
pub mod tasks;
pub mod ui;
pub mod voice;

pub use decisions::{
    normalize_parakeet_aliases, plan_utterance, quick_rule_decide, resolve_spoken_node,
    resolve_spoken_node_with_policy, select_sheet_focus, ActionRisk, ClauseDecision,
    CompiledSystemPrefix, ConfidenceGate, DecisionError, DecisionOutcome, DecisionSource,
    DirectiveClause, FleetDecisionBatch, FleetIntent, NormalizedUtterance, RawLogprob,
    ResolvedNodeMention, TargetMatchKind, TargetingPolicy, TokenLogprob, UtterancePlan,
};
pub use desktop::{
    chunk_utf16_no_surrogate_split, classify_live_steering, compute_redaction_plan,
    resolve_authorized_target, ActionError, ActionPolicyEngine, AppKitGlobalRect,
    CapturePixelRect, ConsentDecision, CoordinateSpace, DesktopAction, DesktopActionResult,
    DesktopContractError, DesktopTarget, DisplayDescriptor, DisplayId, EncodedContentRect,
    FocusEditability, FocusedElementInfo, FrameTransform, GlobalCgPoint, GlobalCgRect, HeldInput,
    HeldInputState, KeyModifiers, LiveSteeringAction, MouseButton, NamedKey, Norm1000Bbox,
    Norm1000Point, ObservationMeta, OverlayCommand, OverlayId, OverlayItem, PendingConsentView,
    PermissionPosture, PermissionState, PolicyConfig, PolicyVerdict, RedactedRegion,
    RedactionPlan, SessionBootId, UntrustedObservationEnvelope, VisibleWindowInfo, WindowSystem,
};
pub use fleet::{
    assign_fleet_ordinals, build_node_aliases, resolve_fleet_paths, resolve_route,
    AutarkyManifest, ComputeSpec, DeskflowScreen, DeskflowSpec, DeviceClass, DeviceOs,
    DeviceTier, DualBootPair, FleetError, FleetId, FleetPaths, FleetRoster, HaltSource, HubSpec,
    KillSwitchLatch, KillSwitchState, ManifestSpoke, MeshBindAddr, MeshIpAddr, PairInviteUri,
    PairTokenId, RepoId, RepoSpec, ResolvedRoute, RoutePolicy, RoutePreference, RouteProbeState,
    SerialPortPath, SpokeId, TopologyNode,
};
pub use screen::{
    blocked_privacy_verdict, build_screen_triage_request, parse_screen_triage_response,
    McuPortView, McuStatusTone, ScreenAction, ScreenError, ScreenTriageView, ScreenWatcherStatus,
    SystemOneAnswer, SystemOneQuestion, SystemOneRequest, SystemOneResponse, SystemOneUsage,
    MAX_SCORE_LEVELS, MAX_SYSTEM_ONE_QUESTIONS, MIN_CHOICE_OPTIONS, MIN_SCORE_LEVELS,
};
pub use secrecy::{
    BlockedAppSet, CaptureAuditInput, CaptureRedactionOutcome, FrameBudget, OpSecretRef,
    RedactedFrame, RedactorRegistration, ScrubbedText, SealedSecret, SecretError, SecretRedactor,
};
pub use tasks::{
    BatchId, NodeEvaristoSummary, NodeTaskSpec, NodeTaskStatus, NodeTaskView, StepRecord,
    TaskCheckpoint, TaskCorrection, TaskExecutionLocation, TaskId, TaskOrigin,
};
pub use ui::{
    CapabilityAction, DeviceCardView, DeviceDetailView, DiscoverySource, NearbyCandidateView,
    SecretBindingHealthView, SecretPlaneStatus, SessionStatus, SessionSummaryView, ThemePreset,
    TurnSummary, UiCommand, UiEvent, UiSnapshot,
};
pub use voice::{ClauseSplitter, SpeechClause, SpokenLang, SttThreads, TurnId, VoiceError};
