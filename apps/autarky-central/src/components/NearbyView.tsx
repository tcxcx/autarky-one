import { useState } from "react";
import type { McuPortView, NearbyCandidateView } from "../generated";
import { CLASS_META, DISCOVERY_META, DISCOVERY_ORDER } from "../lib/catalog";
import { DeviceIllustration } from "./DeviceIllustration";

interface NearbyViewProps {
  candidates: readonly NearbyCandidateView[];
  mcuPorts: readonly McuPortView[];
  halted: boolean;
  onPair: (candidateId: string, name: string) => void;
  onPingMcu: (port: string) => void;
  onSetMcuPin: (port: string, pin: number, high: boolean) => void;
}

const MCU_ERROR_KEYWORDS = [
  "error",
  "fail",
  "timeout",
  "denied",
  "halted",
  "refused",
] as const;

function mcuStatusTone(status: string): "ok" | "bad" {
  const lower = status.toLowerCase();
  return MCU_ERROR_KEYWORDS.some((kw) => lower.includes(kw)) ? "bad" : "ok";
}

export function NearbyView({
  candidates,
  mcuPorts,
  halted,
  onPair,
  onPingMcu,
  onSetMcuPin,
}: NearbyViewProps) {
  const [nameOverrides, setNameOverrides] = useState<Record<string, string>>({});

  const grouped = DISCOVERY_ORDER.map((source) => ({
    source,
    meta: DISCOVERY_META[source],
    items: candidates.filter((candidate) => candidate.source === source),
  })).filter((group) => group.items.length > 0);

  return (
    <section aria-label="Nearby auto-discovered devices">
      <div className="section-header">
        <div className="section-title-block">
          <h1>Nearby</h1>
          <p className="section-subtitle">
            Unassigned devices detected across Cloudflare One, LAN mDNS, USB Serial, and BLE.
          </p>
        </div>
        <div className="fleet-stats">
          <span>{candidates.length} unassigned</span>
        </div>
      </div>

      {grouped.length === 0 ? (
        <div className="panel">
          <div className="empty-state">
            <strong>No unassigned devices waiting.</strong>
            <span>
              Enroll a machine in Cloudflare One or plug an Arduino/ESP32 into any paired spoke to surface it here.
            </span>
          </div>
        </div>
      ) : (
        <div className="group-stack">
          {grouped.map((group) => (
            <div className="group-card" key={group.source}>
              <div className="group-header">
                <div>
                  <div className="group-title">{group.meta.label}</div>
                  <div className="group-desc">{group.meta.detail}</div>
                </div>
                <span className="badge" data-tone="info">
                  {group.meta.badge}
                </span>
              </div>

              <div className="candidate-list">
                {group.items.map((candidate) => {
                  const classMeta = CLASS_META[candidate.class];
                  const draftName =
                    nameOverrides[candidate.candidateId] ?? candidate.suggestedName;
                  return (
                    <div className="candidate-row" key={candidate.candidateId}>
                      <div className="candidate-left">
                        <div className="hw-frame-sm">
                          <DeviceIllustration
                            deviceClass={candidate.class}
                            online
                            compact
                          />
                        </div>
                        <div style={{ minWidth: 0 }}>
                          <div className="device-name" style={{ fontSize: "14px" }}>
                            {candidate.suggestedName}
                          </div>
                          <div className="endpoint-row" style={{ marginTop: "4px" }}>
                            <span className="badge">{classMeta.shortLabel}</span>
                            <span className="mono-tag">{candidate.endpointHint}</span>
                            {candidate.bridgeSpoke && (
                              <span className="badge" data-tone="warn">
                                bridge: {candidate.bridgeSpoke}
                              </span>
                            )}
                          </div>
                        </div>
                      </div>

                      <div className="candidate-right">
                        <input
                          type="text"
                          className="text-input candidate-name-input"
                          value={draftName}
                          aria-label={`Device name for ${candidate.suggestedName}`}
                          onChange={(event) =>
                            setNameOverrides((prev) => ({
                              ...prev,
                              [candidate.candidateId]: event.target.value,
                            }))
                          }
                        />
                        <button
                          type="button"
                          className="primary-btn"
                          onClick={() =>
                            onPair(candidate.candidateId, draftName.trim() || candidate.suggestedName)
                          }
                        >
                          Pair
                        </button>
                      </div>
                    </div>
                  );
                })}
              </div>
            </div>
          ))}
        </div>
      )}

      <section className="group-card mcu-section" aria-label="USB Serial MCU Bridges">
        <div className="group-header">
          <div>
            <div className="group-title">USB Serial MCU Bridges</div>
            <div className="group-desc">
              Send framed serial ping and GPIO 13 pin commands over host USB bridges.
            </div>
          </div>
          <span className="badge" data-tone={mcuPorts.length > 0 ? "info" : "muted"}>
            {mcuPorts.length} {mcuPorts.length === 1 ? "port" : "ports"}
          </span>
        </div>

        {mcuPorts.length === 0 ? (
          <div className="empty-state">
            <strong>No USB serial MCU ports detected.</strong>
            <span>
              Run autarky-one mcu scan on a host spoke or plug in a board for USB auto-detection.
            </span>
          </div>
        ) : (
          <div className="candidate-list">
            {mcuPorts.map((entry) => (
              <div className="mcu-row" key={entry.port}>
                <div className="candidate-left">
                  <div className="hw-frame-sm">
                    <DeviceIllustration
                      deviceClass="microcontroller"
                      online={!halted}
                      compact
                    />
                  </div>
                  <div style={{ minWidth: 0 }}>
                    <div className="device-name" style={{ fontSize: "14px" }}>
                      {entry.label}
                    </div>
                    <div className="endpoint-row" style={{ marginTop: "4px" }}>
                      <span className="mono-tag">{entry.port}</span>
                      {entry.lastStatus && (
                        <span className="badge" data-tone={mcuStatusTone(entry.lastStatus)}>
                          {entry.lastStatus}
                        </span>
                      )}
                      {entry.lastTelemetry && (
                        <span className="mono-tag">{entry.lastTelemetry}</span>
                      )}
                    </div>
                  </div>
                </div>

                <div className="mcu-actions">
                  <button
                    type="button"
                    className="ghost-btn"
                    disabled={halted}
                    aria-label={`Ping ${entry.port}`}
                    onClick={() => onPingMcu(entry.port)}
                  >
                    Ping
                  </button>
                  <button
                    type="button"
                    className="ghost-btn"
                    disabled={halted}
                    aria-label={`Set GPIO 13 high on ${entry.port}`}
                    onClick={() => onSetMcuPin(entry.port, 13, true)}
                  >
                    GPIO 13 High
                  </button>
                  <button
                    type="button"
                    className="ghost-btn"
                    disabled={halted}
                    aria-label={`Set GPIO 13 low on ${entry.port}`}
                    onClick={() => onSetMcuPin(entry.port, 13, false)}
                  >
                    GPIO 13 Low
                  </button>
                </div>
              </div>
            ))}
          </div>
        )}
      </section>
    </section>
  );
}
