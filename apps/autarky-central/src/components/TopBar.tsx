import { useMemo, useState } from "react";
import type { DeviceCardView, KillSwitchState } from "../generated";
import type { ConnectionMode } from "../lib/brainClient";
import { CONNECTION_META, HALT_SOURCE_LABELS } from "../lib/catalog";
import { buildCommandExample, detectMentionedNodes } from "../lib/nodePreview";
import {
  IconGrid,
  IconList,
  IconMic,
  IconPlus,
  IconSliders,
} from "./Icons";

export type ViewMode = "grid" | "list";

interface TopBarProps {
  fleetId: string;
  library: readonly DeviceCardView[];
  mode: ConnectionMode;
  brainHost: string;
  onRetryConnection: () => void;
  viewMode: ViewMode;
  onViewModeChange: (next: ViewMode) => void;
  listening: boolean;
  speaking: boolean;
  killSwitch: KillSwitchState;
  onOpenSettings: () => void;
  onOpenAddDevice: () => void;
  onToggleMic: () => void;
  onToggleKillSwitch: () => void;
  onBroadcast: (text: string) => boolean;
}

export function TopBar({
  fleetId,
  library,
  mode,
  brainHost,
  onRetryConnection,
  viewMode,
  onViewModeChange,
  listening,
  speaking,
  killSwitch,
  onOpenSettings,
  onOpenAddDevice,
  onToggleMic,
  onToggleKillSwitch,
  onBroadcast,
}: TopBarProps) {
  const [broadcastText, setBroadcastText] = useState("");

  const detectedTargets = useMemo(
    () => detectMentionedNodes(broadcastText, library),
    [broadcastText, library],
  );

  const connection = CONNECTION_META[mode];
  const voiceLabel = speaking
    ? "Speaking response"
    : listening
      ? "Listening"
      : "Evaristo standby";

  const handleBroadcastSubmit = (event: React.FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const trimmed = broadcastText.trim();
    if (!trimmed) {
      return;
    }
    if (onBroadcast(trimmed)) {
      setBroadcastText("");
    }
  };

  return (
    <div className="top-chrome">
      {mode !== "live" && mode !== "connecting" && (
        <div className="connection-banner" data-banner="connection" role="alert">
          <strong>{connection.title}</strong>
          <span>{connection.detail}</span>
          <button type="button" className="link-btn" onClick={onRetryConnection}>
            Retry now
          </button>
        </div>
      )}
      {killSwitch.halted && (
        <div className="emergency-banner" role="alert">
          <div className="emergency-banner-copy">
            <span>Global kill-switch active</span>
            <span className="mono">
              epoch {killSwitch.epoch}
              {killSwitch.source
                ? ` · ${HALT_SOURCE_LABELS[killSwitch.source]}`
                : ""}
            </span>
          </div>
          <button
            type="button"
            className="emergency-reset-btn"
            onClick={onToggleKillSwitch}
          >
            Reset fleet
          </button>
        </div>
      )}

      <header className="topbar">
        <div className="topbar-inner">
          <div className="brand-lockup">
            <span className="brand-title">
              autarky<span> central</span>
            </span>
            <div className="meta-row topbar-status">
              <span className="mono" title={`Active fleet namespace: ${fleetId}`}>
                {fleetId}
              </span>
              <span
                className="state"
                data-tone={connection.tone}
                title="Transport status"
              >
                {connection.label}
              </span>
              <span className="hide-narrow">
                Brain <span className="mono">{brainHost}</span>
              </span>
            </div>
          </div>

          <div className="topbar-actions">
            <button
              type="button"
              className="nav-key"
              onClick={onOpenSettings}
              aria-label="Open settings"
              title="Settings and themes (t)"
            >
              <IconSliders />
              <span>settings</span>
            </button>

            <div className="view-toggle" role="group" aria-label="Layout view">
              <button
                type="button"
                className="nav-key"
                data-active={viewMode === "grid"}
                aria-pressed={viewMode === "grid"}
                onClick={() => onViewModeChange("grid")}
                aria-label="Grid view"
                title="Grid view"
              >
                <IconGrid />
                <span>grid</span>
              </button>
              <button
                type="button"
                className="nav-key"
                data-active={viewMode === "list"}
                aria-pressed={viewMode === "list"}
                onClick={() => onViewModeChange("list")}
                aria-label="List view"
                title="List view"
              >
                <IconList />
                <span>list</span>
              </button>
            </div>

            <button
              type="button"
              className="accent-btn add-btn"
              onClick={onOpenAddDevice}
              aria-label="Add Device"
              title="Add device (+)"
            >
              <IconPlus />
              <span>Add Device</span>
            </button>
          </div>
        </div>

        <div className="command-row" role="group" aria-label="Quick actions">
          <div className="command-bar">
            <button
              type="button"
              className="command-key"
              onClick={onToggleMic}
              aria-pressed={listening}
              aria-label={listening ? "Mute Evaristo mic" : "Listen with Evaristo mic"}
              title={listening ? "Mute mic" : "Turn on mic"}
            >
              <IconMic />
              <span className="status-dot" data-live={listening || speaking} />
              <span className="key-label" role="status">
                {voiceLabel}
              </span>
            </button>

            <form className="command-form" onSubmit={handleBroadcastSubmit}>
              <input
                type="text"
                className="command-input"
                value={broadcastText}
                onChange={(event) => setBroadcastText(event.target.value)}
                placeholder={buildCommandExample(library)}
                aria-label="Broadcast command"
              />
              <button type="submit" className="command-key">
                Send
              </button>
            </form>

            <button
              type="button"
              className="command-key"
              data-tone="halt"
              data-solid={killSwitch.halted}
              onClick={onToggleKillSwitch}
              aria-label={
                killSwitch.halted ? "Reset kill-switch" : "Trigger kill-switch"
              }
              title={
                killSwitch.halted
                  ? "All spokes halted"
                  : "Halt input, voice and watcher"
              }
            >
              <span>{killSwitch.halted ? "Reset" : "Halt"}</span>
              {!killSwitch.halted && <span className="kbd-cap">Esc</span>}
            </button>
          </div>

          {detectedTargets.length > 0 && (
            <div className="target-strip meta-row" aria-label="Detected target nodes">
              <span>Targets:</span>
              {detectedTargets.map((target) => (
                <span
                  key={target.id}
                  className="target-chip mono"
                  data-online={target.online}
                >
                  <span className="status-dot" data-online={target.online} />
                  {target.ordinal !== null ? `#${target.ordinal} ` : ""}
                  {target.id}
                </span>
              ))}
            </div>
          )}
        </div>
      </header>
    </div>
  );
}
