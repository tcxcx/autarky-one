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
  SCREEN_ACTION_META,
  TASK_LOCATION_LABELS,
  TASK_STATUS_META,
  transportTone,
} from "../lib/catalog";
import { ConsentBanner, shortSessionBootId } from "./ConsentBanner";
import { DeviceIllustration } from "./DeviceIllustration";
import { IconChevronRight, IconClose, IconKey, IconShield } from "./Icons";

interface DeviceSheetProps {
  detail: DeviceDetailView;
  batchTargets: readonly DeviceCardView[];
  halted: boolean;
  nowMs?: number;
  onClose: () => void;
  onSwitchNode: (spokeId: string) => void;
  onSetRoute: (spokeId: string, route: RoutePolicy) => void;
  onTriggerCapability: (spokeId: string, capability: CapabilityAction) => void;
  onDispatchTask: (
    spokeId: string,
    intent: FleetIntent,
    instruction: string | null,
  ) => void;
  onSubmitNodePrompt: (spokeId: string, text: string) => void;
  onCancelTask: (spokeId: string, taskId: TaskId) => void;
  onStartDesktopTask: (target: DesktopTarget, instruction: string) => void;
  onPauseTask: (spokeId: string, taskId: TaskId) => void;
  onResumeTask: (spokeId: string, taskId: TaskId) => void;
  onSteerTask: (spokeId: string, taskId: TaskId, correction: string) => void;
  onResolveConsent: (
    spokeId: string,
    taskId: TaskId,
    consentId: number,
    decision: ConsentDecision,
  ) => void;
  onClearOverlays: (spokeId: string, displayId: DisplayId | null) => void;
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

function PermissionPill({
  label,
  state,
}: {
  label: string;
  state: PermissionState;
}) {
  const meta = PERMISSION_STATE_META[state];
  return (
    <span className="permission-pill" data-tone={meta.tone}>
      <span className="permission-pill-label">{label}</span>
      <span className="badge" data-tone={meta.tone}>
        {meta.label}
      </span>
    </span>
  );
}

export function DeviceSheet({
  detail,
  batchTargets,
  halted,
  nowMs,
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
  const { card } = detail;
  const [promptText, setPromptText] = useState("");
  const [desktopInstruction, setDesktopInstruction] = useState("");
  const [steerText, setSteerText] = useState("");
  const [selectedDisplayId, setSelectedDisplayId] = useState<DisplayId | null>(
    () => pickDefaultDisplayId(detail.displays),
  );
  const [displayUnplugged, setDisplayUnplugged] = useState(false);
  const [inspectedTaskId, setInspectedTaskId] = useState<TaskId | null>(null);

  useEffect(() => {
    setPromptText("");
    setDesktopInstruction("");
    setSteerText("");
    setInspectedTaskId(null);
    setDisplayUnplugged(false);
    setSelectedDisplayId(pickDefaultDisplayId(detail.displays));
  }, [card.id]);

  useEffect(() => {
    const next = resolveSelectedDisplayAfterHotplug(
      selectedDisplayId,
      displayUnplugged,
      detail.displays,
    );
    if (next.selectedDisplayId !== selectedDisplayId) {
      setSelectedDisplayId(next.selectedDisplayId);
    }
    if (next.displayUnplugged !== displayUnplugged) {
      setDisplayUnplugged(next.displayUnplugged);
    }
  }, [detail.displays, displayUnplugged, selectedDisplayId]);

  const classMeta = CLASS_META[card.class];
  const currentRouteKey = routePolicyKey(card.routePolicy);
  const tone = transportTone(card.activeTransport, card.online);
  const activeTask = card.evaristo.activeTask;
  const lastVerdict = card.evaristo.lastScreenVerdict;

  const selectedDisplay = useMemo(
    () =>
      selectedDisplayId !== null
        ? detail.displays.find((item) => item.displayId === selectedDisplayId) ??
          null
        : null,
    [detail.displays, selectedDisplayId],
  );

  const showComputerUse =
    card.tier !== "tier_c_microcontroller" ||
    detail.displays.length > 0 ||
    detail.canCaptureScreen ||
    detail.canInjectInput ||
    detail.canRenderOverlay;

  const desktopDisabledReason = useMemo(() => {
    if (halted) {
      return "Fleet kill-switch is active. Reset kill-switch before starting desktop tasks.";
    }
    if (!card.online) {
      return "Node is offline. Desktop tasks require an online target node.";
    }
    if (!detail.sessionBootId) {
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
    detail.canInjectInput,
    detail.sessionBootId,
    halted,
    selectedDisplay,
  ]);

  const timelineTask = useMemo(() => {
    if (inspectedTaskId !== null) {
      if (activeTask && activeTask.taskId === inspectedTaskId) {
        return activeTask;
      }
      const match = detail.recentTasks.find(
        (item) => item.taskId === inspectedTaskId,
      );
      if (match) {
        return match;
      }
    }
    if (activeTask && activeTask.recentSteps.length > 0) {
      return activeTask;
    }
    return detail.recentTasks.find((item) => item.recentSteps.length > 0) ?? null;
  }, [activeTask, detail.recentTasks, inspectedTaskId]);

  const handlePromptSubmit = (event: React.FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const trimmed = promptText.trim();
    if (halted || trimmed.length === 0) {
      return;
    }
    onSubmitNodePrompt(card.id, trimmed);
    setPromptText("");
  };

  const handleDesktopSubmit = (event: React.FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const trimmed = desktopInstruction.trim();
    if (
      desktopDisabledReason !== null ||
      trimmed.length === 0 ||
      !selectedDisplay ||
      !detail.sessionBootId
    ) {
      return;
    }
    onStartDesktopTask(
      {
        spokeId: card.id,
        displayId: selectedDisplay.displayId,
        sessionBootId: detail.sessionBootId,
      },
      trimmed,
    );
    setDesktopInstruction("");
  };

  const handleSteerSubmit = (event: React.FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const trimmed = steerText.trim();
    if (halted || !activeTask || trimmed.length === 0) {
      return;
    }
    onSteerTask(card.id, activeTask.taskId, trimmed);
    setSteerText("");
  };

  return (
    <div
      className="modal-backdrop"
      data-instant="false"
      role="dialog"
      aria-modal="true"
      aria-label={`${card.name} details`}
      onClick={onClose}
    >
      <div
        className="modal-sheet"
        data-animated="true"
        onClick={(event) => event.stopPropagation()}
      >
        <div className="modal-header">
          <div className="sheet-hw-header">
            <div className="sheet-hw-frame">
              <DeviceIllustration
                deviceClass={card.class}
                online={card.online}
              />
            </div>
            <div style={{ minWidth: 0 }}>
              <div className="device-name-row">
                <span
                  className="status-dot"
                  data-online={card.online}
                  data-pulse={card.evaristoActive && card.online}
                />
                <h2 className="sheet-title">{card.name}</h2>
                {card.ordinal !== null && (
                  <span className="ordinal-tag">#{card.ordinal}</span>
                )}
              </div>
              <p className="sheet-sub">{detail.osSummary}</p>
              <div className="endpoint-row" style={{ marginTop: "7px" }}>
                <span className="mono-tag">{card.id}</span>
                {card.meshIp && <span className="mono-tag">{card.meshIp}</span>}
                {card.localHost && (
                  <span className="mono-tag">{card.localHost}</span>
                )}
                <span className="badge" data-tone={tone}>
                  {card.activeTransport}
                </span>
                {detail.dualBootPair && (
                  <span className="badge" data-tone="accent">
                    Dual-boot: {detail.dualBootPair}
                  </span>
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
            <div
              className="batch-switcher"
              role="navigation"
              aria-label="Active batch targets"
            >
              <span className="batch-switcher-label">Active batch:</span>
              <div className="batch-pill-row">
                {batchTargets.map((target) => {
                  const isCurrent = target.id === card.id;
                  return (
                    <button
                      key={target.id}
                      type="button"
                      className="batch-pill"
                      data-active={isCurrent}
                      aria-current={isCurrent ? "true" : undefined}
                      onClick={() => onSwitchNode(target.id)}
                    >
                      <span
                        className="batch-dot"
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
            </div>
          )}

          {(detail.chipSummary ||
            detail.loadPct !== null ||
            detail.batteryPct !== null) && (
            <section>
              <h3 className="section-label">Hardware Telemetry</h3>
              <div className="metric-strip">
                <div className="metric-card">
                  <div className="metric-top">
                    <span>CPU / Load</span>
                    <span className="metric-val">
                      {detail.loadPct !== null ? `${detail.loadPct}%` : "offline"}
                    </span>
                  </div>
                  <div className="meter-track">
                    <div
                      className="meter-fill"
                      data-tone={
                        detail.loadPct !== null && detail.loadPct > 75
                          ? "warn"
                          : "ok"
                      }
                      style={{ width: `${Math.min(100, detail.loadPct ?? 0)}%` }}
                    />
                  </div>
                </div>

                <div className="metric-card">
                  <div className="metric-top">
                    <span>
                      {detail.batteryPct !== null ? "Battery" : "Platform"}
                    </span>
                    <span className="metric-val">
                      {detail.batteryPct !== null
                        ? `${detail.batteryPct}%`
                        : classMeta.shortLabel}
                    </span>
                  </div>
                  <div className="meter-track">
                    <div
                      className="meter-fill"
                      style={{
                        width: `${detail.batteryPct !== null ? detail.batteryPct : 100}%`,
                      }}
                    />
                  </div>
                </div>
              </div>
              {detail.chipSummary && (
                <div
                  style={{
                    marginTop: "8px",
                    fontSize: "12px",
                    color: "var(--text-muted)",
                  }}
                >
                  {detail.chipSummary}
                </div>
              )}
            </section>
          )}

          {showComputerUse && (
            <section
              className="computer-use-section"
              aria-label="Computer-use display and permissions"
            >
              <div className="node-section-head">
                <h3 className="section-label" style={{ margin: 0 }}>
                  Computer-Use Target &amp; Permissions
                </h3>
                {detail.canRenderOverlay && (
                  <button
                    type="button"
                    className="ghost-btn quick-task-btn"
                    onClick={() =>
                      onClearOverlays(
                        card.id,
                        selectedDisplay?.displayId ?? null,
                      )
                    }
                  >
                    {selectedDisplay
                      ? `Clear Overlays (#${selectedDisplay.displayId})`
                      : "Clear Overlays"}
                  </button>
                )}
              </div>

              {detail.displays.length === 0 ? (
                <div className="triage-empty">
                  No displays reported by this node yet.
                </div>
              ) : (
                <div
                  className="display-grid"
                  role="radiogroup"
                  aria-label="Target display"
                >
                  {detail.displays.map((display) => {
                    const isSelected =
                      selectedDisplay?.displayId === display.displayId;
                    return (
                      <button
                        key={display.displayId}
                        type="button"
                        role="radio"
                        aria-checked={isSelected}
                        className="display-card"
                        data-selected={isSelected ? "true" : "false"}
                        onClick={() => setSelectedDisplayId(display.displayId)}
                      >
                        <div className="display-card-top">
                          <span className="display-card-title">
                            Display #{display.displayId}
                          </span>
                          <div className="badge-cluster">
                            <span className="badge" data-tone="info">
                              {formatScaleFactor(display.scaleFactor)}
                            </span>
                            {display.isPrimary && (
                              <span className="badge" data-tone="accent">
                                Primary
                              </span>
                            )}
                          </div>
                        </div>
                        <div className="display-card-name">{display.name}</div>
                        <div className="display-card-meta">
                          <span className="mono-tag">
                            {Math.round(display.bounds.width)}×
                            {Math.round(display.bounds.height)}
                          </span>
                          <span className="mono-tag">
                            {display.pixelWidth}×{display.pixelHeight} px
                          </span>
                          <span className="mono-tag">
                            ({Math.round(display.bounds.x)},
                            {Math.round(display.bounds.y)})
                          </span>
                          {display.refreshHz !== null && (
                            <span className="mono-tag">
                              {Math.round(display.refreshHz)} Hz
                            </span>
                          )}
                        </div>
                      </button>
                    );
                  })}
                </div>
              )}

              <div
                className="permission-strip"
                aria-label="OS permission posture"
              >
                <PermissionPill
                  label="Screen Recording"
                  state={detail.permissions.screenRecording}
                />
                <PermissionPill
                  label="Accessibility"
                  state={detail.permissions.accessibility}
                />
                <PermissionPill
                  label="Post Input"
                  state={detail.permissions.postInput}
                />
                <PermissionPill
                  label="Listen Input"
                  state={detail.permissions.listenInput}
                />
                {detail.permissions.portalRemoteDesktop !== "not_applicable" && (
                  <PermissionPill
                    label="Portal"
                    state={detail.permissions.portalRemoteDesktop}
                  />
                )}
                {detail.permissions.elevatedUipiRestricted && (
                  <span className="badge" data-tone="warn">
                    UIPI Restricted
                  </span>
                )}
                {detail.permissions.secureEventInputActive && (
                  <span className="badge" data-tone="warn">
                    Secure Input Active
                  </span>
                )}
              </div>

              <div className="capability-posture-row">
                <span
                  className="badge"
                  data-tone={detail.canCaptureScreen ? "ok" : "muted"}
                >
                  Capture: {detail.canCaptureScreen ? "ready" : "off"}
                </span>
                <span
                  className="badge"
                  data-tone={detail.canInjectInput ? "ok" : "muted"}
                >
                  Input: {detail.canInjectInput ? "ready" : "off"}
                </span>
                <span
                  className="badge"
                  data-tone={detail.canRenderOverlay ? "ok" : "muted"}
                >
                  Overlay: {detail.canRenderOverlay ? "ready" : "off"}
                </span>
                {detail.keyboardLayout && (
                  <span className="mono-tag">
                    Layout: {detail.keyboardLayout}
                  </span>
                )}
                {detail.sessionBootId && (
                  <span className="mono-tag">
                    boot {shortSessionBootId(detail.sessionBootId)}
                  </span>
                )}
              </div>

              <form
                className="desktop-start-form"
                onSubmit={handleDesktopSubmit}
                aria-label="Start explicit desktop task"
              >
                <input
                  type="text"
                  className="text-input"
                  value={desktopInstruction}
                  onChange={(event) =>
                    setDesktopInstruction(event.target.value)
                  }
                  placeholder={
                    selectedDisplay
                      ? `Desktop instruction for Display #${selectedDisplay.displayId}...`
                      : "Select a display to run a desktop task..."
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
                  <div className="desktop-target-preview">
                    Explicit target: {card.id} · Display #
                    {selectedDisplay.displayId} · boot{" "}
                    {shortSessionBootId(detail.sessionBootId)}
                  </div>
                )
              )}
            </section>
          )}

          <section className="evaristo-node-section" aria-label="Node Evaristo">
            <div className="node-section-head">
              <h3 className="section-label" style={{ margin: 0 }}>
                Node Evaristo
              </h3>
              <span
                className="badge"
                data-tone={
                  activeTask
                    ? TASK_STATUS_META[activeTask.status].tone
                    : "muted"
                }
              >
                {activeTask
                  ? `${TASK_STATUS_META[activeTask.status].label}${
                      card.evaristo.queuedCount > 0
                        ? ` +${card.evaristo.queuedCount} queued`
                        : ""
                    }`
                  : "Idle"}
              </span>
            </div>

            <form className="node-prompt-form" onSubmit={handlePromptSubmit}>
              <input
                type="text"
                className="text-input"
                value={promptText}
                onChange={(event) => setPromptText(event.target.value)}
                placeholder={`Direct task to ${card.name}...`}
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
              className="quick-task-row"
              role="group"
              aria-label={`Quick tasks for ${card.name}`}
            >
              {QUICK_NODE_TASKS.map((item) => (
                <button
                  key={item.intent}
                  type="button"
                  className="ghost-btn quick-task-btn"
                  disabled={halted}
                  aria-label={`${item.label} on ${card.name}`}
                  onClick={() => onDispatchTask(card.id, item.intent, null)}
                >
                  {item.label}
                </button>
              ))}
            </div>

            {activeTask && (
              <div
                className="active-task-banner"
                data-status={activeTask.status}
                role="status"
                aria-live="polite"
              >
                <div className="active-task-head">
                  <div className="badge-cluster">
                    <span
                      className="badge"
                      data-tone={TASK_STATUS_META[activeTask.status].tone}
                    >
                      {TASK_STATUS_META[activeTask.status].label}
                    </span>
                    <span
                      className="badge"
                      data-tone={INTENT_META[activeTask.intent].tone}
                    >
                      {INTENT_META[activeTask.intent].label}
                    </span>
                    <span className="mono-tag">
                      {TASK_LOCATION_LABELS[activeTask.location]}
                    </span>
                    {activeTask.targetDisplay !== null && (
                      <span className="mono-tag">
                        Display #{activeTask.targetDisplay}
                      </span>
                    )}
                    {activeTask.currentStep !== null && (
                      <span className="mono-tag">
                        Step {activeTask.currentStep}
                      </span>
                    )}
                    {card.evaristo.queuedCount > 0 && (
                      <span className="mono-tag">
                        +{card.evaristo.queuedCount} queued
                      </span>
                    )}
                  </div>
                  <div className="task-control-row">
                    {activeTask.status === "running" && (
                      <button
                        type="button"
                        className="ghost-btn quick-cancel-btn"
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
                        className="primary-btn quick-cancel-btn"
                        disabled={halted}
                        aria-label={`Resume task #${activeTask.taskId} on ${card.name}`}
                        onClick={() => onResumeTask(card.id, activeTask.taskId)}
                      >
                        Resume
                      </button>
                    )}
                    <button
                      type="button"
                      className="danger-btn quick-cancel-btn"
                      aria-label={`Stop ${INTENT_META[activeTask.intent].label} on ${card.name}`}
                      onClick={() => onCancelTask(card.id, activeTask.taskId)}
                    >
                      Stop
                    </button>
                  </div>
                </div>
                <div className="active-task-text">{activeTask.instruction}</div>
                {activeTask.summary && activeTask.summary.trim().length > 0 && (
                  <div className="task-row-summary">{activeTask.summary}</div>
                )}

                {isSteerableStatus(activeTask.status) && (
                  <form className="steer-form" onSubmit={handleSteerSubmit}>
                    <input
                      type="text"
                      className="text-input"
                      value={steerText}
                      onChange={(event) => setSteerText(event.target.value)}
                      placeholder="Send live correction to active task..."
                      aria-label={`Steer task #${activeTask.taskId} on ${card.name}`}
                      disabled={halted}
                    />
                    <button
                      type="submit"
                      className="ghost-btn quick-task-btn"
                      disabled={halted || steerText.trim().length === 0}
                    >
                      Steer
                    </button>
                  </form>
                )}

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
              </div>
            )}

            {timelineTask && timelineTask.recentSteps.length > 0 && (
              <div
                className="step-timeline"
                aria-label={`Step timeline for task #${timelineTask.taskId}`}
              >
                <div className="node-verdict-label">
                  Step Timeline (task #{timelineTask.taskId} ·{" "}
                  {timelineTask.recentSteps.length}{" "}
                  {timelineTask.recentSteps.length === 1 ? "step" : "steps"})
                </div>
                <div className="step-timeline-list">
                  {timelineTask.recentSteps.map((step) => (
                    <div
                      className="step-row"
                      key={`${timelineTask.taskId}-${step.stepIdx}`}
                    >
                      <div className="step-row-head">
                        <span className="step-idx mono-tag">
                          Step #{step.stepIdx}
                        </span>
                        <div className="badge-cluster">
                          <span
                            className="badge"
                            data-tone={step.verified ? "ok" : "warn"}
                          >
                            {step.verified ? "Verified" : "Unverified"}
                          </span>
                          {step.postFrameSha256Hex && (
                            <span className="mono-tag">
                              sha {step.postFrameSha256Hex.slice(0, 8)}
                            </span>
                          )}
                        </div>
                      </div>
                      <div className="step-summary">{step.actionSummary}</div>
                    </div>
                  ))}
                </div>
              </div>
            )}

            {lastVerdict && (
              <div
                className="node-verdict-box"
                aria-label={`Last screen triage for ${card.name}`}
              >
                <div className="node-verdict-label">Last Screen Triage</div>
                <div className="badge-cluster">
                  {lastVerdict.blockedByPrivacy ? (
                    <span className="badge" data-tone="warn">
                      Blocked by privacy boundary
                    </span>
                  ) : (
                    <>
                      <span
                        className="badge"
                        data-tone={
                          SCREEN_ACTION_META[lastVerdict.recommendedAction].tone
                        }
                      >
                        {
                          SCREEN_ACTION_META[lastVerdict.recommendedAction]
                            .label
                        }
                      </span>
                      <span className="mono-tag">
                        {Math.round(lastVerdict.actionableProb * 100)}%
                        actionable
                      </span>
                      <span className="mono-tag">
                        {lastVerdict.urgencyScore.toFixed(1)} / 4.0
                      </span>
                      <span className="mono-tag">
                        {lastVerdict.latencyMs} ms
                      </span>
                    </>
                  )}
                  {lastVerdict.appName.trim().length > 0 && (
                    <span className="mono-tag">{lastVerdict.appName}</span>
                  )}
                </div>
                {lastVerdict.summaryLabel.trim().length > 0 && (
                  <div className="triage-summary">
                    {lastVerdict.summaryLabel}
                  </div>
                )}
              </div>
            )}

            <div className="recent-tasks-block">
              <div className="node-verdict-label">Recent Node Tasks</div>
              {detail.recentTasks.length === 0 ? (
                <div className="triage-empty">No recent node tasks yet.</div>
              ) : (
                <div className="recent-tasks-list">
                  {detail.recentTasks.map((task) => {
                    const statusMeta = TASK_STATUS_META[task.status];
                    const intentMeta = INTENT_META[task.intent];
                    const hasSteps = task.recentSteps.length > 0;
                    const isInspected = timelineTask?.taskId === task.taskId;
                    return (
                      <div
                        className="task-row"
                        key={task.taskId}
                        data-selected={isInspected && hasSteps ? "true" : undefined}
                      >
                        <div className="task-row-head">
                          <div className="badge-cluster">
                            <span className="badge" data-tone={intentMeta.tone}>
                              {intentMeta.shortLabel}
                            </span>
                            <span className="badge" data-tone={statusMeta.tone}>
                              {statusMeta.label}
                            </span>
                            <span className="mono-tag">
                              {TASK_LOCATION_LABELS[task.location]}
                            </span>
                            {hasSteps && (
                              <button
                                type="button"
                                className="mono-tag task-steps-btn"
                                onClick={() => setInspectedTaskId(task.taskId)}
                              >
                                {task.recentSteps.length}{" "}
                                {task.recentSteps.length === 1
                                  ? "step"
                                  : "steps"}
                              </button>
                            )}
                          </div>
                          {task.latencyMs !== null && (
                            <span className="latency-pill">
                              {task.latencyMs} ms
                            </span>
                          )}
                        </div>
                        <div className="task-row-text">{task.instruction}</div>
                        {task.summary && task.summary.trim().length > 0 && (
                          <div className="task-row-summary">{task.summary}</div>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          </section>

          <section>
            <h3 className="section-label">Capabilities</h3>
            <div className="capability-grid">
              {detail.capabilities.map((capability) => {
                const meta = CAPABILITY_META[capability];
                const support = CAPABILITY_SUPPORT[capability];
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
                      <div>
                        <div className="capability-title">{meta.label}</div>
                        <div className="capability-desc">{meta.description}</div>
                      </div>
                      <span
                        className="badge"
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
                if (support === "phase_2") {
                  return (
                    <div
                      key={capability}
                      className="capability-row"
                      data-disabled="true"
                      aria-disabled="true"
                    >
                      <div>
                        <div className="capability-title">{meta.label}</div>
                        <div className="capability-desc">{meta.description}</div>
                      </div>
                      <span className="badge" data-tone="muted">
                        Phase 2
                      </span>
                    </div>
                  );
                }
                const isHaltedTriage = support === "screen_triage" && halted;
                return (
                  <button
                    key={capability}
                    type="button"
                    className="capability-row"
                    disabled={isHaltedTriage}
                    onClick={() => onTriggerCapability(card.id, capability)}
                  >
                    <div>
                      <div className="capability-title">{meta.label}</div>
                      <div className="capability-desc">{meta.description}</div>
                    </div>
                    <div className="badge-cluster">
                      {capability === "screen_share" && (
                        <span
                          className="badge"
                          data-tone={detail.canCaptureScreen ? "ok" : "muted"}
                        >
                          {detail.canCaptureScreen ? "Live capture" : "Triage"}
                        </span>
                      )}
                      <IconChevronRight />
                    </div>
                  </button>
                );
              })}
            </div>
          </section>

          <section>
            <h3 className="section-label">
              1Password Secrets Health (Non-Secret)
            </h3>
            {detail.secretHealth.length === 0 ? (
              <div className="kv-list">
                <div className="kv-row">
                  <span className="kv-key">
                    No op:// bindings registered for this spoke.
                  </span>
                </div>
              </div>
            ) : (
              <div className="secret-list">
                {detail.secretHealth.map((binding) => (
                  <div className="secret-row" key={binding.refUri}>
                    <div
                      style={{
                        display: "flex",
                        alignItems: "center",
                        gap: "8px",
                        minWidth: 0,
                      }}
                    >
                      <IconKey />
                      <span className="secret-uri">{binding.refUri}</span>
                    </div>
                    <div className="badge-cluster">
                      <span
                        className="badge"
                        data-tone={binding.healthy ? "ok" : "bad"}
                      >
                        {binding.healthy ? "healthy" : "degraded"}
                      </span>
                      {binding.rateLimitRemaining !== null && (
                        <span className="mono-tag">
                          {binding.rateLimitRemaining} rem
                        </span>
                      )}
                    </div>
                  </div>
                ))}
              </div>
            )}
          </section>

          <section>
            <h3 className="section-label">Smart Route Selector</h3>
            <div
              className="route-grid"
              role="radiogroup"
              aria-label="Route policy"
            >
              {ROUTE_OPTIONS.map((option) => {
                const active = currentRouteKey === option.id;
                return (
                  <button
                    key={option.id}
                    type="button"
                    role="radio"
                    aria-checked={active}
                    className="route-option"
                    data-active={active}
                    onClick={() => onSetRoute(card.id, option.policy)}
                  >
                    <span className="route-option-title">{option.label}</span>
                    <span className="route-option-sub">
                      {option.description}
                    </span>
                  </button>
                );
              })}
            </div>
          </section>
        </div>

        <div className="modal-footer">
          <span className="security-footer-inline">
            <IconShield />
            <span>{detail.securityFooter}</span>
          </span>
          <span className="mono-tag">
            {card.latencyMs !== null
              ? `${card.latencyMs} ms RTT`
              : card.online
                ? "connected"
                : "offline"}
          </span>
        </div>
      </div>
    </div>
  );
}
