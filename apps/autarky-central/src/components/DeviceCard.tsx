import { useEffect, useRef } from "react";
import type { DeviceCardView } from "../generated";
import {
  CLASS_META,
  INTENT_META,
  routePolicyShortLabel,
  TASK_STATUS_META,
} from "../lib/catalog";
import { DeviceIllustration } from "./DeviceIllustration";
import { IconMore } from "./Icons";
import type { ViewMode } from "./TopBar";

interface DeviceCardProps {
  card: DeviceCardView;
  shortcutIndex: number | null;
  isBatchTarget: boolean;
  viewMode: ViewMode;
  menuOpen: boolean;
  onMenuOpenChange: (open: boolean) => void;
  onOpen: (card: DeviceCardView) => void;
  onSetLocalFirst: (card: DeviceCardView) => void;
  onSetCloudflareFirst: (card: DeviceCardView) => void;
  onCopyEndpoint: (endpoint: string) => void;
}

function EvaristoState({ card }: { card: DeviceCardView }) {
  const { activeTask, lastCompletedTask, queuedCount } = card.evaristo;
  const task = activeTask ?? lastCompletedTask;
  if (task) {
    const status = TASK_STATUS_META[task.status];
    return (
      <span className="state" data-tone={status.tone}>
        {status.label}: {INTENT_META[task.intent].label}
        {activeTask && queuedCount > 0 ? ` +${queuedCount}` : ""}
      </span>
    );
  }
  if (card.evaristoActive && card.online) {
    return (
      <span className="state" data-tone="accent">
        Evaristo active
      </span>
    );
  }
  return null;
}

export function DeviceCard({
  card,
  shortcutIndex,
  isBatchTarget,
  viewMode,
  menuOpen,
  onMenuOpenChange,
  onOpen,
  onSetLocalFirst,
  onSetCloudflareFirst,
  onCopyEndpoint,
}: DeviceCardProps) {
  const menuRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!menuOpen) {
      return;
    }
    const handleOutside = (event: MouseEvent) => {
      if (
        menuRef.current &&
        event.target instanceof Node &&
        !menuRef.current.contains(event.target)
      ) {
        onMenuOpenChange(false);
      }
    };
    document.addEventListener("mousedown", handleOutside);
    return () => document.removeEventListener("mousedown", handleOutside);
  }, [menuOpen, onMenuOpenChange]);

  const classMeta = CLASS_META[card.class];
  const primaryEndpoint = card.meshIp ?? card.localHost ?? card.id;
  const latencyLabel =
    card.latencyMs !== null
      ? `${card.latencyMs} ms`
      : card.online
        ? "not measured"
        : "unreachable";

  const handleCardClick = () => {
    onOpen(card);
  };

  const handleKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    if (event.target !== event.currentTarget) {
      return;
    }
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      onOpen(card);
    }
  };

  const menuNode = menuOpen && (
    <div
      className="card-menu"
      role="menu"
      onClick={(event) => event.stopPropagation()}
    >
      <button
        type="button"
        className="menu-item"
        onClick={() => {
          onMenuOpenChange(false);
          onOpen(card);
        }}
      >
        <span>Open device sheet</span>
      </button>
      <button
        type="button"
        className="menu-item"
        onClick={() => {
          onMenuOpenChange(false);
          onCopyEndpoint(primaryEndpoint);
        }}
      >
        <span>Copy endpoint</span>
        <span className="mono">{primaryEndpoint.slice(0, 14)}</span>
      </button>
      {card.tier !== "tier_c_microcontroller" && (
        <>
          <button
            type="button"
            className="menu-item"
            onClick={() => {
              onMenuOpenChange(false);
              onSetLocalFirst(card);
            }}
          >
            <span>Prefer Local mDNS</span>
          </button>
          <button
            type="button"
            className="menu-item"
            onClick={() => {
              onMenuOpenChange(false);
              onSetCloudflareFirst(card);
            }}
          >
            <span>Prefer Cloudflare One</span>
          </button>
        </>
      )}
    </div>
  );

  const activePreviewText = card.evaristo.activeTask
    ? (card.evaristo.activeTask.summary?.trim() ||
        card.evaristo.activeTask.instruction.trim())
    : "";

  const needsAttention =
    card.evaristo.activeTask?.status === "awaiting_consent" ||
    card.evaristo.activeTask?.status === "paused_by_user_takeover";

  const nameNode = (
    <div className="device-name-row">
      <span className="status-dot" data-online={card.online} />
      <h2 className="device-name">{card.name}</h2>
      {card.ordinal !== null && (
        <span className="ordinal">#{card.ordinal}</span>
      )}
    </div>
  );

  const controlsNode = (
    <div className="card-controls">
      {shortcutIndex !== null && (
        <span className="kbd-cap" title={`Press ${shortcutIndex} to open`}>
          {shortcutIndex}
        </span>
      )}
      <button
        type="button"
        className="more-btn"
        aria-label={`Actions for ${card.name}`}
        aria-haspopup="menu"
        aria-expanded={menuOpen}
        onClick={(event) => {
          event.stopPropagation();
          onMenuOpenChange(!menuOpen);
        }}
      >
        <IconMore />
      </button>
    </div>
  );

  const rootProps = {
    "data-offline": !card.online,
    "data-batch-target": isBatchTarget ? "true" : undefined,
    "data-attention": needsAttention ? "true" : undefined,
    role: "button",
    tabIndex: 0,
    onClick: handleCardClick,
    onKeyDown: handleKeyDown,
    ref: menuRef,
  };

  if (viewMode === "list") {
    return (
      <div className="device-row" {...rootProps}>
        <div className="device-figure">
          <DeviceIllustration
            deviceClass={card.class}
            online={card.online}
            compact
          />
        </div>
        <div className="device-identity">
          {nameNode}
          <div className="device-sub">
            {classMeta.shortLabel}
            {card.localHost && (
              <>
                {" · "}
                <span className="mono">{card.localHost}</span>
              </>
            )}
          </div>
        </div>
        <span className="mono hide-narrow">{card.meshIp ?? "no mesh"}</span>
        <span className="device-sub hide-narrow">{card.activeTransport}</span>
        <span className="mono hide-narrow">{latencyLabel}</span>
        <span className="device-sub hide-narrow">
          {card.activeOrcaSessions} Orca
        </span>
        <div className="hide-narrow">
          <EvaristoState card={card} />
        </div>
        {controlsNode}
        {menuNode}
      </div>
    );
  }

  return (
    <div className="device-card" {...rootProps}>
      <div className="device-card-top">
        <div className="device-figure">
          <DeviceIllustration deviceClass={card.class} online={card.online} />
        </div>
        <div className="device-identity">
          {nameNode}
          <div className="device-sub">
            {classMeta.label} · {routePolicyShortLabel(card.routePolicy)}
          </div>
          {card.localHost && (
            <div className="device-sub mono">{card.localHost}</div>
          )}
          <EvaristoState card={card} />
        </div>
        {controlsNode}
      </div>

      <dl className="spec-row">
        <div>
          <dt>Mesh IP</dt>
          <dd className="mono">{card.meshIp ?? "none"}</dd>
        </div>
        <div>
          <dt>Transport</dt>
          <dd>{card.activeTransport}</dd>
        </div>
        <div>
          <dt>Latency</dt>
          <dd className="mono">{latencyLabel}</dd>
        </div>
        <div>
          <dt>Orca</dt>
          <dd className="mono">{card.activeOrcaSessions}</dd>
        </div>
      </dl>

      {activePreviewText.length > 0 && (
        <div className="worker-preview" title={activePreviewText}>
          {activePreviewText}
        </div>
      )}

      {menuNode}
    </div>
  );
}
