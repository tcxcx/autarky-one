use crate::actors::{now_epoch_ms, FleetRegistryActor, ScreenWatcherActor};
use autarky_core::{
    blocked_privacy_verdict, plan_utterance, quick_rule_decide, resolve_authorized_target,
    BatchId, BlockedAppSet, CaptureRedactionOutcome, ClauseDecision,
    DecisionSource, DesktopTarget, DisplayId, FleetDecisionBatch, FleetId, FleetIntent,
    HaltSource, KillSwitchLatch, NodeEvaristoSummary, NodeTaskSpec, NodeTaskStatus, NodeTaskView,
    OverlayCommand, PolicyConfig, ScreenTriageView, ScrubbedText, SecretRedactor, SpokeId,
    TaskCheckpoint, TaskCorrection, TaskExecutionLocation, TaskId, TaskOrigin, UiEvent,
};
use autarky_runtime::computer_use::{
    ComputerUseConfig, ComputerUseDeps, ComputerUseLoop, LoopExit, LoopProgressEvent,
    TaskCheckpointStore, TaskControlChannel, TaskControlCmd, TaskControlHandle,
};
use autarky_runtime::decisions::DecisionEngine;
use autarky_runtime::desktop::{
    DesktopExecutor, LocalDesktopExecutor, MeshDesktopExecutor, SpokeDesktopSession,
};
use autarky_runtime::mesh::{
    MeshError, MeshServerHandle, RemoteTaskOutcome, RemoteTaskRequest,
};
use autarky_runtime::orca::{AgentProvider, OrcaProvider};
use autarky_runtime::secrets::{EndpointAuth, SecretVault};
use autarky_runtime::vision_agent::{
    resolve_default_vlm_model_paths, OpenAiVisionToolClient, VisionToolModel, VlmHostResources,
    VlmPlacementDecision, VlmPlacementPolicy, VlmResidencyMode, VlmServerConfig,
    DEFAULT_VLM_PEAK_GIB_8B,
};
#[cfg(target_os = "macos")]
use autarky_runtime::vision_agent::{DEFAULT_CLEF_PEAK_GIB_9B, DEFAULT_STACK_RESERVE_GIB};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, watch};

const WORKER_MAILBOX_CAPACITY: usize = 16;
const MAX_RECENT_NODE_TASKS: usize = 20;
const MAX_RECENT_DESKTOP_STEPS: usize = 50;
const DEFAULT_REMOTE_TASK_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_VLM_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_VLM_STARTUP_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Clone, Debug)]
pub struct VlmRuntimeConfig {
    pub endpoint: Option<String>,
    pub model_path: Option<PathBuf>,
    pub mmproj_path: Option<PathBuf>,
    pub auth: EndpointAuth,
    pub residency_mode: VlmResidencyMode,
    pub request_timeout: Duration,
    pub startup_timeout: Duration,
}

impl Default for VlmRuntimeConfig {
    fn default() -> Self {
        Self {
            endpoint: None,
            model_path: None,
            mmproj_path: None,
            auth: EndpointAuth::None,
            residency_mode: VlmResidencyMode::Auto,
            request_timeout: DEFAULT_VLM_REQUEST_TIMEOUT,
            startup_timeout: DEFAULT_VLM_STARTUP_TIMEOUT,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct NodeWorkerSnapshot {
    pub summary: NodeEvaristoSummary,
    pub recent_tasks: VecDeque<NodeTaskView>,
}

struct WorkerRunJob {
    spec: NodeTaskSpec,
    view: NodeTaskView,
    cancel_rx: watch::Receiver<bool>,
}

enum WorkerCmd {
    Run(Box<WorkerRunJob>),
    Shutdown,
}

#[derive(Clone)]
struct NodeWorkerHandle {
    cmd_tx: mpsc::Sender<WorkerCmd>,
    snapshot_tx: watch::Sender<Arc<NodeWorkerSnapshot>>,
    snapshot_rx: watch::Receiver<Arc<NodeWorkerSnapshot>>,
    active_cancels: Arc<Mutex<BTreeMap<TaskId, watch::Sender<bool>>>>,
    task_handle: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

pub(crate) struct CachedVlmClient {
    pub client: Arc<dyn VisionToolModel>,
    pub uses_local_vram: bool,
}

pub(crate) struct WorkerExecutionDeps {
    pub fleet_id: FleetId,
    pub local_spoke_id: SpokeId,
    pub kill_switch: KillSwitchLatch,
    pub registry: FleetRegistryActor,
    pub screen_watcher: ScreenWatcherActor,
    pub orca_provider: Option<Arc<OrcaProvider>>,
    pub mesh_handle: Option<Weak<MeshServerHandle>>,
    pub checkpoint_store: Option<Arc<TaskCheckpointStore>>,
    pub local_desktop_session: Option<Arc<SpokeDesktopSession>>,
    pub vlm_client_slot: Arc<tokio::sync::Mutex<Option<CachedVlmClient>>>,
    pub vlm_config: Option<VlmRuntimeConfig>,
    pub secret_vault: Arc<Mutex<Option<Arc<SecretVault>>>>,
    pub redactor: SecretRedactor,
    pub events_tx: broadcast::Sender<UiEvent>,
    pub remote_task_timeout: Duration,
}

#[derive(Default)]
struct DesktopTaskRegistryInner {
    controls: BTreeMap<(SpokeId, TaskId), TaskControlHandle>,
    restored: BTreeMap<(SpokeId, TaskId), TaskCheckpoint>,
    inflight_resumes: BTreeSet<(SpokeId, TaskId)>,
}

enum ResumeClaim {
    ActiveControl(TaskControlHandle),
    AlreadyInflight,
    Claimed(TaskCheckpoint),
    Missing,
}

#[derive(Default)]
struct DesktopTaskRegistry {
    inner: Mutex<DesktopTaskRegistryInner>,
}

impl DesktopTaskRegistry {
    fn lock(&self) -> std::sync::MutexGuard<'_, DesktopTaskRegistryInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn actionable_ids_in_inner(
        inner: &DesktopTaskRegistryInner,
        spoke_id: &SpokeId,
    ) -> BTreeSet<TaskId> {
        let mut ids = BTreeSet::new();
        for (sid, tid) in inner.controls.keys() {
            if sid == spoke_id {
                ids.insert(*tid);
            }
        }
        for (sid, tid) in inner.restored.keys() {
            if sid == spoke_id {
                ids.insert(*tid);
            }
        }
        for (sid, tid) in &inner.inflight_resumes {
            if sid == spoke_id {
                ids.insert(*tid);
            }
        }
        ids
    }

    fn actionable_task_ids_for(&self, spoke_id: &SpokeId) -> BTreeSet<TaskId> {
        let inner = self.lock();
        Self::actionable_ids_in_inner(&inner, spoke_id)
    }

    fn insert_control(&self, spoke_id: SpokeId, task_id: TaskId, handle: TaskControlHandle) {
        let mut inner = self.lock();
        inner.controls.insert((spoke_id, task_id), handle);
    }

    fn claim_resume(&self, spoke_id: &SpokeId, task_id: TaskId) -> ResumeClaim {
        let key = (spoke_id.clone(), task_id);
        let mut inner = self.lock();
        if let Some(handle) = inner.controls.get(&key) {
            return ResumeClaim::ActiveControl(handle.clone());
        }
        if inner.inflight_resumes.contains(&key) {
            return ResumeClaim::AlreadyInflight;
        }
        if let Some(cp) = inner.restored.remove(&key) {
            inner.inflight_resumes.insert(key);
            return ResumeClaim::Claimed(cp);
        }
        ResumeClaim::Missing
    }

    fn release_failed_resume(
        &self,
        spoke_id: &SpokeId,
        task_id: TaskId,
        checkpoint: TaskCheckpoint,
    ) -> bool {
        let key = (spoke_id.clone(), task_id);
        let mut inner = self.lock();
        if inner.inflight_resumes.remove(&key) {
            inner.restored.insert(key, checkpoint);
            true
        } else {
            false
        }
    }

    fn complete_resume(
        &self,
        spoke_id: SpokeId,
        task_id: TaskId,
        handle: TaskControlHandle,
    ) -> bool {
        let key = (spoke_id, task_id);
        let mut inner = self.lock();
        if !inner.inflight_resumes.remove(&key) {
            return false;
        }
        inner.controls.insert(key, handle);
        true
    }

    fn get_control(&self, spoke_id: &SpokeId, task_id: TaskId) -> Option<TaskControlHandle> {
        let inner = self.lock();
        inner.controls.get(&(spoke_id.clone(), task_id)).cloned()
    }

    fn remove_control(&self, spoke_id: &SpokeId, task_id: TaskId) {
        let mut inner = self.lock();
        inner.controls.remove(&(spoke_id.clone(), task_id));
    }

    fn controls_for_spoke(&self, spoke_id: &SpokeId) -> Vec<TaskControlHandle> {
        let inner = self.lock();
        inner
            .controls
            .iter()
            .filter(|((sid, _), _)| sid == spoke_id)
            .map(|(_, h)| h.clone())
            .collect()
    }

    fn all_controls(&self) -> Vec<TaskControlHandle> {
        let inner = self.lock();
        inner.controls.values().cloned().collect()
    }

    fn latest_control_key(&self) -> Option<(SpokeId, TaskId)> {
        let inner = self.lock();
        inner.controls.keys().next_back().cloned()
    }

    fn insert_restored(&self, spoke_id: SpokeId, task_id: TaskId, checkpoint: TaskCheckpoint) {
        let mut inner = self.lock();
        inner.restored.insert((spoke_id, task_id), checkpoint);
    }
}

enum DesktopLoopEntry {
    Fresh(ScrubbedText),
    Resume(Box<TaskCheckpoint>),
}

struct DesktopLoopLaunch {
    task_id: TaskId,
    target: DesktopTarget,
    origin: TaskOrigin,
    is_local: bool,
    executor: Arc<dyn DesktopExecutor>,
    entry: DesktopLoopEntry,
}

#[derive(Clone)]
pub struct NodeWorkerPool {
    workers: Arc<RwLock<BTreeMap<SpokeId, NodeWorkerHandle>>>,
    desktop_registry: Arc<DesktopTaskRegistry>,
    desktop_tasks: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    next_task_id: Arc<AtomicU64>,
    halt_tx: watch::Sender<u64>,
    shutdown_tx: watch::Sender<bool>,
    deps: Arc<WorkerExecutionDeps>,
}

impl NodeWorkerPool {
    pub(crate) fn new(deps: Arc<WorkerExecutionDeps>) -> Self {
        let (halt_tx, _) = watch::channel(0u64);
        let (shutdown_tx, _) = watch::channel(false);
        let pool = Self {
            workers: Arc::new(RwLock::new(BTreeMap::new())),
            desktop_registry: Arc::new(DesktopTaskRegistry::default()),
            desktop_tasks: Arc::new(Mutex::new(Vec::new())),
            next_task_id: Arc::new(AtomicU64::new(1)),
            halt_tx,
            shutdown_tx,
            deps,
        };
        pool.seed_paused_checkpoints();
        pool
    }

    fn seed_paused_checkpoints(&self) {
        let Some(store) = self.deps.checkpoint_store.as_ref() else {
            return;
        };
        let Ok(checkpoints) = store.list(&self.deps.redactor) else {
            return;
        };
        let mut max_task_id = 0u64;
        for cp in checkpoints.into_iter().rev() {
            max_task_id = max_task_id.max(cp.task_id.0);
            if !matches!(
                cp.status,
                NodeTaskStatus::Paused | NodeTaskStatus::PausedByUserTakeover
            ) {
                continue;
            }
            let spoke_id = cp.target.spoke_id.clone();
            let location = if spoke_id == self.deps.local_spoke_id {
                TaskExecutionLocation::LocalBrain
            } else {
                TaskExecutionLocation::RemoteMesh
            };
            let current_step = cp
                .completed_steps
                .last()
                .map(|s| s.step_idx.saturating_add(1));
            let mut recent_steps = cp.completed_steps.clone();
            if recent_steps.len() > MAX_RECENT_DESKTOP_STEPS {
                let drop_count = recent_steps.len() - MAX_RECENT_DESKTOP_STEPS;
                recent_steps.drain(..drop_count);
            }
            let view = NodeTaskView {
                task_id: cp.task_id,
                batch_id: None,
                spoke_id: spoke_id.clone(),
                intent: FleetIntent::DesktopControl,
                origin: TaskOrigin::DeviceSheet,
                location,
                status: cp.status,
                instruction: cp.goal.clone(),
                summary: Some(self.deps.redactor.scrub("restored paused checkpoint")),
                started_at_ms: cp.updated_at_ms,
                updated_at_ms: cp.updated_at_ms,
                latency_ms: None,
                target_display: Some(cp.target.display_id),
                current_step,
                pending_consent: None,
                recent_steps,
            };
            self.desktop_registry
                .insert_restored(spoke_id.clone(), cp.task_id, cp);
            let handle = self.ensure_worker(spoke_id.clone());
            let actionable = self.desktop_registry.actionable_task_ids_for(&spoke_id);
            handle.snapshot_tx.send_modify(|arc| {
                let next_snapshot = Arc::make_mut(arc);
                insert_recent_task_and_recompute_summary(next_snapshot, &view, &actionable, None);
            });
        }
        if max_task_id > 0 {
            let next = max_task_id.saturating_add(1);
            self.next_task_id.fetch_max(next, Ordering::Relaxed);
        }
    }

    pub fn alloc_task_id(&self) -> TaskId {
        TaskId(self.next_task_id.fetch_add(1, Ordering::Relaxed))
    }

    fn ensure_worker(&self, spoke_id: SpokeId) -> NodeWorkerHandle {
        if let Ok(guard) = self.workers.read() {
            if let Some(existing) = guard.get(&spoke_id) {
                return existing.clone();
            }
        }
        let mut guard = self
            .workers
            .write()
            .expect("node worker map lock poisoned");
        if let Some(existing) = guard.get(&spoke_id) {
            return existing.clone();
        }
        let handle = spawn_node_worker(
            spoke_id.clone(),
            Arc::clone(&self.deps),
            Arc::clone(&self.desktop_registry),
            self.halt_tx.subscribe(),
            self.shutdown_tx.subscribe(),
        );
        guard.insert(spoke_id, handle.clone());
        handle
    }

    pub fn dispatch_batch(&self, specs: Vec<NodeTaskSpec>) -> Vec<NodeTaskView> {
        let mut queued_views = Vec::with_capacity(specs.len());
        for spec in specs {
            let view = self.enqueue_one(spec);
            queued_views.push(view);
        }
        queued_views
    }

    fn enqueue_one(&self, spec: NodeTaskSpec) -> NodeTaskView {
        let handle = self.ensure_worker(spec.spoke_id.clone());
        let location = if spec.spoke_id == self.deps.local_spoke_id {
            TaskExecutionLocation::LocalBrain
        } else {
            TaskExecutionLocation::RemoteMesh
        };
        let now_ms = now_epoch_ms();
        let view = NodeTaskView {
            task_id: spec.task_id,
            batch_id: spec.batch_id,
            spoke_id: spec.spoke_id.clone(),
            intent: spec.intent,
            origin: spec.origin,
            location,
            status: NodeTaskStatus::Queued,
            instruction: spec.instruction.clone(),
            summary: None,
            started_at_ms: now_ms,
            updated_at_ms: now_ms,
            latency_ms: None,
            target_display: None,
            current_step: None,
            pending_consent: None,
            recent_steps: Vec::new(),
        };

        let (cancel_tx, cancel_rx) = watch::channel(false);
        if let Ok(mut cancels) = handle.active_cancels.lock() {
            cancels.insert(spec.task_id, cancel_tx);
        }
        update_snapshot_and_emit(
            &handle.snapshot_tx,
            &self.deps.events_tx,
            &self.desktop_registry,
            &spec.spoke_id,
            &view,
            None,
        );

        match handle.cmd_tx.try_send(WorkerCmd::Run(Box::new(WorkerRunJob {
            spec,
            view: view.clone(),
            cancel_rx,
        }))) {
            Ok(()) => view,
            Err(mpsc::error::TrySendError::Full(WorkerCmd::Run(job))) => {
                let WorkerRunJob { spec, mut view, .. } = *job;
                if let Ok(mut cancels) = handle.active_cancels.lock() {
                    cancels.remove(&spec.task_id);
                }
                view.status = NodeTaskStatus::Failed;
                view.summary = Some(self.deps.redactor.scrub("worker queue full"));
                view.updated_at_ms = now_epoch_ms();
                view.latency_ms = Some(0);
                update_snapshot_and_emit(
                    &handle.snapshot_tx,
                    &self.deps.events_tx,
                    &self.desktop_registry,
                    &spec.spoke_id,
                    &view,
                    None,
                );
                view
            }
            Err(mpsc::error::TrySendError::Closed(WorkerCmd::Run(job))) => {
                let WorkerRunJob { spec, mut view, .. } = *job;
                if let Ok(mut cancels) = handle.active_cancels.lock() {
                    cancels.remove(&spec.task_id);
                }
                view.status = NodeTaskStatus::Failed;
                view.summary = Some(self.deps.redactor.scrub("worker shutting down"));
                view.updated_at_ms = now_epoch_ms();
                view.latency_ms = Some(0);
                update_snapshot_and_emit(
                    &handle.snapshot_tx,
                    &self.deps.events_tx,
                    &self.desktop_registry,
                    &spec.spoke_id,
                    &view,
                    None,
                );
                view
            }
            Err(_) => view,
        }
    }

    fn resolve_desktop_executor(
        &self,
        target: &DesktopTarget,
    ) -> Result<(bool, Arc<dyn DesktopExecutor>), String> {
        let reg = self.deps.registry.snapshot();
        let Some(detail) = reg.details.get(target.spoke_id.as_str()) else {
            return Err(format!("unknown target spoke {}", target.spoke_id.as_str()));
        };
        let authorized = resolve_authorized_target(
            &target.spoke_id,
            target.display_id,
            detail.card.online,
            detail.session_boot_id.as_ref(),
            &detail.displays,
        )
        .map_err(|err| err.to_string())?;
        if authorized.session_boot_id != target.session_boot_id {
            return Err(format!(
                "stale sessionBootId for {}: expected {} got {}",
                target.spoke_id.as_str(),
                authorized.session_boot_id.as_str(),
                target.session_boot_id.as_str()
            ));
        }
        let is_local = target.spoke_id == self.deps.local_spoke_id;
        let executor: Arc<dyn DesktopExecutor> = if is_local {
            let Some(session) = self.deps.local_desktop_session.clone() else {
                return Err(format!(
                    "local desktop session unavailable on {}",
                    target.spoke_id.as_str()
                ));
            };
            Arc::new(LocalDesktopExecutor::new(session))
        } else {
            let Some(mesh) = self.deps.mesh_handle.as_ref().and_then(Weak::upgrade) else {
                return Err(format!(
                    "target spoke {} is offline (mesh disabled)",
                    target.spoke_id.as_str()
                ));
            };
            if !mesh.is_peer_connected(&target.spoke_id) {
                return Err(format!(
                    "target spoke {} is offline",
                    target.spoke_id.as_str()
                ));
            }
            Arc::new(MeshDesktopExecutor::new(
                mesh,
                target.spoke_id.clone(),
                self.deps.remote_task_timeout,
                Arc::new(self.deps.redactor.clone()),
            ))
        };
        Ok((is_local, executor))
    }

    fn spawn_desktop_loop(&self, launch: DesktopLoopLaunch) -> Result<NodeTaskView, String> {
        let DesktopLoopLaunch {
            task_id,
            target,
            origin,
            is_local,
            executor,
            entry,
        } = launch;
        let handle = self.ensure_worker(target.spoke_id.clone());
        let now_ms = now_epoch_ms();
        let location = if is_local {
            TaskExecutionLocation::LocalBrain
        } else {
            TaskExecutionLocation::RemoteMesh
        };
        let (instruction, summary, current_step, recent_steps) = match &entry {
            DesktopLoopEntry::Fresh(goal) => (
                goal.clone(),
                self.deps.redactor.scrub("starting desktop task"),
                None,
                Vec::new(),
            ),
            DesktopLoopEntry::Resume(cp) => {
                let mut steps = cp.completed_steps.clone();
                if steps.len() > MAX_RECENT_DESKTOP_STEPS {
                    let drop_count = steps.len() - MAX_RECENT_DESKTOP_STEPS;
                    steps.drain(..drop_count);
                }
                let next_step = cp
                    .completed_steps
                    .last()
                    .map(|s| s.step_idx.saturating_add(1));
                (
                    cp.goal.clone(),
                    self.deps.redactor.scrub("resuming desktop task"),
                    next_step,
                    steps,
                )
            }
        };
        let view = NodeTaskView {
            task_id,
            batch_id: None,
            spoke_id: target.spoke_id.clone(),
            intent: FleetIntent::DesktopControl,
            origin,
            location,
            status: NodeTaskStatus::Running,
            instruction,
            summary: Some(summary),
            started_at_ms: now_ms,
            updated_at_ms: now_ms,
            latency_ms: None,
            target_display: Some(target.display_id),
            current_step,
            pending_consent: None,
            recent_steps,
        };

        let (control_handle, control_rx) = TaskControlChannel::pair(32);
        let entry = match entry {
            DesktopLoopEntry::Resume(cp) => {
                if !self.desktop_registry.complete_resume(
                    target.spoke_id.clone(),
                    task_id,
                    control_handle,
                ) {
                    self.finalize_cancelled_restored_checkpoint(
                        &target.spoke_id,
                        *cp,
                        Some(view),
                    );
                    return Err(format!(
                        "desktop task #{} on {} was cancelled while resuming",
                        task_id.0,
                        target.spoke_id.as_str()
                    ));
                }
                DesktopLoopEntry::Resume(cp)
            }
            DesktopLoopEntry::Fresh(goal) => {
                self.desktop_registry
                    .insert_control(target.spoke_id.clone(), task_id, control_handle);
                DesktopLoopEntry::Fresh(goal)
            }
        };
        update_snapshot_and_emit(
            &handle.snapshot_tx,
            &self.deps.events_tx,
            &self.desktop_registry,
            &target.spoke_id,
            &view,
            None,
        );

        let deps = Arc::clone(&self.deps);
        let desktop_registry = Arc::clone(&self.desktop_registry);
        let worker_snapshot_tx = handle.snapshot_tx.clone();
        let worker_cancels = Arc::clone(&handle.active_cancels);
        let initial_view = view.clone();
        let target_spoke = target.spoke_id.clone();

        let join = tokio::spawn(async move {
            let started = Instant::now();
            let vlm = match resolve_vlm_model(&deps).await {
                Ok(model) => model,
                Err(reason) => {
                    desktop_registry.remove_control(&target_spoke, task_id);
                    let mut failed = initial_view;
                    failed.status = NodeTaskStatus::Failed;
                    failed.summary = Some(deps.redactor.scrub(&reason));
                    failed.updated_at_ms = now_epoch_ms();
                    failed.latency_ms =
                        Some(u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX));
                    update_snapshot_and_emit(
                        &worker_snapshot_tx,
                        &deps.events_tx,
                        &desktop_registry,
                        &target_spoke,
                        &failed,
                        None,
                    );
                    return;
                }
            };

            let (progress_tx, mut progress_rx) = mpsc::channel::<LoopProgressEvent>(64);
            let prog_snapshot_tx = worker_snapshot_tx.clone();
            let prog_events_tx = deps.events_tx.clone();
            let prog_registry = Arc::clone(&desktop_registry);
            let prog_spoke = target_spoke.clone();
            let prog_redactor = deps.redactor.clone();
            let mut prog_view = initial_view.clone();
            let progress_task = tokio::spawn(async move {
                while let Some(ev) = progress_rx.recv().await {
                    apply_loop_progress_event(&mut prog_view, ev, &prog_redactor, started);
                    update_snapshot_and_emit(
                        &prog_snapshot_tx,
                        &prog_events_tx,
                        &prog_registry,
                        &prog_spoke,
                        &prog_view,
                        None,
                    );
                }
                prog_view
            });

            let loop_deps = ComputerUseDeps {
                executor,
                vlm,
                kill_switch: deps.kill_switch.clone(),
                redactor: deps.redactor.clone(),
                blocked_apps: BlockedAppSet::security_defaults(),
                policy_config: PolicyConfig::default(),
                config: ComputerUseConfig::default(),
                checkpoint_store: deps.checkpoint_store.clone(),
                control: control_rx,
                progress_tx: Some(progress_tx),
                clock: None,
            };

            let exit = match entry {
                DesktopLoopEntry::Fresh(goal) => {
                    ComputerUseLoop::new(task_id, target, goal, loop_deps)
                        .run()
                        .await
                }
                DesktopLoopEntry::Resume(cp) => {
                    ComputerUseLoop::resume_from_checkpoint(*cp, loop_deps)
                        .run()
                        .await
                }
            };

            desktop_registry.remove_control(&target_spoke, task_id);
            if let Ok(mut cancels) = worker_cancels.lock() {
                cancels.remove(&task_id);
            }

            let mut final_view = progress_task.await.unwrap_or(initial_view);
            apply_loop_exit(&mut final_view, &exit, &deps.redactor, started);
            update_snapshot_and_emit(
                &worker_snapshot_tx,
                &deps.events_tx,
                &desktop_registry,
                &target_spoke,
                &final_view,
                None,
            );
        });

        if let Ok(mut tasks) = self.desktop_tasks.lock() {
            tasks.retain(|h| !h.is_finished());
            tasks.push(join);
        }

        Ok(view)
    }

    pub fn start_desktop_task(
        &self,
        target: DesktopTarget,
        instruction: ScrubbedText,
        origin: TaskOrigin,
    ) -> Result<NodeTaskView, String> {
        if self.deps.kill_switch.is_halted() {
            return Err("fleet is halted; reset kill-switch before starting desktop tasks".to_string());
        }
        let (is_local, executor) = self.resolve_desktop_executor(&target)?;
        let task_id = self.alloc_task_id();
        self.spawn_desktop_loop(DesktopLoopLaunch {
            task_id,
            target,
            origin,
            is_local,
            executor,
            entry: DesktopLoopEntry::Fresh(instruction),
        })
    }

    fn finalize_cancelled_restored_checkpoint(
        &self,
        spoke_id: &SpokeId,
        mut cp: TaskCheckpoint,
        base_view: Option<NodeTaskView>,
    ) {
        let now_ms = now_epoch_ms();
        cp.status = NodeTaskStatus::Cancelled;
        cp.updated_at_ms = now_ms;
        let handle = self.ensure_worker(spoke_id.clone());
        let mut view = base_view
            .unwrap_or_else(|| self.view_for_restored_checkpoint(spoke_id, &cp, &handle));
        view.status = NodeTaskStatus::Cancelled;
        view.summary = Some(self.deps.redactor.scrub("cancelled by user"));
        view.pending_consent = None;
        view.updated_at_ms = now_ms;
        let inner = self.desktop_registry.lock();
        if let Some(store) = self.deps.checkpoint_store.as_ref() {
            let _ = store.save(&cp);
        }
        emit_with_inner_lock(
            &inner,
            &handle.snapshot_tx,
            &self.deps.events_tx,
            spoke_id,
            &view,
        );
    }

    fn finish_failed_resume(
        &self,
        spoke_id: &SpokeId,
        task_id: TaskId,
        checkpoint: TaskCheckpoint,
    ) {
        if !self
            .desktop_registry
            .release_failed_resume(spoke_id, task_id, checkpoint.clone())
        {
            self.finalize_cancelled_restored_checkpoint(spoke_id, checkpoint, None);
        }
    }

    pub fn resume_desktop_task(
        &self,
        spoke_id: &SpokeId,
        task_id: TaskId,
    ) -> Result<(), String> {
        if self.deps.kill_switch.is_halted() {
            return Err("fleet is halted; reset kill-switch before resuming".to_string());
        }
        let checkpoint = match self.desktop_registry.claim_resume(spoke_id, task_id) {
            ResumeClaim::ActiveControl(handle) => {
                return handle.try_send(TaskControlCmd::Resume).map_err(|err| {
                    format!("failed to resume desktop task #{}: {err}", task_id.0)
                });
            }
            ResumeClaim::AlreadyInflight => {
                return Err(format!(
                    "desktop task #{} resume already in progress",
                    task_id.0
                ));
            }
            ResumeClaim::Missing => {
                return Err(format!(
                    "no active desktop task #{} on {}",
                    task_id.0,
                    spoke_id.as_str()
                ));
            }
            ResumeClaim::Claimed(cp) => cp,
        };
        if self.deps.kill_switch.is_halted() {
            self.finish_failed_resume(spoke_id, task_id, checkpoint);
            return Err("fleet is halted; reset kill-switch before resuming".to_string());
        }
        let (is_local, executor) = match self.resolve_desktop_executor(&checkpoint.target) {
            Ok(resolved) => resolved,
            Err(err) => {
                self.finish_failed_resume(spoke_id, task_id, checkpoint);
                return Err(err);
            }
        };
        let target = checkpoint.target.clone();
        self.spawn_desktop_loop(DesktopLoopLaunch {
            task_id: checkpoint.task_id,
            target,
            origin: TaskOrigin::DeviceSheet,
            is_local,
            executor,
            entry: DesktopLoopEntry::Resume(Box::new(checkpoint)),
        })
        .map(|_| ())
    }

    pub fn steer_desktop_task(
        &self,
        spoke_id: &SpokeId,
        task_id: TaskId,
        correction: String,
    ) -> Result<(), String> {
        let existing_worker = self
            .workers
            .read()
            .ok()
            .and_then(|guard| guard.get(spoke_id).cloned());
        let handle = match existing_worker {
            Some(h) => h,
            None => self.ensure_worker(spoke_id.clone()),
        };
        let now_ms = now_epoch_ms();
        let scrubbed = self.deps.redactor.scrub(&correction);
        let key = (spoke_id.clone(), task_id);
        let mut inner = self.desktop_registry.lock();
        if let Some(ctrl) = inner.controls.get(&key).cloned() {
            drop(inner);
            return ctrl
                .try_send(TaskControlCmd::Steer { correction })
                .map_err(|err| format!("failed to steer desktop task #{}: {err}", task_id.0));
        }
        if inner.inflight_resumes.contains(&key) {
            return Err(format!(
                "desktop task #{} resume already in progress",
                task_id.0
            ));
        }
        let Some(current_cp) = inner.restored.get(&key) else {
            return Err(format!(
                "no active desktop task #{} on {}",
                task_id.0,
                spoke_id.as_str()
            ));
        };
        let mut candidate = current_cp.clone();
        candidate.corrections.push(TaskCorrection {
            text: scrubbed,
            at_ms: now_ms,
        });
        candidate.updated_at_ms = now_ms;
        if let Some(store) = self.deps.checkpoint_store.as_ref() {
            store
                .save(&candidate)
                .map_err(|err| format!("failed to persist steered checkpoint: {err}"))?;
        }
        inner.restored.insert(key, candidate.clone());
        let mut view = self.view_for_restored_checkpoint(spoke_id, &candidate, &handle);
        view.updated_at_ms = now_ms;
        view.summary = Some(self.deps.redactor.scrub("steered restored checkpoint"));
        emit_with_inner_lock(
            &inner,
            &handle.snapshot_tx,
            &self.deps.events_tx,
            spoke_id,
            &view,
        );
        Ok(())
    }

    fn view_for_restored_checkpoint(
        &self,
        spoke_id: &SpokeId,
        cp: &TaskCheckpoint,
        handle: &NodeWorkerHandle,
    ) -> NodeTaskView {
        if let Some(existing) = handle
            .snapshot_rx
            .borrow()
            .recent_tasks
            .iter()
            .find(|t| t.task_id == cp.task_id)
            .cloned()
        {
            return existing;
        }
        let location = if *spoke_id == self.deps.local_spoke_id {
            TaskExecutionLocation::LocalBrain
        } else {
            TaskExecutionLocation::RemoteMesh
        };
        let current_step = cp
            .completed_steps
            .last()
            .map(|s| s.step_idx.saturating_add(1));
        let mut recent_steps = cp.completed_steps.clone();
        if recent_steps.len() > MAX_RECENT_DESKTOP_STEPS {
            let drop_count = recent_steps.len() - MAX_RECENT_DESKTOP_STEPS;
            recent_steps.drain(..drop_count);
        }
        NodeTaskView {
            task_id: cp.task_id,
            batch_id: None,
            spoke_id: spoke_id.clone(),
            intent: FleetIntent::DesktopControl,
            origin: TaskOrigin::DeviceSheet,
            location,
            status: cp.status,
            instruction: cp.goal.clone(),
            summary: Some(self.deps.redactor.scrub("restored paused checkpoint")),
            started_at_ms: cp.updated_at_ms,
            updated_at_ms: cp.updated_at_ms,
            latency_ms: None,
            target_display: Some(cp.target.display_id),
            current_step,
            pending_consent: None,
            recent_steps,
        }
    }

    pub fn send_desktop_control(
        &self,
        spoke_id: &SpokeId,
        task_id: TaskId,
        cmd: TaskControlCmd,
    ) -> bool {
        let Some(handle) = self.desktop_registry.get_control(spoke_id, task_id) else {
            return false;
        };
        handle.try_send(cmd).is_ok()
    }

    pub fn notify_user_takeover(&self, spoke_id: &SpokeId) {
        for handle in self.desktop_registry.controls_for_spoke(spoke_id) {
            let _ = handle.try_send(TaskControlCmd::UserTakeover);
        }
    }

    pub fn active_desktop_task(&self) -> Option<(SpokeId, TaskId)> {
        self.desktop_registry.latest_control_key()
    }

    pub async fn clear_overlays(
        &self,
        spoke_id: &SpokeId,
        display_id: Option<DisplayId>,
    ) -> Result<(), String> {
        let reg = self.deps.registry.snapshot();
        let Some(detail) = reg.details.get(spoke_id.as_str()) else {
            return Err(format!("unknown spoke {}", spoke_id.as_str()));
        };
        let Some(boot_id) = detail.session_boot_id.clone() else {
            return Err(format!(
                "missing sessionBootId for spoke {}",
                spoke_id.as_str()
            ));
        };
        let target_display = display_id
            .or_else(|| detail.displays.first().map(|d| d.display_id))
            .unwrap_or(DisplayId(0));
        let target = DesktopTarget::new(spoke_id.clone(), target_display, boot_id);
        let command = match display_id {
            Some(id) => OverlayCommand::ClearDisplay { display_id: id },
            None => OverlayCommand::ClearAll,
        };
        let executor: Arc<dyn DesktopExecutor> = if *spoke_id == self.deps.local_spoke_id {
            let Some(session) = self.deps.local_desktop_session.clone() else {
                return Err("local desktop session unavailable".to_string());
            };
            Arc::new(LocalDesktopExecutor::new(session))
        } else {
            let Some(mesh) = self.deps.mesh_handle.as_ref().and_then(Weak::upgrade) else {
                return Err("mesh server disabled".to_string());
            };
            if !mesh.is_peer_connected(spoke_id) {
                return Err(format!("spoke {} is offline", spoke_id.as_str()));
            }
            Arc::new(MeshDesktopExecutor::new(
                mesh,
                spoke_id.clone(),
                self.deps.remote_task_timeout,
                Arc::new(self.deps.redactor.clone()),
            ))
        };
        executor
            .update_overlay(&target, command)
            .await
            .map_err(|err| err.to_string())
    }

    pub fn cancel(&self, spoke_id: &SpokeId, task_id: TaskId) -> bool {
        let existing_worker = self
            .workers
            .read()
            .ok()
            .and_then(|guard| guard.get(spoke_id).cloned());
        let key = (spoke_id.clone(), task_id);
        let (desktop_signalled, restored_cancelled) = {
            let mut inner = self.desktop_registry.lock();
            if let Some(ctrl) = inner.controls.get(&key).cloned() {
                drop(inner);
                ctrl.cancel();
                (true, false)
            } else if let Some(mut cp) = inner.restored.remove(&key) {
                inner.inflight_resumes.remove(&key);
                let now_ms = now_epoch_ms();
                cp.status = NodeTaskStatus::Cancelled;
                cp.updated_at_ms = now_ms;
                if let Some(store) = self.deps.checkpoint_store.as_ref() {
                    let _ = store.save(&cp);
                }
                if let Some(ref worker) = existing_worker {
                    let mut view = self.view_for_restored_checkpoint(spoke_id, &cp, worker);
                    view.status = NodeTaskStatus::Cancelled;
                    view.summary = Some(self.deps.redactor.scrub("cancelled by user"));
                    view.pending_consent = None;
                    view.updated_at_ms = now_ms;
                    emit_with_inner_lock(
                        &inner,
                        &worker.snapshot_tx,
                        &self.deps.events_tx,
                        spoke_id,
                        &view,
                    );
                }
                (false, true)
            } else if inner.inflight_resumes.remove(&key) {
                (false, true)
            } else {
                (false, false)
            }
        };

        let local_signalled = existing_worker
            .and_then(|h| {
                h.active_cancels
                    .lock()
                    .ok()
                    .and_then(|guard| guard.get(&task_id).cloned())
            })
            .is_some_and(|tx| tx.send(true).is_ok());

        let remote_signalled = if *spoke_id != self.deps.local_spoke_id {
            self.deps
                .mesh_handle
                .as_ref()
                .and_then(Weak::upgrade)
                .is_some_and(|mesh| mesh.cancel_task(spoke_id, task_id, "cancelled by user"))
        } else {
            false
        };

        desktop_signalled || restored_cancelled || local_signalled || remote_signalled
    }

    pub fn halt_all(&self, epoch: u64) {
        let _ = self.halt_tx.send(epoch);
        if let Some(session) = &self.deps.local_desktop_session {
            let _ = session.release_all_held_now();
        }
        for handle in self.desktop_registry.all_controls() {
            handle.halt();
        }
        let handles: Vec<(SpokeId, NodeWorkerHandle)> = self
            .workers
            .read()
            .map(|guard| {
                guard
                    .iter()
                    .map(|(id, h)| (id.clone(), h.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (spoke_id, handle) in handles {
            let task_ids: Vec<TaskId> = handle
                .active_cancels
                .lock()
                .map(|cancels| cancels.keys().copied().collect())
                .unwrap_or_default();
            if spoke_id != self.deps.local_spoke_id {
                if let Some(mesh) = self.deps.mesh_handle.as_ref().and_then(Weak::upgrade) {
                    for task_id in task_ids {
                        let _ = mesh.cancel_task(&spoke_id, task_id, "halted");
                    }
                }
            }
        }
    }

    pub fn summary_for(&self, spoke_id: &SpokeId) -> NodeEvaristoSummary {
        self.workers
            .read()
            .ok()
            .and_then(|guard| guard.get(spoke_id).map(|h| h.snapshot_rx.borrow().summary.clone()))
            .unwrap_or_default()
    }

    pub fn recent_tasks_for(&self, spoke_id: &SpokeId) -> Vec<NodeTaskView> {
        self.workers
            .read()
            .ok()
            .and_then(|guard| {
                guard
                    .get(spoke_id)
                    .map(|h| h.snapshot_rx.borrow().recent_tasks.iter().cloned().collect())
            })
            .unwrap_or_default()
    }

    pub async fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(session) = &self.deps.local_desktop_session {
            let _ = session.release_all_held_now();
        }
        for handle in self.desktop_registry.all_controls() {
            handle.cancel();
        }
        let desktop_joins: Vec<tokio::task::JoinHandle<()>> = self
            .desktop_tasks
            .lock()
            .map(|mut list| std::mem::take(&mut *list))
            .unwrap_or_default();
        for task in desktop_joins {
            let abort_handle = task.abort_handle();
            if tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .is_err()
            {
                abort_handle.abort();
            }
        }
        let handles: Vec<NodeWorkerHandle> = self
            .workers
            .read()
            .map(|guard| guard.values().cloned().collect())
            .unwrap_or_default();
        for handle in &handles {
            if let Ok(cancels) = handle.active_cancels.lock() {
                for tx in cancels.values() {
                    let _ = tx.send(true);
                }
            }
            let _ = handle.cmd_tx.try_send(WorkerCmd::Shutdown);
        }
        for handle in handles {
            let join = handle
                .task_handle
                .lock()
                .ok()
                .and_then(|mut slot| slot.take());
            if let Some(task) = join {
                let abort_handle = task.abort_handle();
                if tokio::time::timeout(Duration::from_secs(2), task)
                    .await
                    .is_err()
                {
                    abort_handle.abort();
                }
            }
        }
        let mut vlm_slot = self.deps.vlm_client_slot.lock().await;
        vlm_slot.take();
    }
}

fn spawn_node_worker(
    spoke_id: SpokeId,
    deps: Arc<WorkerExecutionDeps>,
    desktop_registry: Arc<DesktopTaskRegistry>,
    mut halt_rx: watch::Receiver<u64>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> NodeWorkerHandle {
    let (cmd_tx, mut cmd_rx) = mpsc::channel(WORKER_MAILBOX_CAPACITY);
    let (snapshot_tx, snapshot_rx) = watch::channel(Arc::new(NodeWorkerSnapshot::default()));
    let active_cancels: Arc<Mutex<BTreeMap<TaskId, watch::Sender<bool>>>> =
        Arc::new(Mutex::new(BTreeMap::new()));
    let task_handle_slot: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>> =
        Arc::new(Mutex::new(None));

    let cancels_for_task = Arc::clone(&active_cancels);
    let tx_for_task = snapshot_tx.clone();
    let worker_spoke = spoke_id.clone();

    let join = tokio::spawn(async move {
        let emit_target = WorkerEmitTarget {
            cancels: &cancels_for_task,
            snapshot_tx: &tx_for_task,
            events_tx: &deps.events_tx,
            desktop_registry: &desktop_registry,
            spoke_id: &worker_spoke,
        };
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            let cmd = tokio::select! {
                biased;
                _ = wait_for_cancel(&mut shutdown_rx) => break,
                maybe_cmd = cmd_rx.recv() => match maybe_cmd {
                    Some(cmd) => cmd,
                    None => break,
                },
            };
            let WorkerRunJob {
                spec,
                mut view,
                mut cancel_rx,
            } = match cmd {
                WorkerCmd::Run(job) => *job,
                WorkerCmd::Shutdown => break,
            };

            let started = Instant::now();
            if *shutdown_rx.borrow() {
                finish_task(
                    &emit_target,
                    &mut view,
                    NodeTaskStatus::Cancelled,
                    Some(deps.redactor.scrub("worker shutting down")),
                    None,
                    started,
                );
                break;
            }
            if deps.kill_switch.is_halted() {
                finish_task(
                    &emit_target,
                    &mut view,
                    NodeTaskStatus::Halted,
                    Some(deps.redactor.scrub("halted by kill switch")),
                    None,
                    started,
                );
                continue;
            }
            if *cancel_rx.borrow() {
                finish_task(
                    &emit_target,
                    &mut view,
                    NodeTaskStatus::Cancelled,
                    Some(deps.redactor.scrub("cancelled")),
                    None,
                    started,
                );
                continue;
            }

            view.status = NodeTaskStatus::Running;
            view.updated_at_ms = now_epoch_ms();
            update_snapshot_and_emit(
                &tx_for_task,
                &deps.events_tx,
                &desktop_registry,
                &worker_spoke,
                &view,
                None,
            );

            let (status, summary, verdict) = if spec.spoke_id == deps.local_spoke_id {
                execute_local_task(&deps, &spec, &mut cancel_rx, &mut halt_rx).await
            } else {
                execute_remote_task(&deps, &spec, &mut cancel_rx, &mut halt_rx).await
            };

            finish_task(&emit_target, &mut view, status, summary, verdict, started);
        }
    });

    if let Ok(mut slot) = task_handle_slot.lock() {
        *slot = Some(join);
    }

    NodeWorkerHandle {
        cmd_tx,
        snapshot_tx,
        snapshot_rx,
        active_cancels,
        task_handle: task_handle_slot,
    }
}

struct WorkerEmitTarget<'a> {
    cancels: &'a Mutex<BTreeMap<TaskId, watch::Sender<bool>>>,
    snapshot_tx: &'a watch::Sender<Arc<NodeWorkerSnapshot>>,
    events_tx: &'a broadcast::Sender<UiEvent>,
    desktop_registry: &'a DesktopTaskRegistry,
    spoke_id: &'a SpokeId,
}

fn finish_task(
    target: &WorkerEmitTarget<'_>,
    view: &mut NodeTaskView,
    status: NodeTaskStatus,
    summary: Option<ScrubbedText>,
    verdict: Option<ScreenTriageView>,
    started: Instant,
) {
    if let Ok(mut guard) = target.cancels.lock() {
        guard.remove(&view.task_id);
    }
    view.status = status;
    view.summary = summary;
    view.updated_at_ms = now_epoch_ms();
    view.latency_ms = Some(u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX));
    update_snapshot_and_emit(
        target.snapshot_tx,
        target.events_tx,
        target.desktop_registry,
        target.spoke_id,
        view,
        verdict,
    );
}

fn insert_recent_task_and_recompute_summary(
    next_snapshot: &mut NodeWorkerSnapshot,
    updated_task: &NodeTaskView,
    actionable_paused: &BTreeSet<TaskId>,
    verdict: Option<ScreenTriageView>,
) -> NodeEvaristoSummary {
    if let Some(pos) = next_snapshot
        .recent_tasks
        .iter()
        .position(|t| t.task_id == updated_task.task_id)
    {
        next_snapshot.recent_tasks.remove(pos);
    }
    next_snapshot.recent_tasks.push_front(updated_task.clone());
    while next_snapshot.recent_tasks.len() > MAX_RECENT_NODE_TASKS {
        next_snapshot.recent_tasks.pop_back();
    }

    let queued_count = next_snapshot
        .recent_tasks
        .iter()
        .filter(|t| t.status == NodeTaskStatus::Queued)
        .count();
    let active_task = next_snapshot
        .recent_tasks
        .iter()
        .find(|t| match t.status {
            NodeTaskStatus::Running | NodeTaskStatus::AwaitingConsent => true,
            NodeTaskStatus::Paused | NodeTaskStatus::PausedByUserTakeover => {
                actionable_paused.contains(&t.task_id)
            }
            _ => false,
        })
        .cloned()
        .or_else(|| {
            next_snapshot
                .recent_tasks
                .iter()
                .find(|t| t.status == NodeTaskStatus::Queued)
                .cloned()
        });
    let last_completed_task = next_snapshot
        .recent_tasks
        .iter()
        .find(|t| t.status.is_terminal())
        .cloned();
    let last_screen_verdict =
        verdict.or_else(|| next_snapshot.summary.last_screen_verdict.clone());

    let summary = NodeEvaristoSummary {
        busy: active_task.is_some(),
        queued_count: u16::try_from(queued_count).unwrap_or(u16::MAX),
        active_task,
        last_completed_task,
        last_screen_verdict,
    };
    next_snapshot.summary = summary.clone();
    summary
}

fn emit_with_inner_lock(
    inner: &DesktopTaskRegistryInner,
    snapshot_tx: &watch::Sender<Arc<NodeWorkerSnapshot>>,
    events_tx: &broadcast::Sender<UiEvent>,
    spoke_id: &SpokeId,
    updated_task: &NodeTaskView,
) {
    let actionable = DesktopTaskRegistry::actionable_ids_in_inner(inner, spoke_id);
    let mut emitted_summary = None;
    snapshot_tx.send_modify(|arc| {
        let next_snapshot = Arc::make_mut(arc);
        emitted_summary = Some(insert_recent_task_and_recompute_summary(
            next_snapshot,
            updated_task,
            &actionable,
            None,
        ));
    });
    if let Some(summary) = emitted_summary {
        let _ = events_tx.send(UiEvent::NodeTaskUpdated {
            spoke_id: spoke_id.clone(),
            summary: Box::new(summary),
            task: updated_task.clone(),
        });
    }
}

fn update_snapshot_and_emit(
    snapshot_tx: &watch::Sender<Arc<NodeWorkerSnapshot>>,
    events_tx: &broadcast::Sender<UiEvent>,
    desktop_registry: &DesktopTaskRegistry,
    spoke_id: &SpokeId,
    updated_task: &NodeTaskView,
    verdict: Option<ScreenTriageView>,
) {
    let actionable = desktop_registry.actionable_task_ids_for(spoke_id);
    let mut emitted_summary = None;
    snapshot_tx.send_modify(|arc| {
        let next_snapshot = Arc::make_mut(arc);
        emitted_summary = Some(insert_recent_task_and_recompute_summary(
            next_snapshot,
            updated_task,
            &actionable,
            verdict,
        ));
    });

    if let Some(summary) = emitted_summary {
        let _ = events_tx.send(UiEvent::NodeTaskUpdated {
            spoke_id: spoke_id.clone(),
            summary: Box::new(summary),
            task: updated_task.clone(),
        });
    }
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

async fn execute_local_task(
    deps: &WorkerExecutionDeps,
    spec: &NodeTaskSpec,
    cancel_rx: &mut watch::Receiver<bool>,
    halt_rx: &mut watch::Receiver<u64>,
) -> (NodeTaskStatus, Option<ScrubbedText>, Option<ScreenTriageView>) {
    match spec.intent {
        FleetIntent::FocusNode => {
            if let Some(devices) = deps.registry.focus_node(spec.spoke_id.clone()).await {
                let _ = deps.events_tx.send(UiEvent::LibraryUpdated { devices });
                (
                    NodeTaskStatus::Succeeded,
                    Some(deps.redactor.scrub(&format!("focused {}", spec.spoke_id.as_str()))),
                    None,
                )
            } else {
                (
                    NodeTaskStatus::Failed,
                    Some(deps.redactor.scrub(&format!("unknown node {}", spec.spoke_id.as_str()))),
                    None,
                )
            }
        }
        FleetIntent::SyncGit => (
            NodeTaskStatus::Failed,
            Some(deps.redactor.scrub("sync_git:not_implemented")),
            None,
        ),
        FleetIntent::HaltAutomation => (
            NodeTaskStatus::Halted,
            Some(deps.redactor.scrub("halt_automation")),
            None,
        ),
        FleetIntent::ScreenTriageActionable => {
            let fut = deps.screen_watcher.triage_once_for_spoke(Some(&spec.spoke_id));
            tokio::select! {
                biased;
                _ = wait_for_halt(halt_rx, &deps.kill_switch) => (
                    NodeTaskStatus::Halted,
                    Some(deps.redactor.scrub("halted by kill switch")),
                    None,
                ),
                _ = wait_for_cancel(cancel_rx) => (
                    NodeTaskStatus::Cancelled,
                    Some(deps.redactor.scrub("cancelled")),
                    None,
                ),
                status = fut => {
                    let verdict = status.last_verdict.clone();
                    let _ = deps.events_tx.send(UiEvent::ScreenWatcherUpdated { status: status.clone() });
                    if let Some(err) = status.last_error {
                        (NodeTaskStatus::Failed, Some(err), verdict)
                    } else if let Some(ref v) = verdict {
                        let label = if v.blocked_by_privacy {
                            "screen_triage:blocked_by_privacy".to_string()
                        } else if v.actionable {
                            format!(
                                "screen_triage:{}:{}",
                                v.recommended_action.as_str(),
                                v.urgency_score
                            )
                        } else {
                            "screen_triage:clear".to_string()
                        };
                        (NodeTaskStatus::Succeeded, Some(deps.redactor.scrub(&label)), verdict)
                    } else {
                        (
                            NodeTaskStatus::Succeeded,
                            Some(deps.redactor.scrub("screen_triage:no_verdict")),
                            None,
                        )
                    }
                }
            }
        }
        FleetIntent::DesktopControl => (
            NodeTaskStatus::Failed,
            Some(deps.redactor.scrub("desktop_control not implemented")),
            None,
        ),
        FleetIntent::CheckTests | FleetIntent::InspectLogs | FleetIntent::StatusSummary => {
            let Some(orca) = &deps.orca_provider else {
                let text = format!(
                    "{}: local brain {} online",
                    spec.intent.as_str(),
                    spec.spoke_id.as_str()
                );
                return (
                    NodeTaskStatus::Succeeded,
                    Some(deps.redactor.scrub(&text)),
                    None,
                );
            };
            let fut = orca.execute_intent(spec.intent, Some(&spec.spoke_id), &spec.instruction);
            tokio::select! {
                biased;
                _ = wait_for_halt(halt_rx, &deps.kill_switch) => (
                    NodeTaskStatus::Halted,
                    Some(deps.redactor.scrub("halted by kill switch")),
                    None,
                ),
                _ = wait_for_cancel(cancel_rx) => (
                    NodeTaskStatus::Cancelled,
                    Some(deps.redactor.scrub("cancelled")),
                    None,
                ),
                res = fut => match res {
                    Ok(summary) => (NodeTaskStatus::Succeeded, Some(summary), None),
                    Err(err) => {
                        let scrubbed = deps.redactor.scrub(&err.to_string());
                        if spec.intent == FleetIntent::StatusSummary {
                            let fallback = format!(
                                "status_summary: local brain {} ready ({})",
                                spec.spoke_id.as_str(),
                                scrubbed.as_str()
                            );
                            (
                                NodeTaskStatus::Succeeded,
                                Some(deps.redactor.scrub(&fallback)),
                                None,
                            )
                        } else {
                            (NodeTaskStatus::Failed, Some(scrubbed), None)
                        }
                    }
                },
            }
        }
    }
}

async fn execute_remote_task(
    deps: &WorkerExecutionDeps,
    spec: &NodeTaskSpec,
    cancel_rx: &mut watch::Receiver<bool>,
    halt_rx: &mut watch::Receiver<u64>,
) -> (NodeTaskStatus, Option<ScrubbedText>, Option<ScreenTriageView>) {
    let Some(mesh) = deps.mesh_handle.as_ref().and_then(Weak::upgrade) else {
        return (
            NodeTaskStatus::Failed,
            Some(deps.redactor.scrub("spoke offline (mesh disabled)")),
            None,
        );
    };
    if !mesh.is_peer_connected(&spec.spoke_id) {
        return (
            NodeTaskStatus::Failed,
            Some(deps.redactor.scrub("spoke offline")),
            None,
        );
    }

    let state_prefix = format!(
        "autarky-one fleet={} spoke={}",
        deps.fleet_id.as_str(),
        spec.spoke_id.as_str()
    );
    let request = match spec.intent {
        FleetIntent::ScreenTriageActionable => RemoteTaskRequest::CaptureScreenForTriage,
        FleetIntent::HaltAutomation => {
            return (
                NodeTaskStatus::Halted,
                Some(deps.redactor.scrub("halt_automation")),
                None,
            );
        }
        other => RemoteTaskRequest::ExecuteIntent {
            intent: other,
            instruction: spec.instruction.as_str().to_string(),
        },
    };

    let dispatch_fut = mesh.dispatch_task(
        &spec.spoke_id,
        spec.task_id,
        request,
        None,
        deps.remote_task_timeout,
    );

    let outcome = tokio::select! {
        biased;
        _ = wait_for_halt(halt_rx, &deps.kill_switch) => {
            let _ = mesh.cancel_task(&spec.spoke_id, spec.task_id, "halted");
            return (
                NodeTaskStatus::Halted,
                Some(deps.redactor.scrub("halted by kill switch")),
                None,
            );
        }
        _ = wait_for_cancel(cancel_rx) => {
            let _ = mesh.cancel_task(&spec.spoke_id, spec.task_id, "cancelled");
            return (
                NodeTaskStatus::Cancelled,
                Some(deps.redactor.scrub("cancelled")),
                None,
            );
        }
        res = dispatch_fut => res,
    };

    match outcome {
        Ok(RemoteTaskOutcome::Summary { text, .. }) => (
            NodeTaskStatus::Succeeded,
            Some(deps.redactor.scrub(&text)),
            None,
        ),
        Ok(RemoteTaskOutcome::Unsupported { reason }) => (
            NodeTaskStatus::Failed,
            Some(deps.redactor.scrub(&format!("unsupported: {reason}"))),
            None,
        ),
        Ok(RemoteTaskOutcome::Failed { error }) => (
            NodeTaskStatus::Failed,
            Some(deps.redactor.scrub(&error)),
            None,
        ),
        Ok(RemoteTaskOutcome::Cancelled) => (
            NodeTaskStatus::Cancelled,
            Some(deps.redactor.scrub("cancelled")),
            None,
        ),
        Ok(RemoteTaskOutcome::Halted) => (
            NodeTaskStatus::Halted,
            Some(deps.redactor.scrub("halted by kill switch")),
            None,
        ),
        Ok(RemoteTaskOutcome::ScreenBlocked {
            app_name,
            matched_rule: _,
            captured_at_ms,
        }) => {
            let verdict = blocked_privacy_verdict(&app_name, captured_at_ms, &deps.redactor)
                .with_spoke_id(Some(spec.spoke_id.clone()));
            let status = deps
                .screen_watcher
                .record_remote_privacy_block(verdict.clone())
                .await;
            let _ = deps.events_tx.send(UiEvent::ScreenWatcherUpdated { status });
            (
                NodeTaskStatus::Succeeded,
                Some(deps.redactor.scrub("screen_triage:blocked_by_privacy")),
                Some(verdict),
            )
        }
        Ok(RemoteTaskOutcome::ScreenCaptured {
            app_name,
            bundle_id,
            window_title,
            width,
            height,
            jpeg_bytes,
            frame_sha256: _,
            captured_at_ms,
        }) => {
            if BlockedAppSet::security_defaults().matches_window_with_bundle(
                &app_name,
                bundle_id.as_deref(),
                &window_title,
            ) {
                let verdict = blocked_privacy_verdict(&app_name, captured_at_ms, &deps.redactor)
                    .with_spoke_id(Some(spec.spoke_id.clone()));
                let status = deps
                    .screen_watcher
                    .record_remote_privacy_block(verdict.clone())
                    .await;
                let _ = deps.events_tx.send(UiEvent::ScreenWatcherUpdated { status });
                return (
                    NodeTaskStatus::Succeeded,
                    Some(deps.redactor.scrub("screen_triage:blocked_by_privacy")),
                    Some(verdict),
                );
            }
            let audit = autarky_core::CaptureAuditInput {
                active_process: &app_name,
                active_bundle_id: bundle_id.as_deref(),
                active_window_title: &window_title,
                private_browsing: false,
                visible_windows: &[],
                transform: None,
                redacted_regions: &[],
                budget: autarky_core::FrameBudget::TriageOverview,
            };
            match deps.redactor.redact_window_capture(
                &audit,
                width,
                height,
                jpeg_bytes,
                captured_at_ms,
            ) {
                CaptureRedactionOutcome::Blocked { .. } => {
                    let verdict = blocked_privacy_verdict(&app_name, captured_at_ms, &deps.redactor)
                        .with_spoke_id(Some(spec.spoke_id.clone()));
                    let status = deps
                        .screen_watcher
                        .record_remote_privacy_block(verdict.clone())
                        .await;
                    let _ = deps.events_tx.send(UiEvent::ScreenWatcherUpdated { status });
                    (
                        NodeTaskStatus::Succeeded,
                        Some(deps.redactor.scrub("screen_triage:blocked_by_privacy")),
                        Some(verdict),
                    )
                }
                CaptureRedactionOutcome::RejectedOversized { width, height } => (
                    NodeTaskStatus::Failed,
                    Some(
                        deps.redactor
                            .scrub(&format!("remote frame {width}x{height} exceeds limit")),
                    ),
                    None,
                ),
                CaptureRedactionOutcome::Allowed(frame) => {
                    let triage_fut = deps
                        .screen_watcher
                        .triage_remote_frame(&spec.spoke_id, &app_name, frame, &state_prefix);
                    let status = tokio::select! {
                        biased;
                        _ = wait_for_halt(halt_rx, &deps.kill_switch) => {
                            return (
                                NodeTaskStatus::Halted,
                                Some(deps.redactor.scrub("halted by kill switch")),
                                None,
                            );
                        }
                        _ = wait_for_cancel(cancel_rx) => {
                            return (
                                NodeTaskStatus::Cancelled,
                                Some(deps.redactor.scrub("cancelled")),
                                None,
                            );
                        }
                        status = triage_fut => status,
                    };
                    let verdict = status.last_verdict.clone();
                    let _ = deps
                        .events_tx
                        .send(UiEvent::ScreenWatcherUpdated { status: status.clone() });
                    if let Some(err) = status.last_error {
                        (NodeTaskStatus::Failed, Some(err), verdict)
                    } else if let Some(ref v) = verdict {
                        let label = if v.actionable {
                            format!(
                                "screen_triage:{}:{}",
                                v.recommended_action.as_str(),
                                v.urgency_score
                            )
                        } else {
                            "screen_triage:clear".to_string()
                        };
                        (
                            NodeTaskStatus::Succeeded,
                            Some(deps.redactor.scrub(&label)),
                            verdict,
                        )
                    } else {
                        (
                            NodeTaskStatus::Succeeded,
                            Some(deps.redactor.scrub("screen_triage:no_verdict")),
                            None,
                        )
                    }
                }
            }
        }
        Err(MeshError::PeerDisconnected(_)) => (
            NodeTaskStatus::Failed,
            Some(deps.redactor.scrub("spoke offline")),
            None,
        ),
        Err(MeshError::TaskTimeout(_, dur)) => (
            NodeTaskStatus::Failed,
            Some(deps.redactor.scrub(&format!("remote task timed out after {dur:?}"))),
            None,
        ),
        Err(err) => (
            NodeTaskStatus::Failed,
            Some(deps.redactor.scrub(&err.to_string())),
            None,
        ),
        Ok(
            RemoteTaskOutcome::CapabilitiesProbed { .. }
            | RemoteTaskOutcome::DesktopObserved { .. }
            | RemoteTaskOutcome::FocusInspected { .. }
            | RemoteTaskOutcome::DesktopActionCompleted { .. }
            | RemoteTaskOutcome::OverlayUpdated,
        ) => (
            NodeTaskStatus::Failed,
            Some(deps.redactor.scrub("desktop rpc handled by desktop executor")),
            None,
        ),
    }
}

#[derive(Clone)]
pub struct FleetDispatcher {
    local_spoke_id: SpokeId,
    next_batch_id: Arc<AtomicU64>,
    kill_switch: KillSwitchLatch,
    registry: FleetRegistryActor,
    workers: NodeWorkerPool,
    screen_watcher: ScreenWatcherActor,
    decisions: Option<Arc<DecisionEngine>>,
    mesh_handle: Option<Weak<MeshServerHandle>>,
    redactor: SecretRedactor,
}

impl FleetDispatcher {
    pub(crate) fn new(
        deps: Arc<WorkerExecutionDeps>,
        workers: NodeWorkerPool,
        decisions: Option<Arc<DecisionEngine>>,
    ) -> Self {
        Self {
            local_spoke_id: deps.local_spoke_id.clone(),
            next_batch_id: Arc::new(AtomicU64::new(1)),
            kill_switch: deps.kill_switch.clone(),
            registry: deps.registry.clone(),
            workers,
            screen_watcher: deps.screen_watcher.clone(),
            decisions,
            mesh_handle: deps.mesh_handle.clone(),
            redactor: deps.redactor.clone(),
        }
    }

    pub async fn submit_utterance(
        &self,
        scrubbed: &ScrubbedText,
        target_spoke: Option<SpokeId>,
        origin: TaskOrigin,
    ) -> (String, Vec<UiEvent>) {
        let roster = self.registry.snapshot().roster.clone();
        let batch: FleetDecisionBatch = match &self.decisions {
            Some(engine) => match engine
                .decide_batch(scrubbed, &roster, target_spoke.as_ref())
                .await
            {
                Ok(batch) => batch,
                Err(_) => return ("decision_unavailable".to_string(), Vec::new()),
            },
            None => {
                let plan = plan_utterance(scrubbed, &roster, target_spoke.as_ref());
                quick_rule_decide(&plan)
            }
        };

        let is_halt = batch.clauses.iter().any(|c| {
            matches!(
                c,
                ClauseDecision::Execute {
                    intent: FleetIntent::HaltAutomation,
                    ..
                }
            )
        });
        if is_halt {
            let source = match origin {
                TaskOrigin::Voice => HaltSource::VoiceCommand,
                _ => HaltSource::UiButton,
            };
            return ("halt_automation".to_string(), self.execute_halt(source).await);
        }

        if self.kill_switch.is_halted() {
            return (
                "halted".to_string(),
                vec![UiEvent::Error {
                    message: self
                        .redactor
                        .scrub("fleet is halted; reset kill-switch to run tasks"),
                }],
            );
        }

        let batch_id = BatchId(self.next_batch_id.fetch_add(1, Ordering::Relaxed));
        let mut specs = Vec::new();
        let mut target_spokes: Vec<SpokeId> = Vec::new();
        let mut error_events: Vec<UiEvent> = Vec::new();

        for clause in &batch.clauses {
            if let ClauseDecision::Execute {
                intent,
                targets,
                clause_text,
                ..
            } = clause
            {
                if *intent == FleetIntent::DesktopControl {
                    error_events.push(UiEvent::Error {
                        message: self.redactor.scrub(
                            "desktop control requires explicit online node, display, and sessionBootId selection",
                        ),
                    });
                    continue;
                }
                let effective_targets = if targets.is_empty() {
                    if let Some(ref pinned) = target_spoke {
                        vec![pinned.clone()]
                    } else {
                        vec![self.local_spoke_id.clone()]
                    }
                } else {
                    targets.clone()
                };
                let instruction = self.redactor.scrub(clause_text);
                for spoke_id in effective_targets {
                    if !target_spokes.contains(&spoke_id) {
                        target_spokes.push(spoke_id.clone());
                    }
                    specs.push(NodeTaskSpec {
                        task_id: self.workers.alloc_task_id(),
                        batch_id: Some(batch_id),
                        spoke_id,
                        intent: *intent,
                        origin,
                        source: batch.source,
                        instruction: instruction.clone(),
                    });
                }
            }
        }

        if !specs.is_empty() {
            let count = specs.len();
            let focus_sheet = batch
                .focus_sheet
                .clone()
                .or_else(|| target_spokes.first().cloned());
            let mut emitted = vec![UiEvent::FleetDispatchPlanned {
                batch_id,
                source: batch.source,
                target_spokes,
                focus_sheet,
            }];
            emitted.extend(error_events);
            self.workers.dispatch_batch(specs);
            return (format!("dispatched:{count}"), emitted);
        }

        if !error_events.is_empty() {
            return ("clarify_desktop_target".to_string(), error_events);
        }

        if let Some(candidates) = batch.clauses.iter().find_map(|c| match c {
            ClauseDecision::Clarify { candidates, .. } => Some(candidates),
            _ => None,
        }) {
            return (format!("clarify:{candidates:?}"), Vec::new());
        }
        if batch
            .clauses
            .iter()
            .any(|c| matches!(c, ClauseDecision::Abstain { .. }))
        {
            return ("abstain".to_string(), Vec::new());
        }
        ("broadcast_queued".to_string(), Vec::new())
    }

    pub async fn dispatch_direct(
        &self,
        spoke_id: Option<SpokeId>,
        intent: FleetIntent,
        instruction: Option<String>,
        origin: TaskOrigin,
    ) -> Vec<UiEvent> {
        if intent == FleetIntent::HaltAutomation {
            let source = match origin {
                TaskOrigin::Voice => HaltSource::VoiceCommand,
                _ => HaltSource::UiButton,
            };
            return self.execute_halt(source).await;
        }
        if self.kill_switch.is_halted() {
            return vec![UiEvent::Error {
                message: self
                    .redactor
                    .scrub("fleet is halted; reset kill-switch to run tasks"),
            }];
        }

        if intent == FleetIntent::DesktopControl {
            return vec![UiEvent::Error {
                message: self.redactor.scrub(
                    "desktop control requires explicit online node, display, and sessionBootId selection via StartDesktopTask",
                ),
            }];
        }

        let target = spoke_id.unwrap_or_else(|| self.local_spoke_id.clone());
        let batch_id = BatchId(self.next_batch_id.fetch_add(1, Ordering::Relaxed));
        let scrubbed_instruction = self
            .redactor
            .scrub(instruction.as_deref().unwrap_or_else(|| intent.as_str()));
        let spec = NodeTaskSpec {
            task_id: self.workers.alloc_task_id(),
            batch_id: Some(batch_id),
            spoke_id: target.clone(),
            intent,
            origin,
            source: DecisionSource::DirectAction,
            instruction: scrubbed_instruction,
        };
        let emitted = vec![UiEvent::FleetDispatchPlanned {
            batch_id,
            source: DecisionSource::DirectAction,
            target_spokes: vec![target.clone()],
            focus_sheet: Some(target),
        }];
        self.workers.dispatch_batch(vec![spec]);
        emitted
    }

    pub async fn execute_halt(&self, source: HaltSource) -> Vec<UiEvent> {
        let state = self.kill_switch.trip(source);
        self.workers.halt_all(state.epoch);
        let paused_screen = self.screen_watcher.pause_on_halt().await;
        if let Some(mesh) = self.mesh_handle.as_ref().and_then(Weak::upgrade) {
            mesh.broadcast_halt(source, state.epoch);
        }
        let mut emitted = vec![
            UiEvent::KillSwitchChanged { state },
            UiEvent::VoiceStateChanged {
                listening: false,
                speaking: false,
            },
        ];
        if let Some(status) = paused_screen {
            emitted.push(UiEvent::ScreenWatcherUpdated { status });
        }
        emitted
    }
}

pub fn default_remote_task_timeout() -> Duration {
    DEFAULT_REMOTE_TASK_TIMEOUT
}

async fn resolve_vlm_model(deps: &WorkerExecutionDeps) -> Result<Arc<dyn VisionToolModel>, String> {
    if let Some(cached) = deps.vlm_client_slot.lock().await.as_ref() {
        return Ok(Arc::clone(&cached.client));
    }
    let cfg = deps.vlm_config.clone().unwrap_or_default();
    let vault = deps.secret_vault.lock().ok().and_then(|g| g.clone());
    if let Some(endpoint) = cfg.endpoint.as_deref() {
        let client: Arc<dyn VisionToolModel> = Arc::new(
            OpenAiVisionToolClient::with_endpoint(
                endpoint,
                None,
                cfg.auth,
                vault,
                cfg.request_timeout,
                true,
            )
            .map_err(|err| format!("invalid vlm endpoint: {err}"))?,
        );
        let mut slot = deps.vlm_client_slot.lock().await;
        if let Some(cached) = slot.as_ref() {
            return Ok(Arc::clone(&cached.client));
        }
        *slot = Some(CachedVlmClient {
            client: Arc::clone(&client),
            uses_local_vram: false,
        });
        return Ok(client);
    }
    let (model_path, mmproj_path) = match (cfg.model_path, cfg.mmproj_path) {
        (Some(m), Some(mm)) => (m, mm),
        _ => resolve_default_vlm_model_paths().ok_or_else(|| {
            "VLM model files not found; pass --vlm-model/--vlm-mmproj or --vlm-endpoint"
                .to_string()
        })?,
    };
    let clef_resident = deps.screen_watcher.is_clef_resident().await;
    let host_resources = probe_host_vlm_resources(clef_resident).await;
    let mut slot = deps.vlm_client_slot.lock().await;
    if let Some(cached) = slot.as_ref() {
        return Ok(Arc::clone(&cached.client));
    }
    let placement = VlmPlacementPolicy::evaluate(cfg.residency_mode, host_resources);
    match placement {
        VlmPlacementDecision::InsufficientMemory {
            required_gib,
            available_gib,
        } => {
            return Err(format!(
                "insufficient memory for VLM: required {required_gib:.2} GiB, budget {available_gib:.2} GiB"
            ));
        }
        VlmPlacementDecision::ExclusiveSwapRequired { .. } => {
            deps.screen_watcher.unload_clef_backend().await;
        }
        _ => {}
    }
    let client: Arc<dyn VisionToolModel> = Arc::new(
        OpenAiVisionToolClient::start_with_llama(
            VlmServerConfig {
                llama_server_bin: None,
                model_path,
                mmproj_path,
                startup_timeout: cfg.startup_timeout,
            },
            cfg.request_timeout,
            true,
        )
        .await
        .map_err(|err| format!("failed to start local VLM server: {err}"))?,
    );
    *slot = Some(CachedVlmClient {
        client: Arc::clone(&client),
        uses_local_vram: true,
    });
    Ok(client)
}

fn apply_loop_progress_event(
    view: &mut NodeTaskView,
    event: LoopProgressEvent,
    redactor: &SecretRedactor,
    started: Instant,
) {
    view.updated_at_ms = now_epoch_ms();
    view.latency_ms = Some(u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX));
    match event {
        LoopProgressEvent::Started { target, .. } => {
            view.status = NodeTaskStatus::Running;
            view.target_display = Some(target.display_id);
            view.pending_consent = None;
        }
        LoopProgressEvent::Paused {
            reason,
            user_takeover,
            ..
        } => {
            view.status = if user_takeover {
                NodeTaskStatus::PausedByUserTakeover
            } else {
                NodeTaskStatus::Paused
            };
            view.pending_consent = None;
            view.summary = Some(reason);
        }
        LoopProgressEvent::Resumed { .. } => {
            view.status = NodeTaskStatus::Running;
            view.pending_consent = None;
            view.summary = Some(redactor.scrub("resumed"));
        }
        LoopProgressEvent::AwaitingConsent(consent) => {
            view.status = NodeTaskStatus::AwaitingConsent;
            view.summary = Some(consent.action_summary.clone());
            view.pending_consent = Some(consent);
        }
        LoopProgressEvent::StepCompleted(step) => {
            view.current_step = Some(step.step_idx.saturating_add(1));
            view.recent_steps.push(step);
            if view.recent_steps.len() > MAX_RECENT_DESKTOP_STEPS {
                let drop_count = view.recent_steps.len() - MAX_RECENT_DESKTOP_STEPS;
                view.recent_steps.drain(..drop_count);
            }
        }
        LoopProgressEvent::OverlayUpdated { .. } => {}
        LoopProgressEvent::Completed { exit, .. } => {
            apply_loop_exit(view, &exit, redactor, started);
        }
    }
}

fn apply_loop_exit(
    view: &mut NodeTaskView,
    exit: &LoopExit,
    redactor: &SecretRedactor,
    started: Instant,
) {
    view.updated_at_ms = now_epoch_ms();
    view.latency_ms = Some(u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX));
    view.pending_consent = None;
    match exit {
        LoopExit::Succeeded { summary, steps } => {
            view.status = NodeTaskStatus::Succeeded;
            view.summary = Some(summary.clone());
            view.recent_steps = steps.clone();
        }
        LoopExit::Halted { steps } => {
            view.status = NodeTaskStatus::Halted;
            view.summary = Some(redactor.scrub("halted by kill switch"));
            view.recent_steps = steps.clone();
        }
        LoopExit::Cancelled { reason, steps } => {
            view.status = NodeTaskStatus::Cancelled;
            view.summary = Some(reason.clone());
            view.recent_steps = steps.clone();
        }
        LoopExit::ConsentExpired { consent_id, steps } => {
            view.status = NodeTaskStatus::Cancelled;
            view.summary = Some(redactor.scrub(&format!("consent #{consent_id} expired")));
            view.recent_steps = steps.clone();
        }
        LoopExit::Failed { error, steps } => {
            view.status = NodeTaskStatus::Failed;
            view.summary = Some(redactor.scrub(&error.to_string()));
            view.recent_steps = steps.clone();
        }
        LoopExit::MaxStepsReached { steps } => {
            view.status = NodeTaskStatus::Failed;
            view.summary = Some(redactor.scrub("max steps reached"));
            view.recent_steps = steps.clone();
        }
    }
}

fn probe_host_vlm_resources_blocking() -> VlmHostResources {
    #[cfg(target_os = "macos")]
    {
        let host_ram_gib = detect_host_ram_gib();
        VlmHostResources {
            host_ram_gib,
            gpu_vram_gib: host_ram_gib * 0.78,
            unified_memory: true,
            clef_resident: false,
            vlm_peak_gib: DEFAULT_VLM_PEAK_GIB_8B,
            clef_peak_gib: DEFAULT_CLEF_PEAK_GIB_9B,
            stack_reserve_gib: DEFAULT_STACK_RESERVE_GIB,
        }
    }
    #[cfg(all(target_os = "windows", feature = "spoke"))]
    {
        let (host_ram_gib, gpu_vram_gib) =
            autarky_runtime::desktop::probe_windows_host_ram_and_vram_gib();
        VlmHostResources::discrete_gpu(
            host_ram_gib,
            gpu_vram_gib,
            false,
            DEFAULT_VLM_PEAK_GIB_8B,
        )
    }
    #[cfg(all(target_os = "windows", not(feature = "spoke")))]
    {
        VlmHostResources::discrete_gpu(0.0, 0.0, false, DEFAULT_VLM_PEAK_GIB_8B)
    }
    #[cfg(all(target_os = "linux", feature = "spoke"))]
    {
        let host_ram_gib = detect_host_ram_gib();
        let gpu_vram_gib = autarky_runtime::desktop::probe_linux_vram_gib();
        VlmHostResources::discrete_gpu(
            host_ram_gib,
            gpu_vram_gib,
            false,
            DEFAULT_VLM_PEAK_GIB_8B,
        )
    }
    #[cfg(all(target_os = "linux", not(feature = "spoke")))]
    {
        let host_ram_gib = detect_host_ram_gib();
        VlmHostResources::discrete_gpu(host_ram_gib, 0.0, false, DEFAULT_VLM_PEAK_GIB_8B)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let host_ram_gib = detect_host_ram_gib();
        VlmHostResources::discrete_gpu(host_ram_gib, 0.0, false, DEFAULT_VLM_PEAK_GIB_8B)
    }
}

pub async fn probe_host_vlm_resources(clef_resident: bool) -> VlmHostResources {
    static HOST_RESOURCES: tokio::sync::OnceCell<VlmHostResources> =
        tokio::sync::OnceCell::const_new();
    let mut base = *HOST_RESOURCES
        .get_or_init(|| async {
            tokio::task::spawn_blocking(probe_host_vlm_resources_blocking)
                .await
                .unwrap_or_else(|_| {
                    VlmHostResources::discrete_gpu(0.0, 0.0, false, DEFAULT_VLM_PEAK_GIB_8B)
                })
        })
        .await;
    base.clef_resident = clef_resident;
    base
}

#[cfg(target_os = "macos")]
fn detect_host_ram_gib() -> f32 {
    let mut memsize: u64 = 0;
    let mut size = std::mem::size_of::<u64>();
    let rc = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&mut memsize as *mut u64).cast::<libc::c_void>(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 && memsize > 0 {
        (memsize as f64 / (1024.0 * 1024.0 * 1024.0)) as f32
    } else {
        0.0
    }
}

#[cfg(target_os = "linux")]
fn detect_host_ram_gib() -> f32 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|contents| {
            contents.lines().find_map(|line| {
                let rest = line.strip_prefix("MemTotal:")?;
                let kib: u64 = rest.split_whitespace().next()?.parse().ok()?;
                Some((kib as f64 / (1024.0 * 1024.0)) as f32)
            })
        })
        .unwrap_or(0.0)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn detect_host_ram_gib() -> f32 {
    0.0
}

#[cfg(test)]
mod tests {
    use super::{
        insert_recent_task_and_recompute_summary, probe_host_vlm_resources, NodeWorkerSnapshot,
        VlmRuntimeConfig,
    };
    use crate::actors::{BrainConfig, BrainRuntime};
    use autarky_core::{
        DesktopTarget, DisplayId, FleetIntent, KillSwitchLatch, NodeTaskStatus, NodeTaskView,
        RedactedFrame, ScreenAction, ScreenTriageView, ScrubbedText, SecretRedactor,
        SessionBootId, SpokeId, TaskExecutionLocation, TaskId, TaskOrigin, UiCommand, UiEvent,
    };
    use autarky_runtime::decisions::DecisionRuntimeError;
    use autarky_runtime::desktop::{FakeDesktopHost, SpokeDesktopSession};
    use autarky_runtime::screen::{
        CapturedFrame, FrameCapturer, ScreenCaptureError, ScreenFuture, ScreenTriageBackend,
        WindowCaptureMetadata, WindowInspector,
    };
    use axum::routing::post;
    use axum::{Json, Router};
    use std::collections::BTreeSet;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn probe_host_vlm_resources_reports_positive_ram() {
        let res = probe_host_vlm_resources(true).await;
        assert!(res.host_ram_gib > 0.0);
        assert!(res.clef_resident);
        #[cfg(target_os = "macos")]
        {
            assert!(res.unified_memory);
            assert!(res.gpu_vram_gib > 0.0);
        }
        let non_resident = probe_host_vlm_resources(false).await;
        assert!(!non_resident.clef_resident);
        assert_eq!(non_resident.host_ram_gib, res.host_ram_gib);
    }

    #[test]
    fn stale_paused_view_never_latches_active_task_without_actionable_entry() {
        let spoke = SpokeId::parse("node1-mac").expect("spoke");
        let paused = NodeTaskView {
            task_id: TaskId(42),
            batch_id: None,
            spoke_id: spoke.clone(),
            intent: FleetIntent::DesktopControl,
            origin: TaskOrigin::DeviceSheet,
            location: TaskExecutionLocation::LocalBrain,
            status: NodeTaskStatus::Paused,
            instruction: ScrubbedText::from_static("paused task"),
            summary: None,
            started_at_ms: 1,
            updated_at_ms: 1,
            latency_ms: None,
            target_display: Some(DisplayId(1)),
            current_step: None,
            pending_consent: None,
            recent_steps: Vec::new(),
        };
        let mut snap = NodeWorkerSnapshot::default();
        let summary_without =
            insert_recent_task_and_recompute_summary(&mut snap, &paused, &BTreeSet::new(), None);
        assert!(!summary_without.busy);
        assert!(summary_without.active_task.is_none());

        let mut actionable = BTreeSet::new();
        actionable.insert(TaskId(42));
        let summary_with =
            insert_recent_task_and_recompute_summary(&mut snap, &paused, &actionable, None);
        assert!(summary_with.busy);
        assert_eq!(summary_with.active_task.map(|t| t.task_id), Some(TaskId(42)));
    }

    #[tokio::test]
    async fn unload_clef_backend_drops_resident_backend_and_clears_residency() {
        struct OkInspector;
        impl WindowInspector for OkInspector {
            fn active_window(
                &self,
            ) -> ScreenFuture<'_, Result<WindowCaptureMetadata, ScreenCaptureError>> {
                Box::pin(async {
                    Ok(WindowCaptureMetadata {
                        app_name: "Terminal".to_string(),
                        bundle_id: Some("com.apple.Terminal".to_string()),
                        window_title: "build".to_string(),
                        private_browsing: false,
                    })
                })
            }
        }

        struct OkCapturer;
        impl FrameCapturer for OkCapturer {
            fn capture_jpeg(&self) -> ScreenFuture<'_, Result<CapturedFrame, ScreenCaptureError>> {
                Box::pin(async {
                    Ok(CapturedFrame {
                        width: 640,
                        height: 360,
                        jpeg_bytes: vec![
                            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x01, 0x68, 0x02, 0x80,
                            0x03, 0x01, 0x11, 0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00, 0xFF,
                            0xD9,
                        ],
                    })
                })
            }
        }

        struct SpyTriageBackend;
        impl ScreenTriageBackend for SpyTriageBackend {
            fn triage_screen<'a>(
                &'a self,
                _state_summary: &'a str,
                app_name: &'a str,
                _frame: &'a RedactedFrame,
                captured_at_ms: u64,
                redactor: &'a SecretRedactor,
            ) -> ScreenFuture<'a, Result<ScreenTriageView, DecisionRuntimeError>> {
                let app_name = redactor.scrub(app_name);
                Box::pin(async move {
                    Ok(ScreenTriageView {
                        spoke_id: None,
                        actionable: false,
                        actionable_prob: 0.0,
                        recommended_action: ScreenAction::NoAction,
                        urgency_score: 0.0,
                        app_name,
                        summary_label: ScrubbedText::from_static("clear"),
                        captured_at_ms,
                        latency_ms: 1,
                        blocked_by_privacy: false,
                    })
                })
            }
        }

        let spy = Arc::new(SpyTriageBackend);
        let runtime = BrainRuntime::spawn(BrainConfig {
            screen_inspector: Some(Arc::new(OkInspector)),
            screen_capturer: Some(Arc::new(OkCapturer)),
            screen_triage_backend: Some(spy.clone()),
            screen_poll_interval: Duration::from_secs(60),
            ..BrainConfig::default()
        });

        let baseline_refs = Arc::strong_count(&spy);
        assert!(!runtime.screen_watcher.is_clef_resident().await);

        let _ = runtime.screen_watcher.set_enabled(true).await;
        let _ = runtime.screen_watcher.triage_once().await;
        assert!(runtime.screen_watcher.is_clef_resident().await);
        assert!(Arc::strong_count(&spy) > baseline_refs);

        let mut events_rx = runtime.subscribe_events();
        runtime.screen_watcher.unload_clef_backend().await;

        assert!(!runtime.screen_watcher.is_clef_resident().await);
        assert!(!runtime.screen_watcher.snapshot().enabled);
        assert_eq!(Arc::strong_count(&spy), baseline_refs);
        let saw_disabled = tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                if let Ok(UiEvent::ScreenWatcherUpdated { status }) = events_rx.recv().await {
                    if !status.enabled {
                        return true;
                    }
                }
            }
        })
        .await;
        assert!(saw_disabled.is_ok());

        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn vlm_client_slot_caches_across_desktop_tasks_and_clears_on_shutdown() {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind mock vlm");
        let addr = listener.local_addr().expect("mock vlm addr");
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                Json(serde_json::json!({
                    "choices": [{
                        "message": {
                            "tool_calls": [{
                                "id": "call_1",
                                "type": "function",
                                "function": {
                                    "name": "done",
                                    "arguments": "{\"summary\":\"cached ok\"}"
                                }
                            }]
                        }
                    }],
                    "usage": {
                        "prompt_tokens": 10,
                        "prompt_tokens_details": { "cached_tokens": 5 }
                    }
                }))
            }),
        );
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let manifest = autarky_core::AutarkyManifest::parse_json(include_str!(
            "../../core/tests/fixtures/autarky.manifest.json"
        ))
        .expect("fixture manifest");
        let host = Arc::new(FakeDesktopHost::new());
        let session = Arc::new(SpokeDesktopSession::with_boot_id(
            host.clone(),
            host.clone(),
            host,
            SessionBootId::parse("boot-cache-01").expect("boot"),
            KillSwitchLatch::new(),
            autarky_core::BlockedAppSet::security_defaults(),
            Arc::new(SecretRedactor::with_default_blocklist()),
        ));
        let spoke = SpokeId::parse("node1-mac").expect("spoke");
        let runtime = BrainRuntime::spawn(BrainConfig {
            manifest: Some(manifest),
            local_spoke_id: spoke.clone(),
            local_desktop_session: Some(session),
            vlm_config: Some(VlmRuntimeConfig {
                endpoint: Some(format!("http://{addr}")),
                request_timeout: Duration::from_secs(5),
                ..VlmRuntimeConfig::default()
            }),
            ..BrainConfig::default()
        });
        let mut events_rx = runtime.subscribe_events();
        let caps_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < caps_deadline {
            if let Ok(Ok(UiEvent::CapabilitiesUpdated { spoke_id, .. })) =
                tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
            {
                if spoke_id == spoke {
                    break;
                }
            }
        }

        let target = DesktopTarget::new(
            spoke.clone(),
            DisplayId(1),
            SessionBootId::parse("boot-cache-01").expect("boot"),
        );

        let run_one = runtime
            .handle_ui_command(UiCommand::StartDesktopTask {
                target: target.clone(),
                instruction: "first task".to_string(),
            })
            .await;
        assert!(run_one.is_empty(), "first start failed: {run_one:?}");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut first_done = false;
        while !first_done && Instant::now() < deadline {
            if let Ok(Ok(UiEvent::NodeTaskUpdated { task, .. })) =
                tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
            {
                if task.status == NodeTaskStatus::Succeeded {
                    first_done = true;
                }
            }
        }
        assert!(first_done, "first task must succeed");
        let first_ptr = {
            let guard = runtime.workers.deps.vlm_client_slot.lock().await;
            let cached = guard.as_ref().expect("vlm client cached after first task");
            assert!(!cached.uses_local_vram);
            Arc::as_ptr(&cached.client).cast::<()>() as usize
        };

        let run_two = runtime
            .handle_ui_command(UiCommand::StartDesktopTask {
                target,
                instruction: "second task".to_string(),
            })
            .await;
        assert!(run_two.is_empty(), "second start failed: {run_two:?}");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut second_done = false;
        while !second_done && Instant::now() < deadline {
            if let Ok(Ok(UiEvent::NodeTaskUpdated { task, .. })) =
                tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
            {
                if task.status == NodeTaskStatus::Succeeded {
                    second_done = true;
                }
            }
        }
        assert!(second_done, "second task must succeed");
        let second_ptr = {
            let guard = runtime.workers.deps.vlm_client_slot.lock().await;
            let cached = guard.as_ref().expect("vlm client still cached");
            Arc::as_ptr(&cached.client).cast::<()>() as usize
        };
        assert_eq!(first_ptr, second_ptr, "vlm_client_slot must reuse cached client");

        runtime.shutdown().await;
        assert!(runtime.workers.deps.vlm_client_slot.lock().await.is_none());
        server_task.abort();
    }

    struct CountingDoneVlm {
        calls: std::sync::atomic::AtomicUsize,
    }

    impl autarky_runtime::vision_agent::VisionToolModel for CountingDoneVlm {
        fn next_action<'a>(
            &'a self,
            _request: &'a autarky_runtime::vision_agent::VisionStepRequest,
        ) -> autarky_runtime::vision_agent::VisionFuture<
            'a,
            Result<
                autarky_runtime::vision_agent::VisionStepResponse,
                autarky_runtime::vision_agent::VisionAgentError,
            >,
        > {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            Box::pin(async {
                Ok(autarky_runtime::vision_agent::VisionStepResponse {
                    call: autarky_runtime::vision_agent::VlmToolCall::Done {
                        summary: "ok".to_string(),
                    },
                    raw_tool_name: "done".to_string(),
                    cached_tokens: Some(0),
                    prompt_tokens: Some(1),
                })
            })
        }
    }

    fn write_paused_checkpoint_fixture(dir: &std::path::Path, task_id: u64, boot_id: &str) {
        let cp_dir = dir.join("checkpoints");
        std::fs::create_dir_all(&cp_dir).expect("create checkpoints dir");
        let sha = "b".repeat(64);
        let body = format!(
            r#"{{
  "taskId": {task_id},
  "target": {{
    "spokeId": "node1-mac",
    "displayId": 1,
    "sessionBootId": "{boot_id}"
  }},
  "goal": "Race test checkpoint {task_id}",
  "status": "paused",
  "completedSteps": [
    {{
      "stepIdx": 0,
      "actionSummary": "step zero",
      "fingerprintHex": "aabbccdd",
      "verified": true,
      "postFrameSha256Hex": "{sha}",
      "executedAtMs": 1700000000000
    }}
  ],
  "corrections": [],
  "updatedAtMs": 1700000001000
}}"#
        );
        std::fs::write(cp_dir.join(format!("task-{task_id}.json")), body).expect("write cp");
    }

    fn temp_worker_test_dir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "autarky-worker-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    async fn wait_for_local_caps(
        events_rx: &mut tokio::sync::broadcast::Receiver<UiEvent>,
        spoke: &SpokeId,
    ) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(Ok(UiEvent::CapabilitiesUpdated { spoke_id, .. })) =
                tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
            {
                if spoke_id == *spoke {
                    return;
                }
            }
        }
        panic!("timed out waiting for local CapabilitiesUpdated");
    }

    #[tokio::test]
    async fn concurrent_double_resume_of_restored_checkpoint_spawns_only_once() {
        let base = temp_worker_test_dir("double-resume");
        write_paused_checkpoint_fixture(&base, 7001, "boot-race-01");
        let manifest = autarky_core::AutarkyManifest::parse_json(include_str!(
            "../../core/tests/fixtures/autarky.manifest.json"
        ))
        .expect("fixture manifest");
        let host = Arc::new(FakeDesktopHost::new());
        let session = Arc::new(SpokeDesktopSession::with_boot_id(
            host.clone(),
            host.clone(),
            host,
            SessionBootId::parse("boot-race-01").expect("boot"),
            KillSwitchLatch::new(),
            autarky_core::BlockedAppSet::security_defaults(),
            Arc::new(SecretRedactor::with_default_blocklist()),
        ));
        let spoke = SpokeId::parse("node1-mac").expect("spoke");
        let vlm = Arc::new(CountingDoneVlm {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let runtime = BrainRuntime::spawn(BrainConfig {
            manifest: Some(manifest),
            state_dir: Some(base.clone()),
            local_spoke_id: spoke.clone(),
            local_desktop_session: Some(session),
            vlm_model: Some(vlm.clone()),
            ..BrainConfig::default()
        });
        let mut events_rx = runtime.subscribe_events();
        wait_for_local_caps(&mut events_rx, &spoke).await;

        let workers_a = runtime.workers.clone();
        let workers_b = runtime.workers.clone();
        let spoke_a = spoke.clone();
        let spoke_b = spoke.clone();
        let (res_a, res_b) = tokio::join!(
            tokio::spawn(async move { workers_a.resume_desktop_task(&spoke_a, TaskId(7001)) }),
            tokio::spawn(async move { workers_b.resume_desktop_task(&spoke_b, TaskId(7001)) }),
        );
        let outcomes = [
            res_a.expect("join a"),
            res_b.expect("join b"),
        ];
        assert!(
            outcomes.iter().any(Result::is_ok),
            "at least one resume must succeed: {outcomes:?}"
        );

        let mut succeeded = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !succeeded && Instant::now() < deadline {
            if let Ok(Ok(UiEvent::NodeTaskUpdated { spoke_id, task, .. })) =
                tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await
            {
                if spoke_id == spoke
                    && task.task_id == TaskId(7001)
                    && task.status == NodeTaskStatus::Succeeded
                {
                    succeeded = true;
                }
            }
        }
        assert!(succeeded, "resumed task 7001 must succeed");
        assert_eq!(
            vlm.calls.load(std::sync::atomic::Ordering::Acquire),
            1,
            "exactly one desktop loop must execute VLM calls"
        );
        assert_eq!(
            runtime.workers.desktop_tasks.lock().expect("desktop tasks lock").len(),
            1,
            "concurrent double resume must spawn exactly one desktop loop task"
        );
        let summary = runtime.workers.summary_for(&spoke);
        assert!(!summary.busy);
        assert!(summary.active_task.is_none());

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn concurrent_steer_and_cancel_never_relatches_paused_checkpoint() {
        let base = temp_worker_test_dir("steer-cancel");
        let manifest = autarky_core::AutarkyManifest::parse_json(include_str!(
            "../../core/tests/fixtures/autarky.manifest.json"
        ))
        .expect("fixture manifest");
        let spoke = SpokeId::parse("node1-mac").expect("spoke");
        for iter in 0..25u64 {
            let task_id = TaskId(8000 + iter);
            let iter_dir = base.join(format!("iter-{iter}"));
            write_paused_checkpoint_fixture(&iter_dir, task_id.0, "boot-steer-01");
            let runtime = BrainRuntime::spawn(BrainConfig {
                manifest: Some(manifest.clone()),
                state_dir: Some(iter_dir),
                local_spoke_id: spoke.clone(),
                ..BrainConfig::default()
            });

            let barrier = Arc::new(std::sync::Barrier::new(2));
            let w_steer = runtime.workers.clone();
            let w_cancel = runtime.workers.clone();
            let s_steer = spoke.clone();
            let s_cancel = spoke.clone();
            let b_steer = Arc::clone(&barrier);
            let b_cancel = Arc::clone(&barrier);

            let (steer_res, cancel_res) = std::thread::scope(|scope| {
                let steer_h = scope.spawn(move || {
                    b_steer.wait();
                    w_steer.steer_desktop_task(&s_steer, task_id, "steer race".to_string())
                });
                let cancel_h = scope.spawn(move || {
                    b_cancel.wait();
                    w_cancel.cancel(&s_cancel, task_id)
                });
                (steer_h.join().expect("steer thread"), cancel_h.join().expect("cancel thread"))
            });
            assert!(cancel_res, "cancel must succeed on iter {iter} (steer={steer_res:?})");
            let summary = runtime.workers.summary_for(&spoke);
            assert!(
                !summary.busy,
                "iter {iter}: cancelled task must never stay busy (steer={steer_res:?})"
            );
            assert!(
                summary.active_task.is_none(),
                "iter {iter}: cancelled task must clear active_task (steer={steer_res:?})"
            );
            let status = runtime
                .workers
                .recent_tasks_for(&spoke)
                .into_iter()
                .find(|t| t.task_id == task_id)
                .map(|t| t.status);
            assert_eq!(
                status,
                Some(NodeTaskStatus::Cancelled),
                "iter {iter}: cancelled task must never be overwritten as paused"
            );
            let disk_path = base
                .join(format!("iter-{iter}"))
                .join("checkpoints")
                .join(format!("task-{}.json", task_id.0));
            let disk_json: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(&disk_path).expect("read checkpoint disk json"),
            )
            .expect("parse checkpoint disk json");
            assert_eq!(
                disk_json["status"], "cancelled",
                "iter {iter}: persisted checkpoint on disk must stay cancelled (steer={steer_res:?})"
            );
            runtime.shutdown().await;
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn cancel_during_failing_inflight_resume_finalizes_disk_and_summary() {
        let base = temp_worker_test_dir("cancel-failing-resume");
        write_paused_checkpoint_fixture(&base, 7101, "boot-fail-01");
        let manifest = autarky_core::AutarkyManifest::parse_json(include_str!(
            "../../core/tests/fixtures/autarky.manifest.json"
        ))
        .expect("fixture manifest");
        let spoke = SpokeId::parse("node1-mac").expect("spoke");
        let runtime = BrainRuntime::spawn(BrainConfig {
            manifest: Some(manifest),
            state_dir: Some(base.clone()),
            local_spoke_id: spoke.clone(),
            ..BrainConfig::default()
        });
        let mut events_rx = runtime.subscribe_events();
        let initial_summary = runtime.workers.summary_for(&spoke);
        assert!(initial_summary.busy);
        assert_eq!(
            initial_summary.active_task.as_ref().map(|t| t.task_id),
            Some(TaskId(7101))
        );

        let claimed = match runtime.workers.desktop_registry.claim_resume(&spoke, TaskId(7101)) {
            super::ResumeClaim::Claimed(cp) => cp,
            _ => panic!("expected restored checkpoint to be claimed"),
        };
        assert!(runtime.workers.cancel(&spoke, TaskId(7101)));

        runtime
            .workers
            .finish_failed_resume(&spoke, TaskId(7101), claimed);

        let summary = runtime.workers.summary_for(&spoke);
        assert!(!summary.busy, "cancelled failing resume must clear busy flag");
        assert!(summary.active_task.is_none());
        let status = runtime
            .workers
            .recent_tasks_for(&spoke)
            .into_iter()
            .find(|t| t.task_id == TaskId(7101))
            .map(|t| t.status);
        assert_eq!(status, Some(NodeTaskStatus::Cancelled));

        let disk_path = base.join("checkpoints").join("task-7101.json");
        let disk_json: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&disk_path).expect("read checkpoint json"),
        )
        .expect("parse checkpoint json");
        assert_eq!(disk_json["status"], "cancelled");

        let saw_cancelled = tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                if let Ok(UiEvent::NodeTaskUpdated { spoke_id, task, .. }) = events_rx.recv().await {
                    if spoke_id == spoke
                        && task.task_id == TaskId(7101)
                        && task.status == NodeTaskStatus::Cancelled
                    {
                        return true;
                    }
                }
            }
        })
        .await;
        assert!(saw_cancelled.is_ok(), "must broadcast Cancelled event");

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn bidirectional_exclusive_swap_evicts_cached_vlm_on_constrained_host() {
        use autarky_runtime::vision_agent::{
            VlmHostResources, VlmResidencyMode, DEFAULT_VLM_PEAK_GIB_8B,
        };

        let vlm = Arc::new(CountingDoneVlm {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let baseline = Arc::strong_count(&vlm);
        let auto_runtime = BrainRuntime::spawn(BrainConfig {
            vlm_model: Some(vlm.clone()),
            vlm_config: Some(VlmRuntimeConfig {
                residency_mode: VlmResidencyMode::Auto,
                ..VlmRuntimeConfig::default()
            }),
            ..BrainConfig::default()
        });
        assert!(auto_runtime.workers.deps.vlm_client_slot.lock().await.is_some());
        assert!(Arc::strong_count(&vlm) > baseline);

        let room = VlmHostResources::node1_m4_pro_48gib(true, DEFAULT_VLM_PEAK_GIB_8B);
        assert_eq!(
            auto_runtime
                .screen_watcher
                .maybe_evict_vlm_for_resources(room)
                .await,
            Ok(false)
        );
        assert!(auto_runtime.workers.deps.vlm_client_slot.lock().await.is_some());

        let constrained = VlmHostResources::discrete_gpu(63.7, 8.0, true, DEFAULT_VLM_PEAK_GIB_8B);
        assert_eq!(
            auto_runtime
                .screen_watcher
                .maybe_evict_vlm_for_resources(constrained)
                .await,
            Ok(true)
        );
        assert!(auto_runtime.workers.deps.vlm_client_slot.lock().await.is_none());
        assert_eq!(Arc::strong_count(&vlm), baseline);
        auto_runtime.shutdown().await;

        let vlm_remote = Arc::new(CountingDoneVlm {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let remote_runtime = BrainRuntime::spawn(BrainConfig {
            vlm_model: Some(vlm_remote.clone()),
            vlm_config: Some(VlmRuntimeConfig {
                endpoint: Some("http://127.0.0.1:9999".to_string()),
                residency_mode: VlmResidencyMode::ExclusiveSwap,
                ..VlmRuntimeConfig::default()
            }),
            ..BrainConfig::default()
        });
        assert_eq!(
            remote_runtime
                .screen_watcher
                .maybe_evict_vlm_for_resources(constrained)
                .await,
            Ok(false)
        );
        assert!(remote_runtime.workers.deps.vlm_client_slot.lock().await.is_some());
        remote_runtime.shutdown().await;

        let vlm_ex = Arc::new(CountingDoneVlm {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let baseline_ex = Arc::strong_count(&vlm_ex);
        let missing_dir = temp_worker_test_dir("missing-clef");
        let ex_runtime = BrainRuntime::spawn(BrainConfig {
            vlm_model: Some(vlm_ex.clone()),
            clef_model_path: Some(missing_dir.join("missing-model.gguf")),
            clef_mmproj_path: Some(missing_dir.join("missing-mmproj.gguf")),
            vlm_config: Some(VlmRuntimeConfig {
                residency_mode: VlmResidencyMode::ExclusiveSwap,
                ..VlmRuntimeConfig::default()
            }),
            ..BrainConfig::default()
        });
        let missing_status = ex_runtime.screen_watcher.triage_once().await;
        assert!(missing_status.last_error.is_some());
        assert!(
            ex_runtime.workers.deps.vlm_client_slot.lock().await.is_some(),
            "missing Clef weights must not evict cached VLM"
        );
        assert_eq!(
            ex_runtime
                .screen_watcher
                .maybe_evict_vlm_for_resources(room)
                .await,
            Ok(true)
        );
        assert!(ex_runtime.workers.deps.vlm_client_slot.lock().await.is_none());
        assert_eq!(Arc::strong_count(&vlm_ex), baseline_ex);
        ex_runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&missing_dir);
    }
}
