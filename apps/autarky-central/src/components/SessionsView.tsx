import { useState } from "react";
import type {
  ScreenWatcherStatus,
  SessionStatus,
  SessionSummaryView,
  TurnSummary,
} from "../generated";
import { SESSION_STATUS_META } from "../lib/catalog";
import { EmptyState } from "./EmptyState";
import { ScreenVerdict } from "./ScreenVerdict";

interface SessionsViewProps {
  sessions: readonly SessionSummaryView[];
  onlineCount: number;
  deviceCount: number;
  recentTurns: readonly TurnSummary[];
  screenWatcher: ScreenWatcherStatus;
  halted: boolean;
  spokeFilter: string | null;
  onClearSpokeFilter: () => void;
  onOpenSpoke: (spokeId: string) => void;
  onToggleScreenWatcher: (enabled: boolean) => void;
  onTriggerScreenTriage: () => void;
}

const STATUS_ORDER: readonly SessionStatus[] = [
  "running",
  "needs_attention",
  "blocked",
  "idle",
];

export function SessionsView({
  sessions,
  onlineCount,
  deviceCount,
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

  const visibleStatuses = STATUS_ORDER.map((status) => ({
    status,
    label: SESSION_STATUS_META[status].label,
    count: spokeSessions.filter((session) => session.status === status).length,
  })).filter((item) => item.count > 0);

  const activeStatus = visibleStatuses.some((item) => item.status === statusFilter)
    ? statusFilter
    : "all";

  const filteredSessions =
    activeStatus === "all"
      ? spokeSessions
      : spokeSessions.filter((session) => session.status === activeStatus);

  const filterTabs: readonly {
    status: SessionStatus | "all";
    label: string;
    count: number;
  }[] = [
    { status: "all", label: "All", count: spokeSessions.length },
    ...visibleStatuses,
  ];

  const lastVerdict = screenWatcher.lastVerdict;

  return (
    <section aria-label="Active sessions and Evaristo log">
      <div className="section-header">
        <div>
          <h1>Sessions</h1>
          <p className="section-subtitle">
            Orca chats, terminals and worktrees, with Evaristo&apos;s scrubbed voice log.
          </p>
        </div>

        <div className="filter-row">
          {spokeFilter && (
            <button
              type="button"
              className="filter-tab mono"
              data-active="true"
              onClick={onClearSpokeFilter}
              aria-label={`Clear spoke filter ${spokeFilter}`}
            >
              <span>Spoke: {spokeFilter}</span>
              <span aria-hidden="true">×</span>
            </button>
          )}
          {visibleStatuses.length > 1 && (
            <div className="filter-row" role="tablist" aria-label="Filter sessions by status">
              {filterTabs.map(({ status, label, count }) => (
                <button
                  key={status}
                  type="button"
                  role="tab"
                  aria-selected={activeStatus === status}
                  className="filter-tab"
                  data-active={activeStatus === status}
                  onClick={() => setStatusFilter(status)}
                >
                  <span>{label}</span>
                  <span className="count">{count}</span>
                </button>
              ))}
            </div>
          )}
        </div>
      </div>

      <div className="sessions-layout">
        <section aria-label="Fleet agent sessions">
          <div className="block-head">
            <h2>Agent sessions</h2>
            {filteredSessions.length > 0 && (
              <span className="count">{filteredSessions.length} shown</span>
            )}
          </div>

          {filteredSessions.length === 0 ? (
            spokeFilter ? (
              <EmptyState
                title={`No sessions on ${spokeFilter}`}
                actions={
                  <button
                    type="button"
                    className="ghost-btn"
                    onClick={onClearSpokeFilter}
                  >
                    Show all devices
                  </button>
                }
              >
                This device is not reporting any agent sessions.
              </EmptyState>
            ) : (
              <EmptyState title="No agent sessions">
                {deviceCount === 0
                  ? "Pair a device first. Its agent sessions appear here."
                  : `Sessions appear here when an online device reports one. ${onlineCount} of ${deviceCount} devices online.`}
              </EmptyState>
            )
          ) : (
            filteredSessions.map((session) => {
              const statusMeta = SESSION_STATUS_META[session.status];
              return (
                <div className="line-item" key={session.sessionId}>
                  <div className="line-item-top">
                    <span className="line-item-title">{session.title}</span>
                    <span className="state" data-tone={statusMeta.tone}>
                      {statusMeta.label}
                    </span>
                  </div>
                  <div className="meta-row">
                    <button
                      type="button"
                      className="link-btn mono"
                      onClick={() => onOpenSpoke(session.spokeId)}
                    >
                      {session.spokeId}
                    </button>
                    <span>{session.provider}</span>
                    {session.worktree && (
                      <span className="mono">{session.worktree}</span>
                    )}
                    <span className="mono">{session.sessionId}</span>
                  </div>
                </div>
              );
            })
          )}
        </section>

        <div className="sessions-side-stack">
          <section aria-label="Screen watcher">
            <div className="block-head">
              <h2>Screen watcher</h2>
              <span
                className="state"
                data-tone={screenWatcher.enabled ? "ok" : "muted"}
              >
                {screenWatcher.enabled ? "Active" : "Paused"}
              </span>
            </div>

            <div className="triage-body">
              <div className="meta-row">
                <span className="mono">{screenWatcher.backend}</span>
                <span
                  className="state"
                  data-tone={screenWatcher.blockedCount > 0 ? "warn" : "muted"}
                >
                  Blocked by privacy: {screenWatcher.blockedCount}
                </span>
              </div>

              <div className="button-row">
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
                <div role="alert" className="state" data-tone="bad">
                  Triage error: {screenWatcher.lastError}
                </div>
              )}

              {lastVerdict ? (
                <ScreenVerdict verdict={lastVerdict} onOpenSpoke={onOpenSpoke} />
              ) : (
                <div className="quiet-note">
                  {screenWatcher.enabled
                    ? "Watching. No verdict yet."
                    : "No verdict yet. Turn the watcher on, or triage the screen once."}
                </div>
              )}
            </div>
          </section>

          <section aria-label="Evaristo decision log">
            <div className="block-head">
              <h2>Evaristo log</h2>
            </div>

            {recentTurns.length === 0 ? (
              <EmptyState title="Nothing said yet">
                Commands you speak or type are logged here after the Brain
                redacts them.
              </EmptyState>
            ) : (
              recentTurns.map((turn) => (
                <div className="line-item" key={turn.turnId}>
                  <div className="line-item-title">{turn.transcript}</div>
                  <div className="meta-row">
                    <span className="mono">#{turn.turnId}</span>
                    <span className="mono">{turn.outcomeLabel}</span>
                    <span className="mono">{turn.latencyMs} ms</span>
                  </div>
                </div>
              ))
            )}
          </section>
        </div>
      </div>
    </section>
  );
}
