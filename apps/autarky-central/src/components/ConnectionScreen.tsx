import type { ConnectionMode } from "../lib/brainClient";
import { CONNECTION_META } from "../lib/catalog";
import { DeviceIllustration } from "./DeviceIllustration";

interface ConnectionScreenProps {
  mode: ConnectionMode;
  brainHost: string;
  onRetry: () => void;
}

export function ConnectionScreen({
  mode,
  brainHost,
  onRetry,
}: ConnectionScreenProps) {
  const meta = CONNECTION_META[mode];
  const waiting = mode === "connecting" || mode === "live";
  return (
    <main className="connection-screen" data-waiting={waiting}>
      <div className="connection-stage carbon">
        <DeviceIllustration deviceClass="server" online={false} />
        <span className="mono">{brainHost}</span>
      </div>
      <div className="connection-copy" role="status">
        <span className="state" data-tone={meta.tone}>
          {meta.label}
        </span>
        <h1>{meta.title}</h1>
        <p>{meta.detail}</p>
        {mode === "unreachable" && (
          <code className="code-block">autarky-one brain</code>
        )}
        {!waiting && (
          <div className="button-row">
            <button type="button" className="primary-btn" onClick={onRetry}>
              Retry now
            </button>
          </div>
        )}
      </div>
    </main>
  );
}
