import { useEffect, useMemo, useState } from "react";
import type {
  CapabilityAction,
  ConsentDecision,
  DesktopTarget,
  DeviceCardView,
  DeviceDetailView,
  DisplayDescriptor,
  DisplayId,
  FleetIntent,
  NodeTaskView,
  PermissionPosture,
  PermissionState,
  RoutePolicy,
  TaskId,
} from "../generated";
import {
  CAPABILITY_META,
  CAPABILITY_SUPPORT,
  CLASS_META,
  INTENT_META,
  PERMISSION_STATE_META,
  QUICK_NODE_TASKS,
  ROUTE_OPTIONS,
  routePolicyKey,
  TASK_LOCATION_LABELS,
  TASK_STATUS_META,
} from "../lib/catalog";
import { ConsentBanner, shortSessionBootId } from "./ConsentBanner";
import { DeviceIllustration } from "./DeviceIllustration";
import { EmptyState } from "./EmptyState";
import { Encoder } from "./Encoder";
import { IconChevronRight, IconClose } from "./Icons";
import { ScreenVerdict } from "./ScreenVerdict";
import { SecretBindings } from "./SecretBindings";

interface DeviceSheetProps {
  card: DeviceCardView;
  detail: DeviceDetailView | null;
  detailFailed: boolean;
  recentTasks: readonly NodeTaskView[];
  batchTargets: readonly DeviceCardView[];
  halted: boolean;
  instant?: boolean;
  nowMs?: number;
  onRetryDetail: () => void;
  onClose: () => void;
  onSwitchNode: (spokeId: string) => void;
  onSetRoute: (spokeId: string, route: RoutePolicy) => void;
  onTriggerCapability: (spokeId: string, capability: CapabilityAction) => void;
  onDispatchTask: (
    spokeId: string,
    intent: FleetIntent,
    instruction: string | null,
  ) => void;
  onSubmitNodePrompt: (spokeId: string, text: string) => boolean;
  onCancelTask: (spokeId: string, taskId: TaskId) => void;
  onStartDesktopTask: (target: DesktopTarget, instruction: string) => boolean;
  onPauseTask: (spokeId: string, taskId: TaskId) => void;
  onResumeTask: (spokeId: string, taskId: TaskId) => void;
  onSteerTask: (spokeId: string, taskId: TaskId, correction: string) => boolean;
  onResolveConsent: (
    spokeId: string,
    taskId: TaskId,
    consentId: number,
    decision: ConsentDecision,
  ) => void;
  onClearOverlays: (spokeId: string, displayId: DisplayId | null) => void;
}

const NO_DISPLAYS: readonly DisplayDescriptor[] = [];

function hasReportedPermissions(permissions: PermissionPosture): boolean {
  return [
    permissions.screenRecording,
    permissions.accessibility,
    permissions.postInput,
    permissions.listenInput,
    permissions.portalRemoteDesktop,
  ].some((state) => state === "granted" || state === "denied");
}

function pickDefaultDisplayId(
  displays: readonly DisplayDescriptor[],
): DisplayId | null {
  const primary = displays.find((item) => item.isPrimary);
  if (primary) {
    return primary.displayId;
  }
  return displays.length > 0 ? displays[0].displayId : null;
}

export function resolveSelectedDisplayAfterHotplug(
  prevSelected: DisplayId | null,
  prevUnplugged: boolean,
  displays: readonly DisplayDescriptor[],
): { selectedDisplayId: DisplayId | null; displayUnplugged: boolean } {
  if (prevSelected !== null) {
    if (displays.some((item) => item.displayId === prevSelected)) {
      return { selectedDisplayId: prevSelected, displayUnplugged: false };
    }
    return { selectedDisplayId: null, displayUnplugged: true };
  }
  if (prevUnplugged) {
    return { selectedDisplayId: null, displayUnplugged: true };
  }
  return {
    selectedDisplayId: pickDefaultDisplayId(displays),
    displayUnplugged: false,
  };
}

function formatScaleFactor(scale: number): string {
  const rounded = Math.round(scale * 100) / 100;
  return `${rounded}x`;
}

function isSteerableStatus(status: NodeTaskView["status"]): boolean {
  return (
    status === "running" ||
    status === "paused" ||
    status === "paused_by_user_takeover" ||
    status === "awaiting_consent"
  );
}

function StateFact({
  label,
  tone,
  children,
}: {
  label: string;
  tone: "ok" | "bad" | "warn" | "muted";
  children: string;
}) {
  return (
    <div className="fact">
      <span>{label}</span>
      <span className="state" data-tone={tone}>
        {children}
      </span>
    </div>
  );
}

function Meter({
  label,
  percent,
  tone,
}: {
  label: string;
  percent: number;
  tone?: "warn";
}) {
  return (
    <div>
      <div className="metric-top">
        <span>{label}</span>
        <span className="mono">{percent}%</span>
      </div>
      <div className="meter-track">
        <div
          className="meter-fill"
          data-tone={tone}
          style={{ width: `${Math.min(100, percent)}%` }}
        />
      </div>
    </div>
  );
}

function PermissionFact({
  label,
  state,
}: {
  label: string;
  state: PermissionState;
}) {
  const meta = PERMISSION_STATE_META[state];
  return (
    <StateFact label={label} tone={meta.tone}>
      {meta.label}
    </StateFact>
  );
}

const DISPLAY_FIGURE_WIDTH = 40;
const DISPLAY_FIGURE_HEIGHT = 32;

function DisplayFigure({ display }: { display: DisplayDescriptor }) {
  const { width, height } = display.bounds;
  const scale = Math.min(
    DISPLAY_FIGURE_WIDTH / Math.max(1, width),
    DISPLAY_FIGURE_HEIGHT / Math.max(1, height),
  );
  return (
    <span className="display-figure" aria-hidden="true">
      <span style={{ width: width * scale, height: height * scale }} />
    </span>
  );
}

function StepTimeline({ task, open }: { task: NodeTaskView; open: boolean }) {
  const count = task.recentSteps.length;
  return (
    <details
      className="disclosure"
      open={open}
      aria-label={`Step timeline for task #${task.taskId}`}
    >
      <summary>
        <span>Step timeline</span>
        <span className="mono">
          task #{task.taskId} · {count} {count === 1 ? "step" : "steps"}
        </span>
      </summary>
      <div className="disclosure-body">
        <ol className="step-list">
          {task.recentSteps.map((step) => (
            <li key={step.stepIdx}>
              <span className="mono">Step #{step.stepIdx}</span>
              <span>{step.actionSummary}</span>
              <span className="step-proof">
                {step.postFrameSha256Hex && (
                  <span className="mono">
                    sha {step.postFrameSha256Hex.slice(0, 8)}
                  </span>
                )}
                <span className="state" data-tone={step.verified ? "ok" : "warn"}>
                  {step.verified ? "Verified" : "Unverified"}
                </span>
              </span>
            </li>
          ))}
        </ol>
      </div>
    </details>
  );
}

export function DeviceSheet({
  card,
  detail,
  detailFailed,
  recentTasks: allRecentTasks,
  batchTargets,
  halted,
  instant = false,
  nowMs,
  onRetryDetail,
  onClose,
  onSwitchNode,
  onSetRoute,
  onTriggerCapability,
  onDispatchTask,
  onSubmitNodePrompt,
  onCancelTask,
  onStartDesktopTask,
  onPauseTask,
  onResumeTask,
  onSteerTask,
  onResolveConsent,
  onClearOverlays,
}: DeviceSheetProps) {
  const displays = detail?.displays ?? NO_DISPLAYS;
  const [promptText, setPromptText] = useState("");
  const [desktopInstruction, setDesktopInstruction] = useState("");
  const [steerText, setSteerText] = useState("");
  const [selectedDisplayId, setSelectedDisplayId] = useState<DisplayId | null>(
    () => pickDefaultDisplayId(displays),
  );
  const [displayUnplugged, setDisplayUnplugged] = useState(false);
  const [inspectedTaskId, setInspectedTaskId] = useState<TaskId | null>(null);

  useEffect(() => {
    setPromptText("");
    setDesktopInstruction("");
    setSteerText("");
    setInspectedTaskId(null);
    setDisplayUnplugged(false);
    setSelectedDisplayId(pickDefaultDisplayId(displays));
  }, [card.id]);

  useEffect(() => {
    if (!detail) {
      return;
    }
    const next = resolveSelectedDisplayAfterHotplug(
      selectedDisplayId,
      displayUnplugged,
      displays,
    );
    if (next.selectedDisplayId !== selectedDisplayId) {
      setSelectedDisplayId(next.selectedDisplayId);
    }
    if (next.displayUnplugged !== displayUnplugged) {
      setDisplayUnplugged(next.displayUnplugged);
    }
  }, [detail, displays, displayUnplugged, selectedDisplayId]);

  const classMeta = CLASS_META[card.class];
  const currentRouteKey = routePolicyKey(card.routePolicy);
  const activeTask = card.evaristo.activeTask;
  const lastVerdict = card.evaristo.lastScreenVerdict;

  const selectedDisplay = useMemo(
    () =>
      selectedDisplayId !== null
        ? displays.find((item) => item.displayId === selectedDisplayId) ??
          null
        : null,
    [displays, selectedDisplayId],
  );

  const showComputerUse =
    detail !== null &&
    (card.tier !== "tier_c_microcontroller" ||
      displays.length > 0 ||
      detail.canCaptureScreen ||
      detail.canInjectInput ||
      detail.canRenderOverlay);

  const desktopDisabledReason = useMemo(() => {
    if (halted) {
      return "Fleet kill-switch is active. Reset kill-switch before starting desktop tasks.";
    }
    if (!card.online) {
      return "Node is offline. Desktop tasks require an online target node.";
    }
    if (!detail?.sessionBootId) {
      return "Session boot ID unavailable. Wait for live capability handshake.";
    }
    if (!detail.canInjectInput) {
      return "Input injection is unavailable. Check Accessibility and Post Input permissions.";
    }
    if (!selectedDisplay) {
      return "Select an explicit target display above before starting.";
    }
    return null;
  }, [
    card.online,
    detail?.canInjectInput,
    detail?.sessionBootId,
    halted,
    selectedDisplay,
  ]);

  const recentTasks = useMemo(
    () => allRecentTasks.filter((item) => item.taskId !== activeTask?.taskId),
    [activeTask?.taskId, allRecentTasks],
  );

  const inspectedTask = useMemo(() => {
    const inspected = recentTasks.find(
      (item) => item.taskId === inspectedTaskId,
    );
    if (inspected) {
      return inspected;
    }
    if (activeTask) {
      return null;
    }
    return recentTasks.find((item) => item.recentSteps.length > 0) ?? null;
  }, [activeTask, inspectedTaskId, recentTasks]);

  const handlePromptSubmit = (event: React.FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const trimmed = promptText.trim();
    if (halted || trimmed.length === 0) {
      return;
    }
    if (onSubmitNodePrompt(card.id, trimmed)) {
      setPromptText("");
    }
  };

  const handleDesktopSubmit = (event: React.FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const trimmed = desktopInstruction.trim();
    if (
      desktopDisabledReason !== null ||
      trimmed.length === 0 ||
      !selectedDisplay ||
      !detail?.sessionBootId
    ) {
      return;
    }
    const accepted = onStartDesktopTask(
      {
        spokeId: card.id,
        displayId: selectedDisplay.displayId,
        sessionBootId: detail.sessionBootId,
      },
      trimmed,
    );
    if (accepted) {
      setDesktopInstruction("");
    }
  };

  const handleSteerSubmit = (event: React.FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const trimmed = steerText.trim();
    if (halted || !activeTask || trimmed.length === 0) {
      return;
    }
    if (onSteerTask(card.id, activeTask.taskId, trimmed)) {
      setSteerText("");
    }
  };

  return (
    <div
      className="drawer-backdrop"
      data-instant={instant ? "true" : "false"}
      role="dialog"
      aria-modal="true"
      aria-label={`${card.name} details`}
      onClick={onClose}
    >
      <div
        className="drawer-panel"
        data-size="device"
        onClick={(event) => event.stopPropagation()}
      >
        <div className="modal-header carbon">
          <div className="sheet-identity">
            <div className="device-figure">
              <DeviceIllustration deviceClass={card.class} online={card.online} />
            </div>
            <div className="device-identity">
              <div className="device-name-row">
                <span className="status-dot" data-online={card.online} />
                <h2 className="sheet-title">{card.name}</h2>
                {card.ordinal !== null && (
                  <span className="ordinal">#{card.ordinal}</span>
                )}
              </div>
              <p className="sheet-sub">{classMeta.label}</p>
              <div className="meta-row">
                <span className="mono">{card.id}</span>
                {card.meshIp && <span className="mono">{card.meshIp}</span>}
                {card.localHost && <span className="mono">{card.localHost}</span>}
                <span>{card.activeTransport}</span>
                {card.latencyMs !== null && (
                  <span className="mono">{card.latencyMs} ms</span>
                )}
                {detail?.dualBootPair && (
                  <span>Dual-boot: {detail.dualBootPair}</span>
                )}
              </div>
            </div>
          </div>

          <button
            type="button"
            className="icon-btn"
            onClick={onClose}
            aria-label="Close device sheet"
          >
            <IconClose />
          </button>
        </div>

        <div className="modal-body">
          {batchTargets.length > 1 && (
            <nav aria-label="Active batch targets">
              <div className="batch-row">
                <span className="section-label">Active batch:</span>
                {batchTargets.map((target) => {
                  const isCurrent = target.id === card.id;
                  return (
                    <button
                      key={target.id}
                      type="button"
                      className="filter-tab"
                      data-active={isCurrent}
                      aria-current={isCurrent ? "true" : undefined}
                      onClick={() => onSwitchNode(target.id)}
                    >
                      <span
                        className="status-dot"
                        data-busy={target.evaristo.busy}
                        data-online={target.online}
                      />
                      <span>
                        {target.ordinal !== null ? `#${target.ordinal} ` : ""}
                        {target.name}
                      </span>
                    </button>
                  );
                })}
              </div>
            </nav>
          )}

          {activeTask && (
            <section aria-label="Active task">
              <div className="active-task" role="status" aria-live="polite">
                <div className="section-head">
                  <h3 className="section-label">
                    {INTENT_META[activeTask.intent].label}
                  </h3>
                  <span
                    className="state"
                    data-tone={TASK_STATUS_META[activeTask.status].tone}
                  >
                    {TASK_STATUS_META[activeTask.status].label}
                  </span>
                </div>

                <div>
                  <div className="task-text">{activeTask.instruction}</div>
                  {activeTask.summary && activeTask.summary.trim().length > 0 && (
                    <div className="row-sub">{activeTask.summary}</div>
                  )}
                </div>

                <div className="meta-row">
                  <span className="mono">task #{activeTask.taskId}</span>
                  <span>{TASK_LOCATION_LABELS[activeTask.location]}</span>
                  {activeTask.targetDisplay !== null && (
                    <span className="mono">
                      Display #{activeTask.targetDisplay}
                    </span>
                  )}
                  {activeTask.currentStep !== null && (
                    <span className="mono">Step {activeTask.currentStep}</span>
                  )}
                  {card.evaristo.queuedCount > 0 && (
                    <span className="mono">+{card.evaristo.queuedCount} queued</span>
                  )}
                </div>
              </div>

              {activeTask.status === "awaiting_consent" &&
                activeTask.pendingConsent && (
                  <ConsentBanner
                    key={activeTask.pendingConsent.consentId}
                    spokeId={card.id}
                    spokeName={card.name}
                    taskId={activeTask.taskId}
                    consent={activeTask.pendingConsent}
                    halted={halted}
                    compact
                    nowMs={nowMs}
                    onResolve={onResolveConsent}
                  />
                )}

              <div className="button-row">
                {activeTask.status === "running" && (
                  <button
                    type="button"
                    className="ghost-btn"
                    aria-label={`Pause task #${activeTask.taskId} on ${card.name}`}
                    onClick={() => onPauseTask(card.id, activeTask.taskId)}
                  >
                    Pause
                  </button>
                )}
                {(activeTask.status === "paused" ||
                  activeTask.status === "paused_by_user_takeover") && (
                  <button
                    type="button"
                    className="primary-btn"
                    disabled={halted}
                    aria-label={`Resume task #${activeTask.taskId} on ${card.name}`}
                    onClick={() => onResumeTask(card.id, activeTask.taskId)}
                  >
                    Resume
                  </button>
                )}
                <button
                  type="button"
                  className="danger-btn"
                  aria-label={`Stop ${INTENT_META[activeTask.intent].label} on ${card.name}`}
                  onClick={() => onCancelTask(card.id, activeTask.taskId)}
                >
                  Stop
                </button>
                {isSteerableStatus(activeTask.status) && (
                  <form className="inline-form steer-form" onSubmit={handleSteerSubmit}>
                    <input
                      type="text"
                      className="text-input"
                      value={steerText}
                      onChange={(event) => setSteerText(event.target.value)}
                      placeholder="Correct the active task"
                      aria-label={`Steer task #${activeTask.taskId} on ${card.name}`}
                      disabled={halted}
                    />
                    <button
                      type="submit"
                      className="ghost-btn"
                      disabled={halted || steerText.trim().length === 0}
                    >
                      Steer
                    </button>
                  </form>
                )}
              </div>

              {activeTask.recentSteps.length > 0 && (
                <StepTimeline key={activeTask.taskId} task={activeTask} open />
              )}
            </section>
          )}

          {!detail && (
            <section aria-label="Device details">
              {detailFailed ? (
                <EmptyState
                  title="Details unavailable"
                  actions={
                    <button
                      type="button"
                      className="primary-btn"
                      onClick={onRetryDetail}
                    >
                      Retry
                    </button>
                  }
                >
                  The Brain did not return details for {card.name}. Displays,
                  permissions, and telemetry are hidden until it does.
                </EmptyState>
              ) : (
                <div className="quiet-note loading-note" role="status">
                  Loading details from the Brain
                </div>
              )}
            </section>
          )}

          {detail && (detail.chipSummary ||
            detail.loadPct !== null ||
            detail.batteryPct !== null) && (
            <section aria-label="Hardware telemetry">
              {(detail.loadPct !== null || detail.batteryPct !== null) && (
                <div className="metric-strip">
                  {detail.loadPct !== null && (
                    <Meter
                      label="CPU load"
                      percent={detail.loadPct}
                      tone={detail.loadPct > 75 ? "warn" : undefined}
                    />
                  )}
                  {detail.batteryPct !== null && (
                    <Meter label="Battery" percent={detail.batteryPct} />
                  )}
                </div>
              )}
              {detail.chipSummary && (
                <div className="row-sub">{detail.chipSummary}</div>
              )}
            </section>
          )}

          {detail && showComputerUse && (
            <section aria-label="Computer-use display and permissions">
              <div className="section-head">
                <h3 className="section-label">Computer use</h3>
                {detail.canRenderOverlay && (
                  <button
                    type="button"
                    className="ghost-btn"
                    onClick={() =>
                      onClearOverlays(card.id, selectedDisplay?.displayId ?? null)
                    }
                  >
                    {selectedDisplay
                      ? `Clear Overlays (#${selectedDisplay.displayId})`
                      : "Clear Overlays"}
                  </button>
                )}
              </div>

              {displays.length === 0 ? (
                <div className="quiet-note">
                  {card.online
                    ? "This device has not reported a display."
                    : "Displays appear when this device is online."}
                </div>
              ) : (
                <div
                  className="choice-list"
                  role="radiogroup"
                  aria-label="Target display"
                >
                  {displays.map((display) => (
                    <button
                      key={display.displayId}
                      type="button"
                      role="radio"
                      aria-checked={
                        selectedDisplay?.displayId === display.displayId
                      }
                      className="choice"
                      onClick={() => setSelectedDisplayId(display.displayId)}
                    >
                      <span className="radio-mark" />
                      <DisplayFigure display={display} />
                      <span className="choice-copy">
                        <span className="row-title">
                          Display #{display.displayId} · {display.name}
                        </span>
                        <span className="meta-row">
                          <span className="mono">
                            {Math.round(display.bounds.width)}×
                            {Math.round(display.bounds.height)}
                          </span>
                          <span className="mono">
                            {display.pixelWidth}×{display.pixelHeight} px
                          </span>
                          <span className="mono">
                            {formatScaleFactor(display.scaleFactor)}
                          </span>
                          <span className="mono">
                            ({Math.round(display.bounds.x)},{" "}
                            {Math.round(display.bounds.y)})
                          </span>
                          {display.refreshHz !== null && (
                            <span className="mono">
                              {Math.round(display.refreshHz)} Hz
                            </span>
                          )}
                        </span>
                      </span>
                      {display.isPrimary && (
                        <span className="choice-aside">Primary</span>
                      )}
                    </button>
                  ))}
                </div>
              )}

              <form
                className="inline-form"
                data-stack="true"
                onSubmit={handleDesktopSubmit}
                aria-label="Start explicit desktop task"
              >
                <input
                  type="text"
                  className="text-input"
                  value={desktopInstruction}
                  onChange={(event) => setDesktopInstruction(event.target.value)}
                  placeholder={
                    selectedDisplay
                      ? `Instruction for Display #${selectedDisplay.displayId}`
                      : "Select a display first"
                  }
                  aria-label="Desktop task instruction"
                  disabled={desktopDisabledReason !== null}
                />
                <button
                  type="submit"
                  className="primary-btn"
                  disabled={
                    desktopDisabledReason !== null ||
                    desktopInstruction.trim().length === 0
                  }
                >
                  Start Desktop Task
                </button>
              </form>

              {desktopDisabledReason ? (
                <div className="desktop-disabled-note" role="note">
                  {desktopDisabledReason}
                </div>
              ) : (
                selectedDisplay &&
                detail.sessionBootId && (
                  <div className="quiet-note mono">
                    Explicit target: {card.id} · Display #
                    {selectedDisplay.displayId} · boot{" "}
                    {shortSessionBootId(detail.sessionBootId)}
                  </div>
                )
              )}

              {!hasReportedPermissions(detail.permissions) ? (
                <div className="quiet-note">
                  This device has not reported its permissions.
                </div>
              ) : (
              <div className="fact-grid" aria-label="OS permission posture">
                <PermissionFact
                  label="Screen Recording"
                  state={detail.permissions.screenRecording}
                />
                <StateFact
                  label="Capture"
                  tone={detail.canCaptureScreen ? "ok" : "muted"}
                >
                  {detail.canCaptureScreen ? "ready" : "off"}
                </StateFact>
                <PermissionFact
                  label="Accessibility"
                  state={detail.permissions.accessibility}
                />
                <StateFact
                  label="Input"
                  tone={detail.canInjectInput ? "ok" : "muted"}
                >
                  {detail.canInjectInput ? "ready" : "off"}
                </StateFact>
                <PermissionFact
                  label="Post Input"
                  state={detail.permissions.postInput}
                />
                <StateFact
                  label="Overlay"
                  tone={detail.canRenderOverlay ? "ok" : "muted"}
                >
                  {detail.canRenderOverlay ? "ready" : "off"}
                </StateFact>
                <PermissionFact
                  label="Listen Input"
                  state={detail.permissions.listenInput}
                />
                {detail.permissions.portalRemoteDesktop !== "not_applicable" && (
                  <PermissionFact
                    label="Portal"
                    state={detail.permissions.portalRemoteDesktop}
                  />
                )}
                {detail.keyboardLayout && (
                  <div className="fact">
                    <span>Keyboard layout</span>
                    <span className="mono" title={detail.keyboardLayout}>
                      {detail.keyboardLayout.split(".").at(-1)}
                    </span>
                  </div>
                )}
                {detail.sessionBootId && (
                  <div className="fact">
                    <span>Boot session</span>
                    <span className="mono">
                      {shortSessionBootId(detail.sessionBootId)}
                    </span>
                  </div>
                )}
                {detail.permissions.elevatedUipiRestricted && (
                  <span className="state" data-tone="warn">
                    UIPI Restricted
                  </span>
                )}
                {detail.permissions.secureEventInputActive && (
                  <span className="state" data-tone="warn">
                    Secure Input Active
                  </span>
                )}
              </div>
              )}
            </section>
          )}

          <section aria-label="Node Evaristo">
            <div className="section-head">
              <h3 className="section-label">Evaristo</h3>
              {!activeTask && (
                <span className="state" data-tone="muted">
                  Idle
                </span>
              )}
            </div>

            <form className="inline-form" onSubmit={handlePromptSubmit}>
              <input
                type="text"
                className="text-input"
                value={promptText}
                onChange={(event) => setPromptText(event.target.value)}
                placeholder={`Direct task to ${card.name}`}
                aria-label={`Direct task to ${card.name}`}
                disabled={halted}
              />
              <button
                type="submit"
                className="primary-btn"
                disabled={halted || promptText.trim().length === 0}
              >
                Send
              </button>
            </form>

            <div
              className="button-row"
              role="group"
              aria-label={`Quick tasks for ${card.name}`}
            >
              {QUICK_NODE_TASKS.map((item) => (
                <button
                  key={item.intent}
                  type="button"
                  className="ghost-btn"
                  disabled={halted}
                  aria-label={`${item.label} on ${card.name}`}
                  onClick={() => onDispatchTask(card.id, item.intent, null)}
                >
                  {item.label}
                </button>
              ))}
            </div>

            {lastVerdict && (
              <div aria-label={`Last screen triage for ${card.name}`}>
                <div className="field-label">Last screen triage</div>
                <ScreenVerdict verdict={lastVerdict} />
              </div>
            )}

            {(detail || recentTasks.length > 0) && (
            <div>
              <div className="field-label">Recent tasks</div>
              {recentTasks.length === 0 ? (
                <div className="quiet-note">
                  Nothing has run on this device since the Brain started.
                </div>
              ) : (
                <div className="recent-tasks">
                  {recentTasks.map((task) => {
                    const statusMeta = TASK_STATUS_META[task.status];
                    const stepCount = task.recentSteps.length;
                    return (
                      <div className="line-item" key={task.taskId}>
                        <div className="line-item-top">
                          <span className="line-item-title">
                            {task.instruction}
                          </span>
                          <span className="state" data-tone={statusMeta.tone}>
                            {statusMeta.label}
                          </span>
                        </div>
                        {task.summary && task.summary.trim().length > 0 && (
                          <div className="row-sub">{task.summary}</div>
                        )}
                        <div className="meta-row">
                          <span>{INTENT_META[task.intent].label}</span>
                          <span>{TASK_LOCATION_LABELS[task.location]}</span>
                          {task.latencyMs !== null && (
                            <span className="mono">{task.latencyMs} ms</span>
                          )}
                          {stepCount > 0 && (
                            <button
                              type="button"
                              className="link-btn"
                              aria-pressed={inspectedTask?.taskId === task.taskId}
                              onClick={() => setInspectedTaskId(task.taskId)}
                            >
                              {stepCount} {stepCount === 1 ? "step" : "steps"}
                            </button>
                          )}
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
            )}

            {inspectedTask && inspectedTask.recentSteps.length > 0 && (
              <StepTimeline
                key={inspectedTask.taskId}
                task={inspectedTask}
                open={inspectedTaskId === inspectedTask.taskId}
              />
            )}
          </section>

          {detail && detail.capabilities.length > 0 && (
          <section>
            <h3 className="section-label">Capabilities</h3>
            <div>
              {detail.capabilities.map((capability) => {
                const meta = CAPABILITY_META[capability];
                const support = CAPABILITY_SUPPORT[capability];
                const copy = (
                  <>
                    <span className="row-title">{meta.label}</span>
                    <span className="row-sub">{meta.description}</span>
                  </>
                );
                if (capability === "deskflow_input") {
                  const inputBlocked =
                    detail.permissions.postInput === "denied" ||
                    detail.permissions.accessibility === "denied";
                  return (
                    <div
                      key={capability}
                      className="capability-row"
                      data-disabled={detail.canInjectInput ? "false" : "true"}
                      aria-disabled={!detail.canInjectInput}
                    >
                      {copy}
                      <span
                        className="state"
                        data-tone={
                          detail.canInjectInput
                            ? "ok"
                            : inputBlocked
                              ? "bad"
                              : "muted"
                        }
                      >
                        {detail.canInjectInput
                          ? "Live"
                          : inputBlocked
                            ? "Permission needed"
                            : "Unavailable"}
                      </span>
                    </div>
                  );
                }
                if (support === "none") {
                  return (
                    <div
                      key={capability}
                      className="capability-row"
                      data-disabled="true"
                      aria-disabled="true"
                    >
                      {copy}
                      <span className="quiet-note">Not in this viewer yet</span>
                    </div>
                  );
                }
                return (
                  <button
                    key={capability}
                    type="button"
                    className="capability-row"
                    disabled={support === "screen_triage" && halted}
                    onClick={() => onTriggerCapability(card.id, capability)}
                  >
                    {copy}
                    <span className="capability-action">
                      {capability === "screen_share" && (
                        <span
                          className="state"
                          data-tone={detail.canCaptureScreen ? "ok" : "muted"}
                        >
                          {detail.canCaptureScreen ? "Live capture" : "Triage"}
                        </span>
                      )}
                      <IconChevronRight />
                    </span>
                  </button>
                );
              })}
            </div>
          </section>

          )}

          {detail && (
          <section>
            <h3 className="section-label">Secrets</h3>
            {detail.secretHealth.length === 0 ? (
              <div className="quiet-note">
                The Brain has no secrets bound.
              </div>
            ) : (
              <SecretBindings bindings={detail.secretHealth} />
            )}
          </section>

          )}

          <section>
            <h3 className="section-label">Route</h3>
            <div className="encoder-row">
              <Encoder
                positions={ROUTE_OPTIONS.length}
                index={ROUTE_OPTIONS.findIndex(
                  (option) => option.id === currentRouteKey,
                )}
              />
              <div
                className="choice-list"
                role="radiogroup"
                aria-label="Route policy"
              >
                {ROUTE_OPTIONS.map((option) => (
                  <button
                    key={option.id}
                    type="button"
                    role="radio"
                    aria-checked={currentRouteKey === option.id}
                    className="choice"
                    onClick={() => onSetRoute(card.id, option.policy)}
                  >
                    <span className="radio-mark" />
                    <span className="choice-copy">
                      <span className="row-title">{option.label}</span>
                      <br />
                      <span className="row-sub">{option.description}</span>
                    </span>
                  </button>
                ))}
              </div>
            </div>
          </section>
        </div>
      </div>
    </div>
  );
}
