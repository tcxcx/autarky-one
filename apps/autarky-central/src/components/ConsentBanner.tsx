import { useEffect, useState } from "react";
import type { ConsentDecision, PendingConsentView, TaskId } from "../generated";
import { IconShield } from "./Icons";

export interface ConsentBannerProps {
  spokeId: string;
  spokeName: string;
  taskId: TaskId;
  consent: PendingConsentView;
  halted: boolean;
  compact?: boolean;
  nowMs?: number;
  onResolve: (
    spokeId: string,
    taskId: TaskId,
    consentId: number,
    decision: ConsentDecision,
  ) => void;
  onInspectNode?: (spokeId: string) => void;
}

export function shortSessionBootId(sessionBootId: string): string {
  return sessionBootId.length > 10 ? sessionBootId.slice(0, 8) : sessionBootId;
}

export function formatConsentExpiry(
  expiresAtMs: number,
  nowMs: number,
): { expired: boolean; label: string } {
  const remainingMs = expiresAtMs - nowMs;
  if (remainingMs <= 0) {
    return { expired: true, label: "Expired" };
  }
  const totalSeconds = Math.ceil(remainingMs / 1000);
  if (totalSeconds >= 60) {
    const minutes = Math.floor(totalSeconds / 60);
    const seconds = totalSeconds % 60;
    return {
      expired: false,
      label: `Expires in ${minutes}m ${seconds}s`,
    };
  }
  return {
    expired: false,
    label: `Expires in ${totalSeconds}s`,
  };
}

export function ConsentBanner({
  spokeId,
  spokeName,
  taskId,
  consent,
  halted,
  compact = false,
  nowMs,
  onResolve,
  onInspectNode,
}: ConsentBannerProps) {
  const [clockMs, setClockMs] = useState<number>(() => nowMs ?? Date.now());

  useEffect(() => {
    if (nowMs !== undefined) {
      return;
    }
    const timer = window.setInterval(() => {
      setClockMs(Date.now());
    }, 1000);
    return () => window.clearInterval(timer);
  }, [nowMs]);

  const effectiveNow = nowMs ?? clockMs;
  const expiry = formatConsentExpiry(consent.expiresAtMs, effectiveNow);
  const approveDisabled = halted || expiry.expired;
  const approveTitle = halted
    ? "Fleet kill-switch is active. Reset kill-switch before approving."
    : expiry.expired
      ? "Consent request expired. Deny or restart the task."
      : `Approve action on ${spokeId} Display #${consent.target.displayId}`;

  return (
    <section
      className="consent-banner"
      data-compact={compact ? "true" : "false"}
      data-expired={expiry.expired ? "true" : "false"}
      data-halted={halted ? "true" : "false"}
      role="region"
      aria-label={`Consent required for ${spokeName} Display #${consent.target.displayId}`}
    >
      <div className="consent-banner-head">
        <div className="badge-cluster">
          <span className="consent-icon-wrap" aria-hidden="true">
            <IconShield size={14} />
          </span>
          <span className="badge" data-tone={expiry.expired ? "bad" : "warn"}>
            {expiry.expired ? "Consent Expired" : "Consent Required"}
          </span>
          <span className="consent-node-name">{spokeName}</span>
          {halted && (
            <span className="badge" data-tone="bad">
              Fleet Halted
            </span>
          )}
        </div>
        <span className="badge" data-tone={expiry.expired ? "bad" : "info"}>
          {expiry.label}
        </span>
      </div>

      <div className="consent-target-row" aria-label="Exact consent target">
        <span className="mono-tag">{consent.target.spokeId}</span>
        <span className="mono-tag">Display #{consent.target.displayId}</span>
        <span className="mono-tag">
          boot {shortSessionBootId(consent.target.sessionBootId)}
        </span>
        <span className="mono-tag">frame #{consent.frameSeq}</span>
        <span className="mono-tag">task #{taskId}</span>
      </div>

      <div className="consent-action-summary">{consent.actionSummary}</div>
      <div className="consent-risk-reason">
        <span className="consent-risk-label">Risk:</span>{" "}
        <span>{consent.riskReason}</span>
      </div>

      <div className="consent-actions">
        {onInspectNode && (
          <button
            type="button"
            className="ghost-btn consent-action-btn"
            onClick={() => onInspectNode(spokeId)}
          >
            Inspect node
          </button>
        )}
        <div className="consent-decision-group">
          <button
            type="button"
            className="danger-btn consent-action-btn"
            aria-label={`Deny consent #${consent.consentId} on ${spokeName}`}
            onClick={() =>
              onResolve(spokeId, taskId, consent.consentId, "deny")
            }
          >
            Deny
          </button>
          <button
            type="button"
            className="primary-btn consent-action-btn"
            disabled={approveDisabled}
            title={approveTitle}
            aria-label={`Approve consent #${consent.consentId} on ${spokeName}`}
            onClick={() => {
              if ((nowMs ?? Date.now()) >= consent.expiresAtMs) {
                setClockMs(nowMs ?? Date.now());
                return;
              }
              onResolve(spokeId, taskId, consent.consentId, "approve");
            }}
          >
            Approve
          </button>
        </div>
      </div>
    </section>
  );
}
