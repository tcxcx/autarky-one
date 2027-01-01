import { useEffect, useMemo, useRef, useState } from "react";
import type { DeviceCardView, KillSwitchState } from "../generated";
import type { ConnectionMode } from "../lib/brainClient";
import { HALT_SOURCE_LABELS } from "../lib/catalog";
import { detectMentionedNodes } from "../lib/nodePreview";
import {
  IconBolt,
  IconBrand,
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
  viewMode: ViewMode;
  onViewModeChange: (next: ViewMode) => void;
  listening: boolean;
  speaking: boolean;
  killSwitch: KillSwitchState;
  quickOpen: boolean;
  onQuickOpenChange: (open: boolean) => void;
  onOpenSettings: () => void;
  onOpenAddDevice: () => void;
  onToggleMic: () => void;
  onToggleKillSwitch: () => void;
  onBroadcast: (text: string) => void;
}

export function TopBar({
  fleetId,
  library,
  mode,
  viewMode,
  onViewModeChange,
  listening,
  speaking,
  killSwitch,
  quickOpen,
  onQuickOpenChange,
  onOpenSettings,
  onOpenAddDevice,
  onToggleMic,
  onToggleKillSwitch,
  onBroadcast,
}: TopBarProps) {
  const [broadcastText, setBroadcastText] = useState("");
  const popoverRef = useRef<HTMLDivElement | null>(null);

  const detectedTargets = useMemo(
    () => detectMentionedNodes(broadcastText, library),
    [broadcastText, library],
  );

  useEffect(() => {
    if (!quickOpen) {
      return;
    }
    const handlePointer = (event: MouseEvent) => {
      if (
        popoverRef.current &&
        event.target instanceof Node &&
        !popoverRef.current.contains(event.target)
      ) {
        onQuickOpenChange(false);
      }
    };
    document.addEventListener("mousedown", handlePointer);
    return () => {
      document.removeEventListener("mousedown", handlePointer);
    };
  }, [onQuickOpenChange, quickOpen]);

  const connectionLabel =
    mode === "live"
      ? "Cloudflare One Mesh 100.96.0.0/12"
      : mode === "connecting"
        ? "Connecting to Brain"
        : "Preview Mode";

  const handleBroadcastSubmit = (event: React.FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const trimmed = broadcastText.trim();
    if (!trimmed) {
      return;
    }
    onBroadcast(trimmed);
    setBroadcastText("");
    onQuickOpenChange(false);
  };

  return (
    <>
      {killSwitch.halted && (
        <div className="emergency-banner" role="alert">
          <div className="emergency-banner-copy">
            <span>Global kill-switch active</span>
            <span className="emergency-banner-meta">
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
          <div className="brand-group">
            <div className="brand-mark">
              <IconBrand size={16} />
            </div>
            <span className="brand-title">AUTARKY CENTRAL</span>
            <span
              className="fleet-pill"
              data-named={fleetId !== "default"}
              title={`Active fleet namespace: ${fleetId}`}
            >
              Fleet: {fleetId}
            </span>
            <span className="conn-pill" title="Transport status">
              <span className="conn-dot" data-mode={mode} />
              <span>{connectionLabel}</span>
            </span>
          </div>

          <div className="topbar-actions" ref={popoverRef}>
            <button
              type="button"
              className="icon-btn"
              onClick={onOpenSettings}
              aria-label="Open settings"
              title="Settings & themes (t)"
            >
              <IconSliders />
            </button>

            <button
              type="button"
              className="icon-btn"
              data-active={quickOpen || listening}
              data-alert={killSwitch.halted}
              onClick={() => onQuickOpenChange(!quickOpen)}
              aria-expanded={quickOpen}
              aria-label="Quick actions"
              title="Quick actions"
            >
              <IconBolt />
            </button>

            <div className="segmented-toggle" role="group" aria-label="Layout view">
              <button
                type="button"
                className="seg-btn"
                data-active={viewMode === "grid"}
                onClick={() => onViewModeChange("grid")}
                aria-label="Grid view"
                title="Grid view"
              >
                <IconGrid />
              </button>
              <button
                type="button"
                className="seg-btn"
                data-active={viewMode === "list"}
                onClick={() => onViewModeChange("list")}
                aria-label="List view"
                title="List view"
              >
                <IconList />
              </button>
            </div>

            <button
              type="button"
              className="primary-btn"
              onClick={onOpenAddDevice}
              title="Add device (+)"
            >
              <IconPlus />
              <span>Add Device</span>
            </button>

            {quickOpen && (
              <div className="quick-popover" role="dialog" aria-label="Quick actions">
                <h2 className="popover-title">Quick actions</h2>

                <div className="popover-row">
                  <div>
                    <div className="popover-row-label">Evaristo live mic</div>
                    <div className="popover-row-sub">
                      {speaking
                        ? "Speaking response"
                        : listening
                          ? "Listening (EN / ES)"
                          : "Standby · Push-to-talk ready"}
                    </div>
                  </div>
                  <button
                    type="button"
                    className={listening ? "primary-btn" : "ghost-btn"}
                    onClick={onToggleMic}
                  >
                    <IconMic size={14} />
                    <span>{listening ? "Mute" : "Listen"}</span>
                  </button>
                </div>

                <div className="broadcast-block">
                  <form className="broadcast-form" onSubmit={handleBroadcastSubmit}>
                    <input
                      type="text"
                      className="text-input"
                      value={broadcastText}
                      onChange={(event) => setBroadcastText(event.target.value)}
                      placeholder="node 1 check tests, node 2 inspect logs, node 3 triage screen..."
                      aria-label="Broadcast command"
                    />
                    <button type="submit" className="ghost-btn">
                      Send
                    </button>
                  </form>
                  {detectedTargets.length > 0 && (
                    <div
                      className="target-preview-strip"
                      aria-label="Detected target nodes"
                    >
                      <span className="target-preview-label">Targets:</span>
                      {detectedTargets.map((target) => (
                        <span
                          key={target.id}
                          className="target-chip"
                          data-online={target.online}
                        >
                          <span
                            className="status-dot"
                            data-online={target.online}
                          />
                          <span>
                            {target.ordinal !== null ? `#${target.ordinal} ` : ""}
                            {target.id}
                          </span>
                        </span>
                      ))}
                    </div>
                  )}
                </div>

                <div className="popover-row">
                  <div>
                    <div className="popover-row-label">Kill-switch (&lt;10ms)</div>
                    <div className="popover-row-sub">
                      {killSwitch.halted
                        ? "All spokes halted"
                        : "Halt input, voice & watcher"}
                    </div>
                  </div>
                  <div className="halt-action-group">
                    {!killSwitch.halted && (
                      <span className="kbd-cap" title="Global halt shortcut when no modal is open">
                        Esc
                      </span>
                    )}
                    <button
                      type="button"
                      className="danger-btn"
                      data-solid={killSwitch.halted}
                      onClick={onToggleKillSwitch}
                    >
                      {killSwitch.halted ? "Reset" : "Halt"}
                    </button>
                  </div>
                </div>
              </div>
            )}
          </div>
        </div>
      </header>
    </>
  );
}
