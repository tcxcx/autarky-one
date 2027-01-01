use crate::actors::{now_epoch_ms, FleetRegistryActor, ScreenWatcherActor};
use autarky_core::{
    blocked_privacy_verdict, plan_utterance, quick_rule_decide, BatchId, BlockedAppSet,
    CaptureRedactionOutcome, ClauseDecision, DecisionSource, FleetDecisionBatch, FleetId,
    FleetIntent, HaltSource, KillSwitchLatch, NodeEvaristoSummary, NodeTaskSpec, NodeTaskStatus,
    NodeTaskView, ScreenTriageView, ScrubbedText, SecretRedactor, SpokeId, TaskExecutionLocation,
    TaskId, TaskOrigin, UiEvent,
};
use autarky_runtime::decisions::DecisionEngine;
use autarky_runtime::mesh::{
    MeshError, MeshServerHandle, RemoteTaskOutcome, RemoteTaskRequest,
};
use autarky_runtime::orca::{AgentProvider, OrcaProvider};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, watch};

const WORKER_MAILBOX_CAPACITY: usize = 16;
const MAX_RECENT_NODE_TASKS: usize = 20;
const DEFAULT_REMOTE_TASK_TIMEOUT: Duration = Duration::from_secs(30);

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

pub(crate) struct WorkerExecutionDeps {
    pub fleet_id: FleetId,
    pub local_spoke_id: SpokeId,
    pub kill_switch: KillSwitchLatch,
    pub registry: FleetRegistryActor,
    pub screen_watcher: ScreenWatcherActor,
    pub orca_provider: Option<Arc<OrcaProvider>>,
    pub mesh_handle: Option<Weak<MeshServerHandle>>,
    pub redactor: SecretRedactor,
    pub events_tx: broadcast::Sender<UiEvent>,
    pub remote_task_timeout: Duration,
}

#[derive(Clone)]
pub struct NodeWorkerPool {
    workers: Arc<RwLock<BTreeMap<SpokeId, NodeWorkerHandle>>>,
    next_task_id: Arc<AtomicU64>,
    halt_tx: watch::Sender<u64>,
    shutdown_tx: watch::Sender<bool>,
    deps: Arc<WorkerExecutionDeps>,
}

impl NodeWorkerPool {
    pub(crate) fn new(deps: Arc<WorkerExecutionDeps>) -> Self {
        let (halt_tx, _) = watch::channel(0u64);
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            workers: Arc::new(RwLock::new(BTreeMap::new())),
            next_task_id: Arc::new(AtomicU64::new(1)),
            halt_tx,
            shutdown_tx,
            deps,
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
                    &spec.spoke_id,
                    &view,
                    None,
                );
                view
            }
            Err(_) => view,
        }
    }

    pub fn cancel(&self, spoke_id: &SpokeId, task_id: TaskId) -> bool {
        let handle = self
            .workers
            .read()
            .ok()
            .and_then(|guard| guard.get(spoke_id).cloned());
        let Some(handle) = handle else {
            return false;
        };
        let local_signalled = handle
            .active_cancels
            .lock()
            .ok()
            .and_then(|guard| guard.get(&task_id).cloned())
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

        local_signalled || remote_signalled
    }

    pub fn halt_all(&self, epoch: u64) {
        let _ = self.halt_tx.send(epoch);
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
    }
}

fn spawn_node_worker(
    spoke_id: SpokeId,
    deps: Arc<WorkerExecutionDeps>,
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
            update_snapshot_and_emit(&tx_for_task, &deps.events_tx, &worker_spoke, &view, None);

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
        target.spoke_id,
        view,
        verdict,
    );
}

fn update_snapshot_and_emit(
    snapshot_tx: &watch::Sender<Arc<NodeWorkerSnapshot>>,
    events_tx: &broadcast::Sender<UiEvent>,
    spoke_id: &SpokeId,
    updated_task: &NodeTaskView,
    verdict: Option<ScreenTriageView>,
) {
    let mut emitted_summary = None;
    snapshot_tx.send_modify(|arc| {
        let next_snapshot = Arc::make_mut(arc);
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
            .find(|t| t.status == NodeTaskStatus::Running)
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
        emitted_summary = Some(summary);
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

        for clause in &batch.clauses {
            if let ClauseDecision::Execute {
                intent,
                targets,
                clause_text,
                ..
            } = clause
            {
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
            let emitted = vec![UiEvent::FleetDispatchPlanned {
                batch_id,
                source: batch.source,
                target_spokes,
                focus_sheet,
            }];
            self.workers.dispatch_batch(specs);
            return (format!("dispatched:{count}"), emitted);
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
