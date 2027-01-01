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
        <div>
          <h1>Nearby</h1>
          <p className="section-subtitle">
            Unassigned devices found over Cloudflare One, LAN mDNS, USB Serial and BLE.
          </p>
        </div>
        <span className="count">{candidates.length} unassigned</span>
      </div>

      {grouped.length === 0 ? (
        <div className="empty-state" data-framed="true">
          <strong>No unassigned devices waiting.</strong>
          <span>
            Enroll a machine in Cloudflare One, or plug a board into any paired spoke.
          </span>
        </div>
      ) : (
        grouped.map((group) => (
          <section className="ledger-group" key={group.source}>
            <div className="ledger-head">
              <h2>{group.meta.label}</h2>
              <p>{group.meta.detail}</p>
              <span className="count">{group.meta.badge}</span>
            </div>

            <div>
              {group.items.map((candidate) => {
                const draftName =
                  nameOverrides[candidate.candidateId] ?? candidate.suggestedName;
                return (
                  <div className="candidate-row" key={candidate.candidateId}>
                    <div className="candidate-left">
                      <div className="device-figure">
                        <DeviceIllustration
                          deviceClass={candidate.class}
                          online
                          compact
                        />
                      </div>
                      <div className="candidate-copy">
                        <div className="device-name">{candidate.suggestedName}</div>
                        <div className="meta-row">
                          <span>{CLASS_META[candidate.class].shortLabel}</span>
                          <span className="mono">{candidate.endpointHint}</span>
                          {candidate.bridgeSpoke && (
                            <span>
                              via <span className="mono">{candidate.bridgeSpoke}</span>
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
                        aria-label={`Pair ${candidate.suggestedName}`}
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
          </section>
        ))
      )}

      <section className="ledger-group" aria-label="USB Serial MCU Bridges">
        <div className="ledger-head">
          <h2>USB Serial MCU bridges</h2>
          <p>Framed serial ping and GPIO 13 control over host USB bridges.</p>
          <span className="count">
            {mcuPorts.length} {mcuPorts.length === 1 ? "port" : "ports"}
          </span>
        </div>

        {mcuPorts.length === 0 ? (
          <div className="quiet-note">
            No USB serial MCU ports detected. Plug in a board, or run{" "}
            <span className="mono">autarky-one mcu scan</span> on a host spoke.
          </div>
        ) : (
          <div>
            {mcuPorts.map((entry) => (
              <div className="candidate-row" key={entry.port}>
                <div className="candidate-left">
                  <div className="device-figure">
                    <DeviceIllustration
                      deviceClass="microcontroller"
                      online={!halted}
                      compact
                    />
                  </div>
                  <div className="candidate-copy">
                    <div className="device-name">{entry.label}</div>
                    <div className="meta-row">
                      <span className="mono">{entry.port}</span>
                      {entry.lastStatus && (
                        <span className="state" data-tone={entry.lastStatusTone ?? "ok"}>
                          {entry.lastStatus}
                        </span>
                      )}
                      {entry.lastTelemetry && (
                        <span className="mono">{entry.lastTelemetry}</span>
                      )}
                    </div>
                  </div>
                </div>

                <div className="candidate-right">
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
