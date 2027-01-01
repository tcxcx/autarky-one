import { useEffect, useState } from "react";
import type {
  CapabilityAction,
  DeviceCardView,
  DeviceDetailView,
  FleetIntent,
  RoutePolicy,
  TaskId,
} from "../generated";
import {
  CAPABILITY_META,
  CAPABILITY_SUPPORT,
  CLASS_META,
  INTENT_META,
  QUICK_NODE_TASKS,
  ROUTE_OPTIONS,
  routePolicyKey,
  SCREEN_ACTION_META,
  TASK_LOCATION_LABELS,
  TASK_STATUS_META,
  transportTone,
} from "../lib/catalog";
import { DeviceIllustration } from "./DeviceIllustration";
import { IconChevronRight, IconClose, IconKey, IconShield } from "./Icons";

interface DeviceSheetProps {
  detail: DeviceDetailView;
  batchTargets: readonly DeviceCardView[];
  halted: boolean;
  onClose: () => void;
  onSwitchNode: (spokeId: string) => void;
  onSetRoute: (spokeId: string, route: RoutePolicy) => void;
  onTriggerCapability: (spokeId: string, capability: CapabilityAction) => void;
  onDispatchTask: (spokeId: string, intent: FleetIntent, instruction: string | null) => void;
  onSubmitNodePrompt: (spokeId: string, text: string) => void;
  onCancelTask: (spokeId: string, taskId: TaskId) => void;
}

export function DeviceSheet({
  detail,
  batchTargets,
  halted,
  onClose,
  onSwitchNode,
  onSetRoute,
  onTriggerCapability,
  onDispatchTask,
  onSubmitNodePrompt,
  onCancelTask,
}: DeviceSheetProps) {
  const { card } = detail;
  const [promptText, setPromptText] = useState("");

  useEffect(() => {
    setPromptText("");
  }, [card.id]);

  const classMeta = CLASS_META[card.class];
  const currentRouteKey = routePolicyKey(card.routePolicy);
  const tone = transportTone(card.activeTransport, card.online);
  const activeTask = card.evaristo.activeTask;
  const lastVerdict = card.evaristo.lastScreenVerdict;

  const handlePromptSubmit = (event: React.FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const trimmed = promptText.trim();
    if (halted || trimmed.length === 0) {
      return;
    }
    onSubmitNodePrompt(card.id, trimmed);
    setPromptText("");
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
              <DeviceIllustration deviceClass={card.class} online={card.online} />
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
                {card.localHost && <span className="mono-tag">{card.localHost}</span>}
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

          {(detail.chipSummary || detail.loadPct !== null || detail.batteryPct !== null) && (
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
                        detail.loadPct !== null && detail.loadPct > 75 ? "warn" : "ok"
                      }
                      style={{ width: `${Math.min(100, detail.loadPct ?? 0)}%` }}
                    />
                  </div>
                </div>

                <div className="metric-card">
                  <div className="metric-top">
                    <span>{detail.batteryPct !== null ? "Battery" : "Platform"}</span>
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
                <div style={{ marginTop: "8px", fontSize: "12px", color: "var(--text-muted)" }}>
                  {detail.chipSummary}
                </div>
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
                    ? activeTask.status === "queued"
                      ? "info"
                      : "accent"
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

            <div className="quick-task-row" role="group" aria-label={`Quick tasks for ${card.name}`}>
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
              <div className="active-task-banner" role="status" aria-live="polite">
                <div className="active-task-head">
                  <div className="badge-cluster">
                    <span
                      className="badge"
                      data-tone={TASK_STATUS_META[activeTask.status].tone}
                    >
                      {TASK_STATUS_META[activeTask.status].label}
                    </span>
                    <span className="badge" data-tone={INTENT_META[activeTask.intent].tone}>
                      {INTENT_META[activeTask.intent].label}
                    </span>
                    <span className="mono-tag">
                      {TASK_LOCATION_LABELS[activeTask.location]}
                    </span>
                    {card.evaristo.queuedCount > 0 && (
                      <span className="mono-tag">+{card.evaristo.queuedCount} queued</span>
                    )}
                  </div>
                  <button
                    type="button"
                    className="danger-btn quick-cancel-btn"
                    aria-label={`Cancel ${INTENT_META[activeTask.intent].label} on ${card.name}`}
                    onClick={() => onCancelTask(card.id, activeTask.taskId)}
                  >
                    Cancel
                  </button>
                </div>
                <div className="active-task-text">{activeTask.instruction}</div>
                {activeTask.summary && activeTask.summary.trim().length > 0 && (
                  <div className="task-row-summary">{activeTask.summary}</div>
                )}
              </div>
            )}

            {lastVerdict && (
              <div className="node-verdict-box" aria-label={`Last screen triage for ${card.name}`}>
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
                        data-tone={SCREEN_ACTION_META[lastVerdict.recommendedAction].tone}
                      >
                        {SCREEN_ACTION_META[lastVerdict.recommendedAction].label}
                      </span>
                      <span className="mono-tag">
                        {Math.round(lastVerdict.actionableProb * 100)}% actionable
                      </span>
                      <span className="mono-tag">
                        {lastVerdict.urgencyScore.toFixed(1)} / 4.0
                      </span>
                      <span className="mono-tag">{lastVerdict.latencyMs} ms</span>
                    </>
                  )}
                  {lastVerdict.appName.trim().length > 0 && (
                    <span className="mono-tag">{lastVerdict.appName}</span>
                  )}
                </div>
                {lastVerdict.summaryLabel.trim().length > 0 && (
                  <div className="triage-summary">{lastVerdict.summaryLabel}</div>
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
                    return (
                      <div className="task-row" key={task.taskId}>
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
                          </div>
                          {task.latencyMs !== null && (
                            <span className="latency-pill">{task.latencyMs} ms</span>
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
                    <IconChevronRight />
                  </button>
                );
              })}
            </div>
          </section>

          <section>
            <h3 className="section-label">1Password Secrets Health (Non-Secret)</h3>
            {detail.secretHealth.length === 0 ? (
              <div className="kv-list">
                <div className="kv-row">
                  <span className="kv-key">No op:// bindings registered for this spoke.</span>
                </div>
              </div>
            ) : (
              <div className="secret-list">
                {detail.secretHealth.map((binding) => (
                  <div className="secret-row" key={binding.refUri}>
                    <div style={{ display: "flex", alignItems: "center", gap: "8px", minWidth: 0 }}>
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
            <div className="route-grid" role="radiogroup" aria-label="Route policy">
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
                    <span className="route-option-sub">{option.description}</span>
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
