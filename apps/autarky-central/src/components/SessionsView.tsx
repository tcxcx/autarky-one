import { useState } from "react";
import type {
  SessionStatus,
  SessionSummaryView,
  TurnSummary,
} from "../generated";
import { SESSION_STATUS_META } from "../lib/catalog";

interface SessionsViewProps {
  sessions: readonly SessionSummaryView[];
  recentTurns: readonly TurnSummary[];
  spokeFilter: string | null;
  onClearSpokeFilter: () => void;
  onOpenSpoke: (spokeId: string) => void;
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
  spokeFilter,
  onClearSpokeFilter,
  onOpenSpoke,
}: SessionsViewProps) {
  const [statusFilter, setStatusFilter] = useState<SessionStatus | "all">("all");

  const spokeSessions = spokeFilter
    ? sessions.filter((session) => session.spokeId === spokeFilter)
    : sessions;

  const filteredSessions =
    statusFilter === "all"
      ? spokeSessions
      : spokeSessions.filter((session) => session.status === statusFilter);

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
    </section>
  );
}
