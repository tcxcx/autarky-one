import { useEffect, useRef } from "react";
import type { DeviceCardView } from "../generated";
import {
  CLASS_META,
  routePolicyShortLabel,
  transportTone,
} from "../lib/catalog";
import { DeviceIllustration } from "./DeviceIllustration";
import { IconMore } from "./Icons";
import type { ViewMode } from "./TopBar";

interface DeviceCardProps {
  card: DeviceCardView;
  shortcutIndex: number | null;
  viewMode: ViewMode;
  menuOpen: boolean;
  onMenuOpenChange: (open: boolean) => void;
  onOpen: (card: DeviceCardView) => void;
  onSetLocalFirst: (card: DeviceCardView) => void;
  onSetCloudflareFirst: (card: DeviceCardView) => void;
  onCopyEndpoint: (endpoint: string) => void;
}

export function DeviceCard({
  card,
  shortcutIndex,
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
  const tone = transportTone(card.activeTransport, card.online);

  const handleCardClick = () => {
    onOpen(card);
  };

  const handleKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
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
        <span className="mono-tag">{primaryEndpoint.slice(0, 14)}</span>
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

  if (viewMode === "list") {
    return (
      <div
        className="device-row"
        role="button"
        tabIndex={0}
        onClick={handleCardClick}
        onKeyDown={handleKeyDown}
        ref={menuRef}
      >
        <div className="hw-frame-sm">
          <DeviceIllustration
            deviceClass={card.class}
            online={card.online}
            compact
          />
        </div>

        <div style={{ minWidth: 0 }}>
          <div className="device-name-row">
            <span
              className="status-dot"
              data-online={card.online}
              data-pulse={card.evaristoActive && card.online}
            />
            <span className="device-name" style={{ fontSize: "14px" }}>
              {card.name}
            </span>
          </div>
          <div className="device-class-label">{classMeta.shortLabel}</div>
        </div>

        <div className="endpoint-row hide-narrow">
          {card.meshIp && <span className="mono-tag">{card.meshIp}</span>}
          {card.localHost && <span className="mono-tag">{card.localHost}</span>}
        </div>

        <div className="badge-cluster hide-narrow">
          <span className="badge" data-tone={tone}>
            {card.activeTransport}
          </span>
          {card.latencyMs !== null && (
            <span className="latency-pill">{card.latencyMs}ms</span>
          )}
        </div>

        <div className="badge-cluster hide-narrow">
          {card.activeOrcaSessions > 0 && (
            <span className="badge" data-tone="accent">
              {card.activeOrcaSessions} Orca
            </span>
          )}
          {card.evaristoActive && (
            <span className="badge" data-tone="ok">
              Evaristo
            </span>
          )}
        </div>

        <div className="card-controls">
          {shortcutIndex !== null && (
            <span className="kbd-cap">{shortcutIndex}</span>
          )}
          <button
            type="button"
            className="more-btn"
            aria-label={`Actions for ${card.name}`}
            onClick={(event) => {
              event.stopPropagation();
              onMenuOpenChange(!menuOpen);
            }}
          >
            <IconMore />
          </button>
        </div>

        {menuNode}
      </div>
    );
  }

  return (
    <div
      className="device-card"
      data-offline={!card.online}
      role="button"
      tabIndex={0}
      onClick={handleCardClick}
      onKeyDown={handleKeyDown}
      ref={menuRef}
    >
      <div className="device-card-top">
        <div className="device-card-main">
          <div className="hw-frame">
            <DeviceIllustration deviceClass={card.class} online={card.online} />
          </div>
          <div className="device-identity">
            <div className="device-name-row">
              <span
                className="status-dot"
                data-online={card.online}
                data-pulse={card.evaristoActive && card.online}
              />
              <h2 className="device-name">{card.name}</h2>
            </div>
            <div className="device-class-label">
              {classMeta.label} · {routePolicyShortLabel(card.routePolicy)}
            </div>
          </div>
        </div>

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
            onClick={(event) => {
              event.stopPropagation();
              onMenuOpenChange(!menuOpen);
            }}
          >
            <IconMore />
          </button>
        </div>
      </div>

      <div className="endpoint-row">
        {card.meshIp && <span className="mono-tag">{card.meshIp}</span>}
        {card.localHost && <span className="mono-tag">{card.localHost}</span>}
      </div>

      <div className="device-card-footer">
        <div className="badge-cluster">
          <span className="badge" data-tone={tone}>
            {card.activeTransport}
          </span>
          {card.activeOrcaSessions > 0 && (
            <span className="badge" data-tone="accent">
              {card.activeOrcaSessions}{" "}
              {card.activeOrcaSessions === 1 ? "session" : "sessions"}
            </span>
          )}
          {card.evaristoActive && card.online && (
            <span className="badge" data-tone="ok">
              Evaristo active
            </span>
          )}
        </div>
        <span className="latency-pill">
          {card.latencyMs !== null
            ? `${card.latencyMs} ms`
            : card.online
              ? "online"
              : "unreachable"}
        </span>
      </div>

      {menuNode}
    </div>
  );
}
