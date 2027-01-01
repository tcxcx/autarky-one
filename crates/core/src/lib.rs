pub mod decisions;
pub mod fleet;
pub mod secrecy;
pub mod ui;
pub mod voice;

pub use decisions::{
    normalize_parakeet_aliases, resolve_spoken_node, ActionRisk, CompiledSystemPrefix,
    ConfidenceGate, DecisionError, DecisionOutcome, FleetIntent, NormalizedUtterance, RawLogprob,
    TokenLogprob,
};
pub use fleet::{
    resolve_route, AutarkyManifest, ComputeSpec, DeskflowScreen, DeskflowSpec, DeviceClass,
    DeviceOs, DeviceTier, DualBootPair, FleetError, FleetRoster, HaltSource, HubSpec,
    KillSwitchLatch, KillSwitchState, ManifestSpoke, MeshBindAddr, MeshIpAddr, PairInviteUri,
    PairTokenId, RepoId, RepoSpec, ResolvedRoute, RoutePolicy, RoutePreference, RouteProbeState,
    SerialPortPath, SpokeId, TopologyNode,
};
pub use secrecy::{
    BlockedAppSet, CaptureRedactionOutcome, OpSecretRef, RedactedFrame, RedactorRegistration,
    ScrubbedText, SealedSecret, SecretError, SecretRedactor,
};
pub use ui::{
    CapabilityAction, DeviceCardView, DeviceDetailView, DiscoverySource, NearbyCandidateView,
    SecretBindingHealthView, SecretPlaneStatus, SessionStatus, SessionSummaryView, ThemePreset,
    TurnSummary, UiCommand, UiEvent, UiSnapshot,
};
pub use voice::{ClauseSplitter, SpeechClause, SpokenLang, SttThreads, TurnId, VoiceError};
