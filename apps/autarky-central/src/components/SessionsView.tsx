import { useState } from "react";
import type {
  ScreenWatcherStatus,
  SessionStatus,
  SessionSummaryView,
  TurnSummary,
} from "../generated";
import { SESSION_STATUS_META } from "../lib/catalog";
import { ScreenVerdict } from "./ScreenVerdict";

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
                  className="filter-tab"
                  data-active={statusFilter === status}
                  onClick={() => setStatusFilter(status)}
                >
                  <span>{label}</span>
                  <span className="count">{count}</span>
                </button>
              );
            })}
          </div>
        </div>
      </div>

      <div className="sessions-layout">
        <section aria-label="Fleet agent sessions">
          <div className="block-head">
            <h2>Agent sessions</h2>
            <span className="count">{filteredSessions.length} shown</span>
          </div>

          {filteredSessions.length === 0 ? (
            <div className="empty-state">
              <strong>No matching sessions.</strong>
              <span>Switch the status filter to see idle or blocked worktrees.</span>
            </div>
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
          <section aria-label="Clef-Flash Screen Triage">
            <div className="block-head">
              <h2>Clef-Flash screen watcher</h2>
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
                  No verdict yet. Triage now checks the active screen.
                </div>
              )}
            </div>
          </section>

          <section aria-label="Evaristo decision log">
            <div className="block-head">
              <h2>Evaristo log</h2>
              <span className="quiet-note">Redacted</span>
            </div>

            {recentTurns.length === 0 ? (
              <div className="empty-state">
                <strong>No recent voice turns.</strong>
                <span>Turn on the mic or send a command from the bar above.</span>
              </div>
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
