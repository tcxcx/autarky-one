import type { ScreenTriageView } from "../generated";
import { SCREEN_ACTION_META } from "../lib/catalog";

interface ScreenVerdictProps {
  verdict: ScreenTriageView;
  onOpenSpoke?: (spokeId: string) => void;
}

export function ScreenVerdict({ verdict, onOpenSpoke }: ScreenVerdictProps) {
  const { spokeId } = verdict;
  const action = SCREEN_ACTION_META[verdict.recommendedAction];
  return (
    <div>
      {verdict.summaryLabel.trim().length > 0 && (
        <div className="line-item-title">{verdict.summaryLabel}</div>
      )}
      <div className="meta-row">
        {verdict.blockedByPrivacy ? (
          <span className="state" data-tone="warn">
            Blocked by privacy boundary
          </span>
        ) : (
          <>
            <span className="state" data-tone={action.tone}>
              {action.label}
            </span>
            <span className="mono">
              {Math.round(verdict.actionableProb * 100)}% actionable
            </span>
            <span className="mono">{verdict.urgencyScore.toFixed(1)} / 4.0</span>
            <span className="mono">{verdict.latencyMs} ms</span>
          </>
        )}
        {verdict.appName.trim().length > 0 && <span>{verdict.appName}</span>}
        {spokeId && onOpenSpoke && (
          <button
            type="button"
            className="link-btn mono"
            onClick={() => onOpenSpoke(spokeId)}
          >
            {spokeId}
          </button>
        )}
      </div>
    </div>
  );
}
