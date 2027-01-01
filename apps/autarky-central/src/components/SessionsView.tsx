import { useState } from "react";
import type {
  ScreenWatcherStatus,
  SessionStatus,
  SessionSummaryView,
  TurnSummary,
} from "../generated";
import { SCREEN_ACTION_META, SESSION_STATUS_META } from "../lib/catalog";

interface SessionsViewProps {
  sessions: readonly SessionSummaryView[];
  recentTurns: readonly TurnSummary[];
  screenWatcher: ScreenWatcherStatus;
  halted: boolean;
  spokeFilter: string | null;
  onClearSpokeFilter: () => void;
  onOpenSpoke: (spokeId: string) => void;
  onToggleScreenWatcher: (enabled: boolean) => void;
  onTriggerScreenTriage: () => void;
}

const STATUS_FILTERS: readonly (SessionStatus | "all")[] = [
  "all",
  "running",
  "needs_attention",
  "blocked",
  "idle",
];

export function SessionsView({
  sessions,
  recentTurns,
  screenWatcher,
  halted,
  spokeFilter,
  onClearSpokeFilter,
  onOpenSpoke,
  onToggleScreenWatcher,
  onTriggerScreenTriage,
}: SessionsViewProps) {
  const [statusFilter, setStatusFilter] = useState<SessionStatus | "all">("all");

  const spokeSessions = spokeFilter
    ? sessions.filter((session) => session.spokeId === spokeFilter)
    : sessions;

  const filteredSessions =
    statusFilter === "all"
      ? spokeSessions
      : spokeSessions.filter((session) => session.status === statusFilter);

  const lastVerdict = screenWatcher.lastVerdict;

  return (
    <section aria-label="Active sessions and Evaristo log">
      <div className="section-header">
        <div className="section-title-block">
          <h1>Sessions</h1>
          <p className="section-subtitle">
            Live Orca chats, terminals, and worktrees alongside Evaristo&apos;s scrubbed voice log.
          </p>
        </div>

        <div className="filter-row">
          {spokeFilter && (
            <button
              type="button"
              className="filter-pill spoke-filter-chip"
              data-active="true"
              onClick={onClearSpokeFilter}
              aria-label={`Clear spoke filter ${spokeFilter}`}
            >
              <span>Spoke: {spokeFilter}</span>
              <span aria-hidden="true">×</span>
            </button>
          )}
          <div className="filter-row" role="tablist" aria-label="Filter sessions by status">
            {STATUS_FILTERS.map((status) => {
              const count =
                status === "all"
                  ? spokeSessions.length
                  : spokeSessions.filter((session) => session.status === status).length;
              const label =
                status === "all" ? "All" : SESSION_STATUS_META[status].label;
              return (
                <button
                  key={status}
                  type="button"
                  role="tab"
                  aria-selected={statusFilter === status}
                  className="filter-pill"
                  data-active={statusFilter === status}
                  onClick={() => setStatusFilter(status)}
                >
                  <span>{label}</span>
                  <span className="pill-count">{count}</span>
                </button>
              );
            })}
          </div>
        </div>
      </div>

      <div className="sessions-layout">
        <div className="panel">
          <div className="panel-header">
            <h2 className="panel-title">Fleet Agent Sessions</h2>
            <span className="mono-tag">{filteredSessions.length} shown</span>
          </div>

          {filteredSessions.length === 0 ? (
            <div className="empty-state">
              <strong>No matching sessions.</strong>
              <span>Switch status filter to inspect idle or blocked worktrees.</span>
            </div>
          ) : (
            filteredSessions.map((session) => {
              const statusMeta = SESSION_STATUS_META[session.status];
              return (
                <div className="session-item" key={session.sessionId}>
                  <div className="session-item-top">
                    <span className="session-title">{session.title}</span>
                    <span className="badge" data-tone={statusMeta.tone}>
                      {statusMeta.label}
                    </span>
                  </div>
                  <div className="session-meta">
                    <span className="mono-tag">{session.provider}</span>
                    <button
                      type="button"
                      className="mono-tag"
                      style={{ cursor: "pointer" }}
                      onClick={() => onOpenSpoke(session.spokeId)}
                    >
                      {session.spokeId}
                    </button>
                    {session.worktree && (
                      <span className="mono-tag">{session.worktree}</span>
                    )}
                    <span className="mono-tag">{session.sessionId}</span>
                  </div>
                </div>
              );
            })
          )}
        </div>

        <div className="sessions-side-stack">
          <section className="panel" aria-label="Clef-Flash Screen Triage">
            <div className="panel-header">
              <h2 className="panel-title">Clef-Flash Screen Triage</h2>
              <span
                className="badge"
                data-tone={screenWatcher.enabled ? "ok" : "muted"}
              >
                {screenWatcher.enabled ? "Active" : "Paused"}
              </span>
            </div>

            <div className="triage-panel-body">
              <div className="endpoint-row">
                <span className="mono-tag">{screenWatcher.backend}</span>
                <span
                  className="badge"
                  data-tone={screenWatcher.blockedCount > 0 ? "warn" : "info"}
                >
                  Blocked by privacy: {screenWatcher.blockedCount}
                </span>
              </div>

              <div className="triage-actions">
                <button
                  type="button"
                  className="ghost-btn"
                  disabled={halted && !screenWatcher.enabled}
                  onClick={() => onToggleScreenWatcher(!screenWatcher.enabled)}
                >
                  {screenWatcher.enabled ? "Pause watcher" : "Enable watcher"}
                </button>
                <button
                  type="button"
                  className="primary-btn"
                  disabled={halted}
                  onClick={onTriggerScreenTriage}
                >
                  Triage now
                </button>
              </div>

              {screenWatcher.lastError && screenWatcher.lastError.trim().length > 0 && (
                <div className="triage-verdict" role="alert">
                  <div className="badge-cluster">
                    <span className="badge" data-tone="bad">
                      Triage Error
                    </span>
                  </div>
                  <div className="triage-summary">{screenWatcher.lastError}</div>
                </div>
              )}

              {lastVerdict ? (() => {
                const verdictSpokeId = lastVerdict.spokeId;
                return (
                <div className="triage-verdict">
                  <div className="badge-cluster">
                    {verdictSpokeId && (
                      <button
                        type="button"
                        className="mono-tag"
                        style={{ cursor: "pointer" }}
                        onClick={() => onOpenSpoke(verdictSpokeId)}
                      >
                        {verdictSpokeId}
                      </button>
                    )}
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
                );
              })() : (
                <div className="triage-empty">
                  No verdict recorded yet. Run Triage now to inspect the active screen via Clef-Flash.
                </div>
              )}
            </div>
          </section>

          <div className="panel">
            <div className="panel-header">
              <h2 className="panel-title">Evaristo Decision Log</h2>
              <span className="badge" data-tone="ok">
                Redacted
              </span>
            </div>

            {recentTurns.length === 0 ? (
              <div className="empty-state">
                <strong>No recent voice turns.</strong>
                <span>Trigger the mic or send a fleet broadcast from quick actions.</span>
              </div>
            ) : (
              recentTurns.map((turn) => (
                <div className="turn-item" key={turn.turnId}>
                  <div className="turn-transcript">{turn.transcript}</div>
                  <div className="turn-meta">
                    <span>
                      #{turn.turnId} · {turn.outcomeLabel}
                    </span>
                    <span>{turn.latencyMs} ms</span>
                  </div>
                </div>
              ))
            )}
          </div>
        </div>
      </div>
    </section>
  );
}
