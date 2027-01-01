use crate::desktop::{DesktopExecutor, ObservedFramePayload};
use crate::fs_util::{atomic_write_private, ensure_private_dir};
use crate::vision_agent::{
    CompiledVlmPrefix, OverlayAnnotateKind, VisionStepRequest, VisionToolModel, VlmToolCall,
    MAX_OVERLAY_STROKE_POINTS, MAX_OVERLAY_TEXT_LEN,
};
use autarky_core::desktop::{
    ActionError, ActionPolicyEngine, ConsentDecision, DesktopAction, DesktopTarget,
    FocusEditability, FocusedElementInfo, GlobalCgRect, NamedKey, Norm1000Point, ObservationMeta,
    OverlayCommand, OverlayId, OverlayItem, PendingConsentView, PolicyConfig, PolicyVerdict,
    UntrustedObservationEnvelope,
};
use autarky_core::fleet::KillSwitchLatch;
use autarky_core::secrecy::{BlockedAppSet, ScrubbedText, SecretRedactor};
use autarky_core::tasks::{NodeTaskStatus, StepRecord, TaskCheckpoint, TaskCorrection, TaskId};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use rand_core::{OsRng, RngCore};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tokio::sync::{mpsc, watch};

pub const MAX_PERSISTED_CHECKPOINTS: usize = 50;
pub const CONTROL_INDICATOR_OVERLAY_ID: &str = "autarky-control-indicator";
const ANNOTATION_OVERLAY_ID: &str = "autarky-annotation";
const HEX_CHARS: [char; 16] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f',
];

pub type ClockFn = Arc<dyn Fn() -> u64 + Send + Sync>;

fn default_clock() -> ClockFn {
    Arc::new(|| {
        u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(u64::MAX)
    })
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX_CHARS[(b >> 4) as usize]);
        out.push(HEX_CHARS[(b & 0x0f) as usize]);
    }
    out
}

fn random_nonce_hex_128() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    encode_hex(&bytes)
}

#[derive(Debug, Error)]
pub enum ComputerUseError {
    #[error("checkpoint io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("checkpoint json error: {0}")]
    Json(#[from] serde_json::Error),
}

pub struct TaskCheckpointStore {
    dir: PathBuf,
}

impl TaskCheckpointStore {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: state_dir.into().join("checkpoints"),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path_for(&self, task_id: TaskId) -> PathBuf {
        self.dir.join(format!("task-{}.json", task_id.0))
    }

    pub fn save(&self, checkpoint: &TaskCheckpoint) -> Result<PathBuf, ComputerUseError> {
        ensure_private_dir(&self.dir)?;
        let path = self.path_for(checkpoint.task_id);
        let bytes = serde_json::to_vec_pretty(checkpoint)?;
        atomic_write_private(&path, &bytes)?;
        self.prune_oldest()?;
        Ok(path)
    }

    pub fn load(
        &self,
        task_id: TaskId,
        redactor: &SecretRedactor,
    ) -> Result<TaskCheckpoint, ComputerUseError> {
        let raw = std::fs::read_to_string(self.path_for(task_id))?;
        Ok(TaskCheckpoint::from_persisted_json(&raw, redactor)?)
    }

    pub fn list(&self, redactor: &SecretRedactor) -> Result<Vec<TaskCheckpoint>, ComputerUseError> {
        if !self.dir.exists() {
            return Ok(Vec::new());
        }
        let mut items = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.starts_with("task-") {
                continue;
            }
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Ok(cp) = TaskCheckpoint::from_persisted_json(&raw, redactor) {
                    items.push(cp);
                }
            }
        }
        items.sort_by_key(|cp| std::cmp::Reverse(cp.updated_at_ms));
        Ok(items)
    }

    pub fn delete(&self, task_id: TaskId) -> Result<(), ComputerUseError> {
        match std::fs::remove_file(self.path_for(task_id)) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(ComputerUseError::Io(err)),
        }
    }

    fn prune_oldest(&self) -> Result<(), ComputerUseError> {
        let mut entries: Vec<(u64, u64, PathBuf)> = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(rest) = name
                .strip_prefix("task-")
                .and_then(|s| s.strip_suffix(".json"))
            else {
                continue;
            };
            let Ok(task_num) = rest.parse::<u64>() else {
                continue;
            };
            let updated_at_ms = std::fs::read_to_string(&path)
                .ok()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                .and_then(|val| val.get("updatedAtMs").and_then(|v| v.as_u64()))
                .unwrap_or(0);
            entries.push((updated_at_ms, task_num, path));
        }
        if entries.len() <= MAX_PERSISTED_CHECKPOINTS {
            return Ok(());
        }
        entries.sort_by_key(|(ts, id, _)| (*ts, *id));
        let excess = entries.len() - MAX_PERSISTED_CHECKPOINTS;
        for (_, _, path) in entries.into_iter().take(excess) {
            let _ = std::fs::remove_file(path);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskControlCmd {
    Pause,
    UserTakeover,
    Resume,
    Steer { correction: String },
    ResolveConsent {
        consent_id: u64,
        decision: ConsentDecision,
    },
    Cancel,
    Halt,
}

#[derive(Clone)]
pub struct TaskControlHandle {
    cmd_tx: mpsc::Sender<TaskControlCmd>,
    halt_tx: watch::Sender<bool>,
    cancel_tx: watch::Sender<bool>,
}

impl TaskControlHandle {
    pub fn halt(&self) {
        let _ = self.halt_tx.send(true);
        let _ = self.cmd_tx.try_send(TaskControlCmd::Halt);
    }

    pub fn cancel(&self) {
        let _ = self.cancel_tx.send(true);
        let _ = self.cmd_tx.try_send(TaskControlCmd::Cancel);
    }

    pub async fn send(&self, cmd: TaskControlCmd) -> Result<(), mpsc::error::SendError<TaskControlCmd>> {
        match &cmd {
            TaskControlCmd::Halt => {
                let _ = self.halt_tx.send(true);
            }
            TaskControlCmd::Cancel => {
                let _ = self.cancel_tx.send(true);
            }
            _ => {}
        }
        self.cmd_tx.send(cmd).await
    }

    pub fn try_send(&self, cmd: TaskControlCmd) -> Result<(), mpsc::error::TrySendError<TaskControlCmd>> {
        match &cmd {
            TaskControlCmd::Halt => {
                let _ = self.halt_tx.send(true);
            }
            TaskControlCmd::Cancel => {
                let _ = self.cancel_tx.send(true);
            }
            _ => {}
        }
        self.cmd_tx.try_send(cmd)
    }
}

pub struct TaskControlChannel {
    cmd_rx: mpsc::Receiver<TaskControlCmd>,
    halt_rx: watch::Receiver<bool>,
    cancel_rx: watch::Receiver<bool>,
}

impl TaskControlChannel {
    pub fn pair(buffer: usize) -> (TaskControlHandle, Self) {
        let (cmd_tx, cmd_rx) = mpsc::channel(buffer.max(8));
        let (halt_tx, halt_rx) = watch::channel(false);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        (
            TaskControlHandle {
                cmd_tx,
                halt_tx,
                cancel_tx,
            },
            Self {
                cmd_rx,
                halt_rx,
                cancel_rx,
            },
        )
    }

    pub fn is_halted(&self) -> bool {
        *self.halt_rx.borrow()
    }

    pub fn is_cancelled(&self) -> bool {
        *self.cancel_rx.borrow()
    }

    pub fn try_poll_biased(&mut self) -> Option<TaskControlCmd> {
        if *self.halt_rx.borrow() {
            return Some(TaskControlCmd::Halt);
        }
        if *self.cancel_rx.borrow() {
            return Some(TaskControlCmd::Cancel);
        }
        self.cmd_rx.try_recv().ok()
    }

    pub async fn recv_biased(&mut self) -> Option<TaskControlCmd> {
        if *self.halt_rx.borrow() {
            return Some(TaskControlCmd::Halt);
        }
        if *self.cancel_rx.borrow() {
            return Some(TaskControlCmd::Cancel);
        }
        tokio::select! {
            biased;
            changed = self.halt_rx.changed() => {
                if changed.is_ok() && *self.halt_rx.borrow() {
                    Some(TaskControlCmd::Halt)
                } else {
                    self.cmd_rx.recv().await
                }
            }
            changed = self.cancel_rx.changed() => {
                if changed.is_ok() && *self.cancel_rx.borrow() {
                    Some(TaskControlCmd::Cancel)
                } else {
                    self.cmd_rx.recv().await
                }
            }
            cmd = self.cmd_rx.recv() => cmd,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ComputerUseConfig {
    pub max_steps: u16,
    pub max_consecutive_crops: u8,
    pub crop_pad_fraction: f64,
    pub max_frame_age_ms: u64,
    pub consent_ttl_ms: u64,
    pub max_unchanged_repeats: u8,
    pub overview_max_width: u32,
    pub overview_max_height: u32,
    pub crop_max_width: u32,
    pub crop_max_height: u32,
    pub settle_delay: Duration,
    pub indicator_label: String,
    pub halt_shortcut_label: String,
    pub cache_prompt: bool,
}

impl Default for ComputerUseConfig {
    fn default() -> Self {
        Self {
            max_steps: 25,
            max_consecutive_crops: 3,
            crop_pad_fraction: 0.125,
            max_frame_age_ms: 5_000,
            consent_ttl_ms: 120_000,
            max_unchanged_repeats: 2,
            overview_max_width: 960,
            overview_max_height: 540,
            crop_max_width: 1280,
            crop_max_height: 960,
            settle_delay: Duration::from_millis(50),
            indicator_label: "Autarky Controlling".to_string(),
            halt_shortcut_label: "Cmd+Opt+Ctrl+Esc".to_string(),
            cache_prompt: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LoopProgressEvent {
    Started {
        task_id: TaskId,
        target: DesktopTarget,
    },
    Paused {
        task_id: TaskId,
        reason: ScrubbedText,
        user_takeover: bool,
    },
    Resumed {
        task_id: TaskId,
    },
    AwaitingConsent(PendingConsentView),
    StepCompleted(StepRecord),
    OverlayUpdated {
        task_id: TaskId,
        command: OverlayCommand,
    },
    Completed {
        task_id: TaskId,
        exit: LoopExit,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoopExit {
    Succeeded {
        summary: ScrubbedText,
        steps: Vec<StepRecord>,
    },
    Halted {
        steps: Vec<StepRecord>,
    },
    Cancelled {
        reason: ScrubbedText,
        steps: Vec<StepRecord>,
    },
    ConsentExpired {
        consent_id: u64,
        steps: Vec<StepRecord>,
    },
    Failed {
        error: ActionError,
        steps: Vec<StepRecord>,
    },
    MaxStepsReached {
        steps: Vec<StepRecord>,
    },
}

impl LoopExit {
    fn status(&self) -> NodeTaskStatus {
        match self {
            Self::Succeeded { .. } => NodeTaskStatus::Succeeded,
            Self::Halted { .. } => NodeTaskStatus::Halted,
            Self::Cancelled { .. } => NodeTaskStatus::Cancelled,
            Self::ConsentExpired { .. } => NodeTaskStatus::Cancelled,
            Self::Failed { .. } => NodeTaskStatus::Failed,
            Self::MaxStepsReached { .. } => NodeTaskStatus::Failed,
        }
    }
}

pub struct ComputerUseDeps {
    pub executor: Arc<dyn DesktopExecutor>,
    pub vlm: Arc<dyn VisionToolModel>,
    pub kill_switch: KillSwitchLatch,
    pub redactor: SecretRedactor,
    pub blocked_apps: BlockedAppSet,
    pub policy_config: PolicyConfig,
    pub config: ComputerUseConfig,
    pub checkpoint_store: Option<Arc<TaskCheckpointStore>>,
    pub control: TaskControlChannel,
    pub progress_tx: Option<mpsc::Sender<LoopProgressEvent>>,
    pub clock: Option<ClockFn>,
}

pub struct ComputerUseLoop {
    task_id: TaskId,
    target: DesktopTarget,
    goal: ScrubbedText,
    completed_steps: Vec<StepRecord>,
    corrections: Vec<TaskCorrection>,
    executor: Arc<dyn DesktopExecutor>,
    vlm: Arc<dyn VisionToolModel>,
    kill_switch: KillSwitchLatch,
    redactor: SecretRedactor,
    blocked_apps: BlockedAppSet,
    policy_config: PolicyConfig,
    config: ComputerUseConfig,
    checkpoint_store: Option<Arc<TaskCheckpointStore>>,
    control: TaskControlChannel,
    progress_tx: Option<mpsc::Sender<LoopProgressEvent>>,
    clock: ClockFn,
    prefix: CompiledVlmPrefix,
    last_frame_seq: u64,
    next_consent_id: u64,
    consecutive_crops: u8,
    pending_crop: Option<GlobalCgRect>,
    cached_obs: Option<ObservedFramePayload>,
    last_typed_text: Option<String>,
    repeat_counts: BTreeMap<[u8; 32], u8>,
    resumed: bool,
}

enum DrainOutcome {
    Continue,
    Reobserve,
    Halt,
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FocusIdentity {
    app_name: String,
    bundle_id: Option<String>,
    window_title: String,
}

impl FocusIdentity {
    fn from_focus(info: &FocusedElementInfo) -> Self {
        Self {
            app_name: info.app_name.clone(),
            bundle_id: info.bundle_id.clone(),
            window_title: info.window_title.clone(),
        }
    }
}

enum ConsentOutcome {
    Approved,
    Denied,
    Expired(u64),
    Halted,
    Cancelled,
}

impl ComputerUseLoop {
    pub fn new(
        task_id: TaskId,
        target: DesktopTarget,
        goal: ScrubbedText,
        deps: ComputerUseDeps,
    ) -> Self {
        let mut policy_config = deps.policy_config;
        policy_config.max_frame_age_ms = deps.config.max_frame_age_ms;
        policy_config.consent_ttl_ms = deps.config.consent_ttl_ms;
        Self {
            task_id,
            target,
            goal,
            completed_steps: Vec::new(),
            corrections: Vec::new(),
            executor: deps.executor,
            vlm: deps.vlm,
            kill_switch: deps.kill_switch,
            redactor: deps.redactor,
            blocked_apps: deps.blocked_apps,
            policy_config,
            config: deps.config,
            checkpoint_store: deps.checkpoint_store,
            control: deps.control,
            progress_tx: deps.progress_tx,
            clock: deps.clock.unwrap_or_else(default_clock),
            prefix: CompiledVlmPrefix::phase4_default(),
            last_frame_seq: 0,
            next_consent_id: 1,
            consecutive_crops: 0,
            pending_crop: None,
            cached_obs: None,
            last_typed_text: None,
            repeat_counts: BTreeMap::new(),
            resumed: false,
        }
    }

    pub fn resume_from_checkpoint(checkpoint: TaskCheckpoint, deps: ComputerUseDeps) -> Self {
        let mut instance = Self::new(checkpoint.task_id, checkpoint.target, checkpoint.goal, deps);
        instance.completed_steps = checkpoint.completed_steps;
        instance.corrections = checkpoint.corrections;
        instance.resumed = true;
        instance
    }

    pub async fn run(mut self) -> LoopExit {
        self.emit(LoopProgressEvent::Started {
            task_id: self.task_id,
            target: self.target.clone(),
        })
        .await;
        self.set_indicator(false).await;
        if self.resumed {
            self.emit(LoopProgressEvent::Resumed {
                task_id: self.task_id,
            })
            .await;
        }
        self.persist_checkpoint(NodeTaskStatus::Running);

        let exit = self.run_inner().await;
        self.teardown(&exit).await;
        exit
    }

    async fn run_inner(&mut self) -> LoopExit {
        loop {
            match self.drain_controls().await {
                DrainOutcome::Halt => {
                    return LoopExit::Halted {
                        steps: self.completed_steps.clone(),
                    };
                }
                DrainOutcome::Cancel => {
                    return LoopExit::Cancelled {
                        reason: ScrubbedText::from_static("cancelled by operator"),
                        steps: self.completed_steps.clone(),
                    };
                }
                DrainOutcome::Reobserve => {
                    self.cached_obs = None;
                }
                DrainOutcome::Continue => {}
            }

            if self.completed_steps.len() >= usize::from(self.config.max_steps) {
                return LoopExit::MaxStepsReached {
                    steps: self.completed_steps.clone(),
                };
            }

            let mut obs = match self.acquire_fresh_observation().await {
                Ok(obs) => obs,
                Err(ActionError::Halted) => {
                    return LoopExit::Halted {
                        steps: self.completed_steps.clone(),
                    };
                }
                Err(ActionError::UserTakeover) => {
                    match self.wait_while_paused(true).await {
                        DrainOutcome::Halt => {
                            return LoopExit::Halted {
                                steps: self.completed_steps.clone(),
                            };
                        }
                        DrainOutcome::Cancel => {
                            return LoopExit::Cancelled {
                                reason: ScrubbedText::from_static("cancelled after user takeover"),
                                steps: self.completed_steps.clone(),
                            };
                        }
                        DrainOutcome::Reobserve | DrainOutcome::Continue => {
                            self.cached_obs = None;
                            continue;
                        }
                    }
                }
                Err(error) => {
                    return LoopExit::Failed {
                        error,
                        steps: self.completed_steps.clone(),
                    };
                }
            };

            if self.kill_switch.is_halted() || self.control.is_halted() {
                return LoopExit::Halted {
                    steps: self.completed_steps.clone(),
                };
            }

            let focus_for_env = match self.executor.inspect_focus(&self.target).await {
                Ok(f) => Some(f),
                Err(ActionError::Halted) => {
                    return LoopExit::Halted {
                        steps: self.completed_steps.clone(),
                    };
                }
                Err(_) => None,
            };
            let req = self.build_vlm_request(&obs, focus_for_env.as_ref());

            let step_resp = match self.vlm.next_action(&req).await {
                Ok(resp) => resp,
                Err(err) => {
                    if self.kill_switch.is_halted() || self.control.is_halted() {
                        return LoopExit::Halted {
                            steps: self.completed_steps.clone(),
                        };
                    }
                    return LoopExit::Failed {
                        error: ActionError::Platform {
                            message: err.to_string(),
                        },
                        steps: self.completed_steps.clone(),
                    };
                }
            };

            match self.drain_controls().await {
                DrainOutcome::Halt => {
                    return LoopExit::Halted {
                        steps: self.completed_steps.clone(),
                    };
                }
                DrainOutcome::Cancel => {
                    return LoopExit::Cancelled {
                        reason: ScrubbedText::from_static("cancelled while awaiting model"),
                        steps: self.completed_steps.clone(),
                    };
                }
                DrainOutcome::Reobserve => {
                    self.cached_obs = None;
                    continue;
                }
                DrainOutcome::Continue => {}
            }

            match step_resp.call {
                VlmToolCall::Done { summary } => {
                    return LoopExit::Succeeded {
                        summary: self.redactor.scrub(&summary),
                        steps: self.completed_steps.clone(),
                    };
                }
                VlmToolCall::InspectRegion { bbox_2d, reason } => {
                    if self.consecutive_crops >= self.config.max_consecutive_crops {
                        return LoopExit::Failed {
                            error: ActionError::Platform {
                                message: "max consecutive inspect_region crops exceeded"
                                    .to_string(),
                            },
                            steps: self.completed_steps.clone(),
                        };
                    }
                    let crop = match obs
                        .meta
                        .transform
                        .norm1000_bbox_to_crop_rect(bbox_2d, self.config.crop_pad_fraction)
                    {
                        Ok(rect) => rect,
                        Err(e) => {
                            return LoopExit::Failed {
                                error: ActionError::Platform {
                                    message: e.to_string(),
                                },
                                steps: self.completed_steps.clone(),
                            };
                        }
                    };
                    self.pending_crop = Some(crop);
                    self.cached_obs = None;
                    self.consecutive_crops = self.consecutive_crops.saturating_add(1);
                    let record = StepRecord {
                        step_idx: self.next_step_idx(),
                        action_summary: self
                            .redactor
                            .scrub(&format!("inspect_region {:?}: {}", bbox_2d.coords(), reason)),
                        fingerprint_hex: sha256_hex(&format!(
                            "inspect_region:{:?}:{}",
                            bbox_2d.coords(),
                            encode_hex(&obs.frame.sha256())
                        )),
                        verified: true,
                        post_frame_sha256_hex: None,
                        executed_at_ms: (self.clock)(),
                    };
                    self.record_step(record).await;
                }
                VlmToolCall::OverlayAnnotate {
                    kind,
                    anchor,
                    rect,
                    text,
                    points,
                } => {
                    self.consecutive_crops = 0;
                    if let Err(error) = self
                        .dispatch_overlay_annotation(&obs.meta, kind, anchor, rect, text, points)
                        .await
                    {
                        if matches!(error, ActionError::Halted) {
                            return LoopExit::Halted {
                                steps: self.completed_steps.clone(),
                            };
                        }
                        return LoopExit::Failed {
                            error,
                            steps: self.completed_steps.clone(),
                        };
                    }
                    let record = StepRecord {
                        step_idx: self.next_step_idx(),
                        action_summary: self.redactor.scrub(&format!("overlay_annotate {kind:?}")),
                        fingerprint_hex: sha256_hex(&format!(
                            "overlay_annotate:{kind:?}:{}",
                            encode_hex(&obs.frame.sha256())
                        )),
                        verified: true,
                        post_frame_sha256_hex: None,
                        executed_at_ms: (self.clock)(),
                    };
                    self.record_step(record).await;
                    self.cached_obs = Some(obs);
                }
                VlmToolCall::AskConsent {
                    action_summary,
                    reason,
                } => {
                    self.consecutive_crops = 0;
                    match self
                        .wait_for_consent(&obs.meta, &action_summary, &reason)
                        .await
                    {
                        ConsentOutcome::Approved => {
                            let fresh = match self.reobserve_after_consent(obs.meta.frame_seq).await
                            {
                                Ok(frame) => frame,
                                Err(ActionError::Halted) => {
                                    return LoopExit::Halted {
                                        steps: self.completed_steps.clone(),
                                    };
                                }
                                Err(error) => {
                                    return LoopExit::Failed {
                                        error,
                                        steps: self.completed_steps.clone(),
                                    };
                                }
                            };
                            self.set_indicator(false).await;
                            self.cached_obs = Some(fresh);
                        }
                        ConsentOutcome::Denied => {
                            return LoopExit::Cancelled {
                                reason: ScrubbedText::from_static("consent denied"),
                                steps: self.completed_steps.clone(),
                            };
                        }
                        ConsentOutcome::Expired(consent_id) => {
                            return LoopExit::ConsentExpired {
                                consent_id,
                                steps: self.completed_steps.clone(),
                            };
                        }
                        ConsentOutcome::Halted => {
                            return LoopExit::Halted {
                                steps: self.completed_steps.clone(),
                            };
                        }
                        ConsentOutcome::Cancelled => {
                            return LoopExit::Cancelled {
                                reason: ScrubbedText::from_static("cancelled awaiting consent"),
                                steps: self.completed_steps.clone(),
                            };
                        }
                    }
                }
                action_call => {
                    self.consecutive_crops = 0;
                    let action = match map_vlm_call_to_action(&obs.meta, &action_call) {
                        Ok(action) => action,
                        Err(error) => {
                            return LoopExit::Failed {
                                error,
                                steps: self.completed_steps.clone(),
                            };
                        }
                    };
                    let mut focused = match self.executor.inspect_focus(&self.target).await {
                        Ok(f) => Some(f),
                        Err(ActionError::Halted) => {
                            return LoopExit::Halted {
                                steps: self.completed_steps.clone(),
                            };
                        }
                        Err(err) if matches!(action, DesktopAction::TypeText { .. }) => {
                            return LoopExit::Failed {
                                error: err,
                                steps: self.completed_steps.clone(),
                            };
                        }
                        Err(_) => None,
                    };
                    let now_ms = (self.clock)();
                    match ActionPolicyEngine::evaluate(
                        &action,
                        &obs.meta,
                        now_ms,
                        focused.as_ref(),
                        &self.blocked_apps,
                        &self.policy_config,
                    ) {
                        PolicyVerdict::Allow => {}
                        PolicyVerdict::Deny { error } => {
                            return LoopExit::Failed {
                                error,
                                steps: self.completed_steps.clone(),
                            };
                        }
                        PolicyVerdict::RequireConsent { risk_reason } => {
                            let pre_consent_focus = focused.as_ref().map(FocusIdentity::from_focus);
                            let summary = summarize_action(&action);
                            match self
                                .wait_for_consent(&obs.meta, &summary, risk_reason)
                                .await
                            {
                                ConsentOutcome::Approved => {
                                    let fresh = match self
                                        .reobserve_after_consent(obs.meta.frame_seq)
                                        .await
                                    {
                                        Ok(frame) => frame,
                                        Err(ActionError::Halted) => {
                                            return LoopExit::Halted {
                                                steps: self.completed_steps.clone(),
                                            };
                                        }
                                        Err(error) => {
                                            return LoopExit::Failed {
                                                error,
                                                steps: self.completed_steps.clone(),
                                            };
                                        }
                                    };
                                    let fresh_focus =
                                        match self.executor.inspect_focus(&self.target).await {
                                            Ok(f) => Some(f),
                                            Err(ActionError::Halted) => {
                                                return LoopExit::Halted {
                                                    steps: self.completed_steps.clone(),
                                                };
                                            }
                                            Err(_) => None,
                                        };
                                    if let Some(expected_focus) = &pre_consent_focus {
                                        let current_focus =
                                            fresh_focus.as_ref().map(FocusIdentity::from_focus);
                                        if current_focus.as_ref() != Some(expected_focus) {
                                            return LoopExit::Failed {
                                                error: ActionError::Platform {
                                                    message:
                                                        "post-consent focus drifted to a different window"
                                                            .to_string(),
                                                },
                                                steps: self.completed_steps.clone(),
                                            };
                                        }
                                    }
                                    match ActionPolicyEngine::evaluate(
                                        &action,
                                        &fresh.meta,
                                        (self.clock)(),
                                        fresh_focus.as_ref(),
                                        &self.blocked_apps,
                                        &self.policy_config,
                                    ) {
                                        PolicyVerdict::Deny { error } => {
                                            return LoopExit::Failed {
                                                error,
                                                steps: self.completed_steps.clone(),
                                            };
                                        }
                                        PolicyVerdict::RequireConsent {
                                            risk_reason: fresh_reason,
                                        } if fresh_reason != risk_reason => {
                                            return LoopExit::Failed {
                                                error: ActionError::Platform {
                                                    message: format!(
                                                        "post-consent policy escalated from {risk_reason} to {fresh_reason}"
                                                    ),
                                                },
                                                steps: self.completed_steps.clone(),
                                            };
                                        }
                                        PolicyVerdict::Allow
                                        | PolicyVerdict::RequireConsent { .. } => {}
                                    }
                                    obs = fresh;
                                    focused = fresh_focus;
                                    self.set_indicator(false).await;
                                }
                                ConsentOutcome::Denied => {
                                    return LoopExit::Cancelled {
                                        reason: ScrubbedText::from_static("consent denied"),
                                        steps: self.completed_steps.clone(),
                                    };
                                }
                                ConsentOutcome::Expired(consent_id) => {
                                    return LoopExit::ConsentExpired {
                                        consent_id,
                                        steps: self.completed_steps.clone(),
                                    };
                                }
                                ConsentOutcome::Halted => {
                                    return LoopExit::Halted {
                                        steps: self.completed_steps.clone(),
                                    };
                                }
                                ConsentOutcome::Cancelled => {
                                    return LoopExit::Cancelled {
                                        reason: ScrubbedText::from_static(
                                            "cancelled awaiting consent",
                                        ),
                                        steps: self.completed_steps.clone(),
                                    };
                                }
                            }
                        }
                    }

                    if let Err(error) = self.pre_type_and_pre_submit_checks(&action, focused.as_ref()).await {
                        if matches!(error, ActionError::Halted) {
                            return LoopExit::Halted {
                                steps: self.completed_steps.clone(),
                            };
                        }
                        return LoopExit::Failed {
                            error,
                            steps: self.completed_steps.clone(),
                        };
                    }

                    let fingerprint = compute_action_fingerprint(&action, &obs.frame.sha256());
                    let next_count = self
                        .repeat_counts
                        .get(&fingerprint)
                        .copied()
                        .unwrap_or(0)
                        .saturating_add(1);
                    if next_count > self.config.max_unchanged_repeats.max(1) {
                        return LoopExit::Failed {
                            error: ActionError::Platform {
                                message: "blind replay detected on unchanged frame".to_string(),
                            },
                            steps: self.completed_steps.clone(),
                        };
                    }

                    if self.kill_switch.is_halted() || self.control.is_halted() {
                        return LoopExit::Halted {
                            steps: self.completed_steps.clone(),
                        };
                    }
                    if self.control.is_cancelled() {
                        return LoopExit::Cancelled {
                            reason: ScrubbedText::from_static("cancelled before dispatch"),
                            steps: self.completed_steps.clone(),
                        };
                    }

                    let typed_text = match &action {
                        DesktopAction::TypeText { text } => Some(text.clone()),
                        _ => None,
                    };
                    let type_contains_submit = typed_text
                        .as_deref()
                        .is_some_and(|t| t.contains('\n') || t.contains('\r'));
                    let is_enter_submit = is_enter_key_action(&action);

                    let exec_result = match self
                        .executor
                        .execute_action(&self.target, action.clone())
                        .await
                    {
                        Ok(res) => res,
                        Err(ActionError::Halted) => {
                            return LoopExit::Halted {
                                steps: self.completed_steps.clone(),
                            };
                        }
                        Err(ActionError::UserTakeover) => {
                            match self.wait_while_paused(true).await {
                                DrainOutcome::Halt => {
                                    return LoopExit::Halted {
                                        steps: self.completed_steps.clone(),
                                    };
                                }
                                DrainOutcome::Cancel => {
                                    return LoopExit::Cancelled {
                                        reason: ScrubbedText::from_static(
                                            "cancelled after user takeover",
                                        ),
                                        steps: self.completed_steps.clone(),
                                    };
                                }
                                DrainOutcome::Reobserve | DrainOutcome::Continue => {
                                    self.cached_obs = None;
                                    continue;
                                }
                            }
                        }
                        Err(error) => {
                            return LoopExit::Failed {
                                error,
                                steps: self.completed_steps.clone(),
                            };
                        }
                    };
                    if !exec_result.ok {
                        let error = exec_result.error.unwrap_or(ActionError::Platform {
                            message: "action execution returned ok=false".to_string(),
                        });
                        if matches!(error, ActionError::Halted) {
                            return LoopExit::Halted {
                                steps: self.completed_steps.clone(),
                            };
                        }
                        if matches!(error, ActionError::UserTakeover) {
                            match self.wait_while_paused(true).await {
                                DrainOutcome::Halt => {
                                    return LoopExit::Halted {
                                        steps: self.completed_steps.clone(),
                                    };
                                }
                                DrainOutcome::Cancel => {
                                    return LoopExit::Cancelled {
                                        reason: ScrubbedText::from_static(
                                            "cancelled after user takeover",
                                        ),
                                        steps: self.completed_steps.clone(),
                                    };
                                }
                                DrainOutcome::Reobserve | DrainOutcome::Continue => {
                                    self.cached_obs = None;
                                    continue;
                                }
                            }
                        }
                        return LoopExit::Failed {
                            error,
                            steps: self.completed_steps.clone(),
                        };
                    }

                    self.repeat_counts.insert(fingerprint, next_count);
                    if type_contains_submit || is_enter_submit {
                        self.last_typed_text = None;
                    } else if let Some(text) = typed_text {
                        self.last_typed_text = Some(text);
                    }

                    if !self.config.settle_delay.is_zero() {
                        tokio::time::sleep(self.config.settle_delay).await;
                    }

                    let pre_seq = obs.meta.frame_seq;
                    let post = match self.observe_strictly_newer(None, pre_seq).await {
                        Ok(frame) => frame,
                        Err(ActionError::Halted) => {
                            return LoopExit::Halted {
                                steps: self.completed_steps.clone(),
                            };
                        }
                        Err(error) => {
                            return LoopExit::Failed {
                                error,
                                steps: self.completed_steps.clone(),
                            };
                        }
                    };
                    let post_sha_hex = encode_hex(&post.frame.sha256());
                    self.pending_crop = None;
                    self.cached_obs = Some(post);

                    let record = StepRecord {
                        step_idx: self.next_step_idx(),
                        action_summary: self.redactor.scrub(&summarize_action(&action)),
                        fingerprint_hex: encode_hex(&fingerprint),
                        verified: true,
                        post_frame_sha256_hex: Some(post_sha_hex),
                        executed_at_ms: (self.clock)(),
                    };
                    self.record_step(record).await;
                }
            }
        }
    }

    async fn acquire_fresh_observation(&mut self) -> Result<ObservedFramePayload, ActionError> {
        let crop = self.pending_crop.take();
        if crop.is_none() {
            if let Some(cached) = self.cached_obs.take() {
                let now_ms = (self.clock)();
                let age_ms = now_ms.saturating_sub(cached.meta.captured_at_ms);
                if cached.meta.target == self.target && age_ms <= self.config.max_frame_age_ms {
                    return Ok(cached);
                }
            }
        }
        self.observe_strictly_newer(crop, self.last_frame_seq).await
    }

    async fn reobserve_after_consent(
        &mut self,
        min_seq: u64,
    ) -> Result<ObservedFramePayload, ActionError> {
        self.cached_obs = None;
        self.pending_crop = None;
        self.observe_strictly_newer(None, min_seq).await
    }

    async fn observe_strictly_newer(
        &mut self,
        crop: Option<GlobalCgRect>,
        min_seq: u64,
    ) -> Result<ObservedFramePayload, ActionError> {
        let (max_w, max_h) = if crop.is_some() {
            (self.config.crop_max_width, self.config.crop_max_height)
        } else {
            (
                self.config.overview_max_width,
                self.config.overview_max_height,
            )
        };
        let obs = self
            .executor
            .observe_display(&self.target, crop, max_w, max_h)
            .await?;
        if obs.meta.target != self.target {
            return Err(ActionError::SessionBootIdMismatch {
                expected: self.target.session_boot_id.as_str().to_string(),
                actual: obs.meta.target.session_boot_id.as_str().to_string(),
            });
        }
        let now_ms = (self.clock)();
        let age_ms = now_ms.saturating_sub(obs.meta.captured_at_ms);
        if age_ms > self.config.max_frame_age_ms {
            return Err(ActionError::StaleFrame {
                age_ms,
                max_age_ms: self.config.max_frame_age_ms,
            });
        }
        if obs.meta.frame_seq <= min_seq {
            return Err(ActionError::StaleFrame {
                age_ms,
                max_age_ms: self.config.max_frame_age_ms,
            });
        }
        self.last_frame_seq = obs.meta.frame_seq;
        Ok(obs)
    }

    async fn pre_type_and_pre_submit_checks(
        &self,
        action: &DesktopAction,
        focused: Option<&FocusedElementInfo>,
    ) -> Result<(), ActionError> {
        match action {
            DesktopAction::TypeText { text } => {
                let focus = match focused {
                    Some(f) => f.clone(),
                    None => self.executor.inspect_focus(&self.target).await?,
                };
                if focus.secure_input_enabled {
                    return Err(ActionError::SecureInputActive);
                }
                if focus.private_browsing {
                    return Err(ActionError::PrivacyBlocked {
                        rule: "private_browsing".to_string(),
                    });
                }
                if let Some(rule) = self.blocked_apps.matched_rule_with_bundle(
                    &focus.app_name,
                    focus.bundle_id.as_deref(),
                    &focus.window_title,
                ) {
                    return Err(ActionError::PrivacyBlocked { rule });
                }
                if focus.editability != FocusEditability::Editable {
                    return Err(ActionError::FocusNotEditable);
                }
                if text.contains('\n') || text.contains('\r') {
                    if let Some(expected) = self.last_typed_text.as_deref() {
                        if let Some(val) = focus.value_preview.as_deref() {
                            if !val.contains(expected) {
                                return Err(ActionError::PreSubmitMismatch);
                            }
                        }
                    }
                }
            }
            action if is_enter_key_action(action) => {
                if let Some(expected) = self.last_typed_text.as_deref() {
                    let focus = match focused {
                        Some(f) => Some(f.clone()),
                        None => self.executor.inspect_focus(&self.target).await.ok(),
                    };
                    if let Some(val) = focus.and_then(|f| f.value_preview) {
                        if !val.contains(expected) {
                            return Err(ActionError::PreSubmitMismatch);
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn dispatch_overlay_annotation(
        &self,
        meta: &ObservationMeta,
        kind: OverlayAnnotateKind,
        anchor: Option<Norm1000Point>,
        rect: Option<autarky_core::desktop::Norm1000Bbox>,
        text: Option<String>,
        points: Option<Vec<Norm1000Point>>,
    ) -> Result<(), ActionError> {
        if let Some(t) = text.as_deref() {
            if t.len() > MAX_OVERLAY_TEXT_LEN || t.chars().count() > MAX_OVERLAY_TEXT_LEN {
                return Err(ActionError::Platform {
                    message: format!("overlay text exceeds max length {MAX_OVERLAY_TEXT_LEN}"),
                });
            }
        }
        let item = match kind {
            OverlayAnnotateKind::Callout => {
                let norm = anchor.ok_or(ActionError::OutOfBounds)?;
                let pt = meta
                    .transform
                    .norm1000_to_global_cg(norm)
                    .map_err(|_| ActionError::OutOfBounds)?;
                OverlayItem::Callout {
                    anchor: pt,
                    text: self
                        .redactor
                        .scrub(text.as_deref().unwrap_or(""))
                        .as_str()
                        .to_string(),
                }
            }
            OverlayAnnotateKind::HighlightBox => {
                let bbox = rect.ok_or(ActionError::OutOfBounds)?;
                let [x1, y1, x2, y2] = bbox.coords();
                let p1 = meta
                    .transform
                    .norm1000_to_global_cg(
                        Norm1000Point::try_new(x1, y1).map_err(|_| ActionError::OutOfBounds)?,
                    )
                    .map_err(|_| ActionError::OutOfBounds)?;
                let p2 = meta
                    .transform
                    .norm1000_to_global_cg(
                        Norm1000Point::try_new(x2, y2).map_err(|_| ActionError::OutOfBounds)?,
                    )
                    .map_err(|_| ActionError::OutOfBounds)?;
                let width = p2.x - p1.x;
                let height = p2.y - p1.y;
                if width <= 0.0 || height <= 0.0 {
                    return Err(ActionError::OutOfBounds);
                }
                let cg_rect = GlobalCgRect {
                    x: p1.x,
                    y: p1.y,
                    width,
                    height,
                };
                OverlayItem::HighlightBox {
                    rect: cg_rect,
                    label: text.map(|t| self.redactor.scrub(&t).as_str().to_string()),
                }
            }
            OverlayAnnotateKind::FreehandStroke => {
                let raw_pts = points.ok_or(ActionError::OutOfBounds)?;
                if raw_pts.len() > MAX_OVERLAY_STROKE_POINTS {
                    return Err(ActionError::Platform {
                        message: format!(
                            "overlay stroke points {} exceeds max {MAX_OVERLAY_STROKE_POINTS}",
                            raw_pts.len()
                        ),
                    });
                }
                let mut cg_pts = Vec::with_capacity(raw_pts.len());
                for norm in raw_pts {
                    cg_pts.push(
                        meta.transform
                            .norm1000_to_global_cg(norm)
                            .map_err(|_| ActionError::OutOfBounds)?,
                    );
                }
                OverlayItem::FreehandStroke {
                    points: cg_pts,
                    stroke_width: 2.5,
                }
            }
        };
        let command = OverlayCommand::Upsert {
            display_id: self.target.display_id,
            id: OverlayId(ANNOTATION_OVERLAY_ID.to_string()),
            item,
        };
        self.executor
            .update_overlay(&self.target, command.clone())
            .await?;
        self.emit(LoopProgressEvent::OverlayUpdated {
            task_id: self.task_id,
            command,
        })
        .await;
        Ok(())
    }

    fn build_vlm_request(
        &self,
        obs: &ObservedFramePayload,
        focused: Option<&FocusedElementInfo>,
    ) -> VisionStepRequest {
        let mut fields: Vec<(&str, String)> = Vec::new();
        if let Some(win) = &obs.meta.focused_window {
            fields.push(("active_app", win.owner_name.clone()));
            fields.push(("active_window_title", win.title.clone()));
        }
        if let Some(el) = focused {
            fields.push(("focused_app", el.app_name.clone()));
            fields.push(("focused_window_title", el.window_title.clone()));
            if let Some(preview) = &el.value_preview {
                fields.push(("focused_value_preview", preview.clone()));
            }
        }
        let field_refs: Vec<(&str, &str)> = fields.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let nonce = random_nonce_hex_128();
        let envelope = UntrustedObservationEnvelope::wrap(&nonce, &field_refs, &self.redactor);
        let completed_steps = self
            .completed_steps
            .iter()
            .map(|s| s.action_summary.as_str().to_string())
            .collect();
        let corrections = self
            .corrections
            .iter()
            .map(|c| c.text.as_str().to_string())
            .collect();
        VisionStepRequest {
            prefix: self.prefix.clone(),
            frame_jpeg_base64: BASE64_STANDARD.encode(obs.frame.bytes()),
            encoded_width: obs.frame.width(),
            encoded_height: obs.frame.height(),
            is_crop: obs.meta.is_crop,
            source_rect: obs.meta.transform.source_rect,
            frame_seq: obs.meta.frame_seq,
            goal: self.goal.as_str().to_string(),
            completed_steps,
            corrections,
            untrusted_envelope: envelope,
            cache_prompt: self.config.cache_prompt,
        }
    }

    async fn drain_controls(&mut self) -> DrainOutcome {
        if self.kill_switch.is_halted() || self.control.is_halted() {
            return DrainOutcome::Halt;
        }
        if self.control.is_cancelled() {
            return DrainOutcome::Cancel;
        }
        let mut saw_steer = false;
        while let Some(cmd) = self.control.try_poll_biased() {
            match cmd {
                TaskControlCmd::Halt => return DrainOutcome::Halt,
                TaskControlCmd::Cancel => return DrainOutcome::Cancel,
                TaskControlCmd::Steer { correction } => {
                    self.corrections.push(TaskCorrection {
                        text: self.redactor.scrub(&correction),
                        at_ms: (self.clock)(),
                    });
                    self.persist_checkpoint(NodeTaskStatus::Running);
                    saw_steer = true;
                }
                TaskControlCmd::Pause => {
                    return self.wait_while_paused(false).await;
                }
                TaskControlCmd::UserTakeover => {
                    return self.wait_while_paused(true).await;
                }
                TaskControlCmd::Resume | TaskControlCmd::ResolveConsent { .. } => {}
            }
        }
        if saw_steer {
            DrainOutcome::Reobserve
        } else {
            DrainOutcome::Continue
        }
    }

    async fn wait_while_paused(&mut self, user_takeover: bool) -> DrainOutcome {
        let _ = self
            .executor
            .execute_action(&self.target, DesktopAction::ReleaseAllHeld)
            .await;
        self.set_indicator(true).await;
        let status = if user_takeover {
            NodeTaskStatus::PausedByUserTakeover
        } else {
            NodeTaskStatus::Paused
        };
        let reason = if user_takeover {
            ScrubbedText::from_static("paused by user takeover")
        } else {
            ScrubbedText::from_static("paused by operator")
        };
        self.persist_checkpoint(status);
        self.emit(LoopProgressEvent::Paused {
            task_id: self.task_id,
            reason,
            user_takeover,
        })
        .await;

        loop {
            if self.kill_switch.is_halted() {
                return DrainOutcome::Halt;
            }
            let recv =
                tokio::time::timeout(Duration::from_millis(250), self.control.recv_biased()).await;
            match recv {
                Err(_) => continue,
                Ok(Some(TaskControlCmd::Halt)) => return DrainOutcome::Halt,
                Ok(Some(TaskControlCmd::Cancel)) | Ok(None) => return DrainOutcome::Cancel,
                Ok(Some(TaskControlCmd::Steer { correction })) => {
                    self.corrections.push(TaskCorrection {
                        text: self.redactor.scrub(&correction),
                        at_ms: (self.clock)(),
                    });
                    self.persist_checkpoint(status);
                }
                Ok(Some(TaskControlCmd::Resume)) => {
                    if self.kill_switch.is_halted() {
                        return DrainOutcome::Halt;
                    }
                    self.cached_obs = None;
                    self.set_indicator(false).await;
                    self.persist_checkpoint(NodeTaskStatus::Running);
                    self.emit(LoopProgressEvent::Resumed {
                        task_id: self.task_id,
                    })
                    .await;
                    return DrainOutcome::Reobserve;
                }
                Ok(Some(TaskControlCmd::Pause))
                | Ok(Some(TaskControlCmd::UserTakeover))
                | Ok(Some(TaskControlCmd::ResolveConsent { .. })) => {}
            }
        }
    }

    async fn wait_for_consent(
        &mut self,
        meta: &ObservationMeta,
        action_summary: &str,
        risk_reason: &str,
    ) -> ConsentOutcome {
        let _ = self
            .executor
            .execute_action(&self.target, DesktopAction::ReleaseAllHeld)
            .await;
        self.set_indicator(true).await;

        let consent_id = self.next_consent_id;
        self.next_consent_id = self.next_consent_id.saturating_add(1);
        let requested_at_ms = (self.clock)();
        let expires_at_ms = requested_at_ms.saturating_add(self.config.consent_ttl_ms);

        let view = PendingConsentView {
            consent_id,
            target: self.target.clone(),
            action_summary: self.redactor.scrub(action_summary),
            risk_reason: self.redactor.scrub(risk_reason),
            frame_seq: meta.frame_seq,
            requested_at_ms,
            expires_at_ms,
        };
        self.persist_checkpoint(NodeTaskStatus::AwaitingConsent);
        self.emit(LoopProgressEvent::AwaitingConsent(view)).await;

        loop {
            if self.kill_switch.is_halted() {
                return ConsentOutcome::Halted;
            }
            let now_ms = (self.clock)();
            if now_ms >= expires_at_ms {
                return ConsentOutcome::Expired(consent_id);
            }
            let remaining_ms = expires_at_ms.saturating_sub(now_ms).min(250);
            let recv = tokio::time::timeout(
                Duration::from_millis(remaining_ms.max(1)),
                self.control.recv_biased(),
            )
            .await;
            match recv {
                Err(_) => continue,
                Ok(Some(TaskControlCmd::Halt)) => return ConsentOutcome::Halted,
                Ok(Some(TaskControlCmd::Cancel)) | Ok(None) => return ConsentOutcome::Cancelled,
                Ok(Some(TaskControlCmd::Steer { correction })) => {
                    self.corrections.push(TaskCorrection {
                        text: self.redactor.scrub(&correction),
                        at_ms: (self.clock)(),
                    });
                    self.persist_checkpoint(NodeTaskStatus::AwaitingConsent);
                }
                Ok(Some(TaskControlCmd::ResolveConsent {
                    consent_id: incoming_id,
                    decision,
                })) if incoming_id == consent_id => {
                    if self.kill_switch.is_halted() {
                        return ConsentOutcome::Halted;
                    }
                    if (self.clock)() >= expires_at_ms {
                        return ConsentOutcome::Expired(consent_id);
                    }
                    return match decision {
                        ConsentDecision::Approve => ConsentOutcome::Approved,
                        ConsentDecision::Deny => ConsentOutcome::Denied,
                    };
                }
                Ok(Some(_)) => {}
            }
        }
    }

    async fn set_indicator(&self, paused: bool) {
        let command = OverlayCommand::Upsert {
            display_id: self.target.display_id,
            id: OverlayId(CONTROL_INDICATOR_OVERLAY_ID.to_string()),
            item: OverlayItem::ControlIndicator {
                label: self.config.indicator_label.clone(),
                halt_shortcut: self.config.halt_shortcut_label.clone(),
                paused,
            },
        };
        let _ = self
            .executor
            .update_overlay(&self.target, command.clone())
            .await;
        self.emit(LoopProgressEvent::OverlayUpdated {
            task_id: self.task_id,
            command,
        })
        .await;
    }

    async fn record_step(&mut self, record: StepRecord) {
        self.completed_steps.push(record.clone());
        self.persist_checkpoint(NodeTaskStatus::Running);
        self.emit(LoopProgressEvent::StepCompleted(record)).await;
    }

    fn persist_checkpoint(&self, status: NodeTaskStatus) {
        if let Some(store) = &self.checkpoint_store {
            let checkpoint = TaskCheckpoint {
                task_id: self.task_id,
                target: self.target.clone(),
                goal: self.goal.clone(),
                status,
                completed_steps: self.completed_steps.clone(),
                corrections: self.corrections.clone(),
                updated_at_ms: (self.clock)(),
            };
            let _ = store.save(&checkpoint);
        }
    }

    async fn teardown(&self, exit: &LoopExit) {
        if !matches!(exit, LoopExit::Succeeded { .. }) {
            let _ = self
                .executor
                .execute_action(&self.target, DesktopAction::ReleaseAllHeld)
                .await;
            let clear_ann = OverlayCommand::Clear {
                display_id: self.target.display_id,
                id: OverlayId(ANNOTATION_OVERLAY_ID.to_string()),
            };
            let _ = self
                .executor
                .update_overlay(&self.target, clear_ann.clone())
                .await;
            self.emit(LoopProgressEvent::OverlayUpdated {
                task_id: self.task_id,
                command: clear_ann,
            })
            .await;
        }
        let clear = OverlayCommand::Clear {
            display_id: self.target.display_id,
            id: OverlayId(CONTROL_INDICATOR_OVERLAY_ID.to_string()),
        };
        let _ = self
            .executor
            .update_overlay(&self.target, clear.clone())
            .await;
        self.emit(LoopProgressEvent::OverlayUpdated {
            task_id: self.task_id,
            command: clear,
        })
        .await;
        self.persist_checkpoint(exit.status());
        self.emit(LoopProgressEvent::Completed {
            task_id: self.task_id,
            exit: exit.clone(),
        })
        .await;
    }

    async fn emit(&self, event: LoopProgressEvent) {
        if let Some(tx) = &self.progress_tx {
            let _ = tx.send(event).await;
        }
    }

    fn next_step_idx(&self) -> u16 {
        u16::try_from(self.completed_steps.len()).unwrap_or(u16::MAX)
    }
}

fn map_vlm_call_to_action(
    meta: &ObservationMeta,
    call: &VlmToolCall,
) -> Result<DesktopAction, ActionError> {
    match call {
        VlmToolCall::Click {
            point,
            button,
            clicks,
        } => {
            let pt = meta
                .transform
                .norm1000_to_global_cg(*point)
                .map_err(|_| ActionError::OutOfBounds)?;
            Ok(DesktopAction::Click {
                point: pt,
                button: *button,
                count: *clicks,
            })
        }
        VlmToolCall::Drag {
            from,
            to,
            button,
            steps,
        } => {
            let from_pt = meta
                .transform
                .norm1000_to_global_cg(*from)
                .map_err(|_| ActionError::OutOfBounds)?;
            let to_pt = meta
                .transform
                .norm1000_to_global_cg(*to)
                .map_err(|_| ActionError::OutOfBounds)?;
            Ok(DesktopAction::Drag {
                from: from_pt,
                to: to_pt,
                button: *button,
                steps: *steps,
            })
        }
        VlmToolCall::Scroll {
            point,
            delta_x,
            delta_y,
        } => {
            let pt = meta
                .transform
                .norm1000_to_global_cg(*point)
                .map_err(|_| ActionError::OutOfBounds)?;
            Ok(DesktopAction::Scroll {
                point: pt,
                delta_x: *delta_x,
                delta_y: *delta_y,
            })
        }
        VlmToolCall::TypeText { text } => Ok(DesktopAction::TypeText { text: text.clone() }),
        VlmToolCall::PressKey { key, modifiers } => Ok(DesktopAction::KeyPress {
            key: *key,
            modifiers: *modifiers,
        }),
        _ => Err(ActionError::Platform {
            message: "non-action tool call reached action mapper".to_string(),
        }),
    }
}

fn is_enter_key_action(action: &DesktopAction) -> bool {
    matches!(
        action,
        DesktopAction::KeyPress {
            key: NamedKey::Enter,
            ..
        } | DesktopAction::KeyDown {
            key: NamedKey::Enter
        }
    )
}

fn compute_action_fingerprint(action: &DesktopAction, frame_sha256: &[u8; 32]) -> [u8; 32] {
    let canonical = serde_json::to_string(action).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    hasher.update([0u8]);
    hasher.update(frame_sha256);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    encode_hex(&hasher.finalize())
}

fn summarize_action(action: &DesktopAction) -> String {
    match action {
        DesktopAction::MovePointer { point } => {
            format!("move ({:.1}, {:.1})", point.x, point.y)
        }
        DesktopAction::Click {
            point,
            button,
            count,
        } => format!("click {button:?}x{count} ({:.1}, {:.1})", point.x, point.y),
        DesktopAction::MouseDown { point, button } => {
            format!("mouse_down {button:?} ({:.1}, {:.1})", point.x, point.y)
        }
        DesktopAction::MouseUp { point, button } => {
            format!("mouse_up {button:?} ({:.1}, {:.1})", point.x, point.y)
        }
        DesktopAction::Drag {
            from, to, button, ..
        } => format!(
            "drag {button:?} ({:.1}, {:.1})->({:.1}, {:.1})",
            from.x, from.y, to.x, to.y
        ),
        DesktopAction::Scroll {
            point,
            delta_x,
            delta_y,
        } => format!(
            "scroll ({delta_x},{delta_y}) at ({:.1}, {:.1})",
            point.x, point.y
        ),
        DesktopAction::KeyPress { key, modifiers } => format!("press_key {key:?} {modifiers:?}"),
        DesktopAction::KeyDown { key } => format!("key_down {key:?}"),
        DesktopAction::KeyUp { key } => format!("key_up {key:?}"),
        DesktopAction::TypeText { text } => format!("type_text len={}", text.len()),
        DesktopAction::ReleaseAllHeld => "release_all_held".to_string(),
    }
}
