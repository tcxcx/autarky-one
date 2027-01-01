import type {
  CapabilityAction,
  DeviceDetailView,
  RoutePolicy,
} from "../generated";
import {
  CAPABILITY_META,
  CAPABILITY_SUPPORT,
  CLASS_META,
  ROUTE_OPTIONS,
  routePolicyKey,
  transportTone,
} from "../lib/catalog";
import { DeviceIllustration } from "./DeviceIllustration";
import { IconChevronRight, IconClose, IconKey, IconShield } from "./Icons";

interface DeviceSheetProps {
  detail: DeviceDetailView;
  halted: boolean;
  onClose: () => void;
  onSetRoute: (spokeId: string, route: RoutePolicy) => void;
  onTriggerCapability: (spokeId: string, capability: CapabilityAction) => void;
}

export function DeviceSheet({
  detail,
  halted,
  onClose,
  onSetRoute,
  onTriggerCapability,
}: DeviceSheetProps) {
  const { card } = detail;
  const classMeta = CLASS_META[card.class];
  const currentRouteKey = routePolicyKey(card.routePolicy);
  const tone = transportTone(card.activeTransport, card.online);

  return (
    <div
      className="modal-backdrop"
      data-instant="false"
      role="dialog"
      aria-modal="true"
      aria-label={`${card.name} details`}
      onClick={onClose}
    >
      <div
        className="modal-sheet"
        data-animated="true"
        onClick={(event) => event.stopPropagation()}
      >
        <div className="modal-header">
          <div className="sheet-hw-header">
            <div className="sheet-hw-frame">
              <DeviceIllustration deviceClass={card.class} online={card.online} />
            </div>
            <div style={{ minWidth: 0 }}>
              <div className="device-name-row">
                <span
                  className="status-dot"
                  data-online={card.online}
                  data-pulse={card.evaristoActive && card.online}
                />
                <h2 className="sheet-title">{card.name}</h2>
              </div>
              <p className="sheet-sub">{detail.osSummary}</p>
              <div className="endpoint-row" style={{ marginTop: "7px" }}>
                <span className="mono-tag">{card.id}</span>
                {card.meshIp && <span className="mono-tag">{card.meshIp}</span>}
                {card.localHost && <span className="mono-tag">{card.localHost}</span>}
                <span className="badge" data-tone={tone}>
                  {card.activeTransport}
                </span>
                {detail.dualBootPair && (
                  <span className="badge" data-tone="accent">
                    Dual-boot: {detail.dualBootPair}
                  </span>
                )}
              </div>
            </div>
          </div>

          <button
            type="button"
            className="icon-btn"
            onClick={onClose}
            aria-label="Close device sheet"
          >
            <IconClose />
          </button>
        </div>

        <div className="modal-body">
          {(detail.chipSummary || detail.loadPct !== null || detail.batteryPct !== null) && (
            <section>
              <h3 className="section-label">Hardware Telemetry</h3>
              <div className="metric-strip">
                <div className="metric-card">
                  <div className="metric-top">
                    <span>CPU / Load</span>
                    <span className="metric-val">
                      {detail.loadPct !== null ? `${detail.loadPct}%` : "offline"}
                    </span>
                  </div>
                  <div className="meter-track">
                    <div
                      className="meter-fill"
                      data-tone={
                        detail.loadPct !== null && detail.loadPct > 75 ? "warn" : "ok"
                      }
                      style={{ width: `${Math.min(100, detail.loadPct ?? 0)}%` }}
                    />
                  </div>
                </div>

                <div className="metric-card">
                  <div className="metric-top">
                    <span>{detail.batteryPct !== null ? "Battery" : "Platform"}</span>
                    <span className="metric-val">
                      {detail.batteryPct !== null
                        ? `${detail.batteryPct}%`
                        : classMeta.shortLabel}
                    </span>
                  </div>
                  <div className="meter-track">
                    <div
                      className="meter-fill"
                      style={{
                        width: `${detail.batteryPct !== null ? detail.batteryPct : 100}%`,
                      }}
                    />
                  </div>
                </div>
              </div>
              {detail.chipSummary && (
                <div style={{ marginTop: "8px", fontSize: "12px", color: "var(--text-muted)" }}>
                  {detail.chipSummary}
                </div>
              )}
            </section>
          )}

          <section>
            <h3 className="section-label">Capabilities</h3>
            <div className="capability-grid">
              {detail.capabilities.map((capability) => {
                const meta = CAPABILITY_META[capability];
                const support = CAPABILITY_SUPPORT[capability];
                if (support === "phase_2") {
                  return (
                    <div
                      key={capability}
                      className="capability-row"
                      data-disabled="true"
                      aria-disabled="true"
                    >
                      <div>
                        <div className="capability-title">{meta.label}</div>
                        <div className="capability-desc">{meta.description}</div>
                      </div>
                      <span className="badge" data-tone="muted">
                        Phase 2
                      </span>
                    </div>
                  );
                }
                const isHaltedTriage = support === "screen_triage" && halted;
                return (
                  <button
                    key={capability}
                    type="button"
                    className="capability-row"
                    disabled={isHaltedTriage}
                    onClick={() => onTriggerCapability(card.id, capability)}
                  >
                    <div>
                      <div className="capability-title">{meta.label}</div>
                      <div className="capability-desc">{meta.description}</div>
                    </div>
                    <IconChevronRight />
                  </button>
                );
              })}
            </div>
          </section>

          <section>
            <h3 className="section-label">1Password Secrets Health (Non-Secret)</h3>
            {detail.secretHealth.length === 0 ? (
              <div className="kv-list">
                <div className="kv-row">
                  <span className="kv-key">No op:// bindings registered for this spoke.</span>
                </div>
              </div>
            ) : (
              <div className="secret-list">
                {detail.secretHealth.map((binding) => (
                  <div className="secret-row" key={binding.refUri}>
                    <div style={{ display: "flex", alignItems: "center", gap: "8px", minWidth: 0 }}>
                      <IconKey />
                      <span className="secret-uri">{binding.refUri}</span>
                    </div>
                    <div className="badge-cluster">
                      <span
                        className="badge"
                        data-tone={binding.healthy ? "ok" : "bad"}
                      >
                        {binding.healthy ? "healthy" : "degraded"}
                      </span>
                      {binding.rateLimitRemaining !== null && (
                        <span className="mono-tag">
                          {binding.rateLimitRemaining} rem
                        </span>
                      )}
                    </div>
                  </div>
                ))}
              </div>
            )}
          </section>

          <section>
            <h3 className="section-label">Smart Route Selector</h3>
            <div className="route-grid" role="radiogroup" aria-label="Route policy">
              {ROUTE_OPTIONS.map((option) => {
                const active = currentRouteKey === option.id;
                return (
                  <button
                    key={option.id}
                    type="button"
                    role="radio"
                    aria-checked={active}
                    className="route-option"
                    data-active={active}
                    onClick={() => onSetRoute(card.id, option.policy)}
                  >
                    <span className="route-option-title">{option.label}</span>
                    <span className="route-option-sub">{option.description}</span>
                  </button>
                );
              })}
            </div>
          </section>
        </div>

        <div className="modal-footer">
          <span className="security-footer-inline">
            <IconShield />
            <span>{detail.securityFooter}</span>
          </span>
          <span className="mono-tag">
            {card.latencyMs !== null
              ? `${card.latencyMs} ms RTT`
              : card.online
                ? "connected"
                : "offline"}
          </span>
        </div>
      </div>
    </div>
  );
}
