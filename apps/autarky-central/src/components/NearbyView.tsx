import { useState } from "react";
import type { McuPortView, NearbyCandidateView } from "../generated";
import { CLASS_META, DISCOVERY_META, DISCOVERY_ORDER } from "../lib/catalog";
import { DeviceIllustration } from "./DeviceIllustration";
import { EmptyState } from "./EmptyState";

interface NearbyViewProps {
  candidates: readonly NearbyCandidateView[];
  mcuPorts: readonly McuPortView[];
  halted: boolean;
  onOpenAddDevice: () => void;
  onPair: (candidateId: string, name: string) => void;
  onPingMcu: (port: string) => void;
  onSetMcuPin: (port: string, pin: number, high: boolean) => void;
}

const MAX_GPIO_PIN = 255;

function McuRow({
  entry,
  halted,
  onPing,
  onSetPin,
}: {
  entry: McuPortView;
  halted: boolean;
  onPing: (port: string) => void;
  onSetPin: (port: string, pin: number, high: boolean) => void;
}) {
  const [pinText, setPinText] = useState("");
  const parsedPin = Number.parseInt(pinText, 10);
  const pin = parsedPin >= 0 && parsedPin <= MAX_GPIO_PIN ? parsedPin : null;
  return (
      <div className="candidate-row">
        <div className="candidate-left">
          <div className="device-figure">
            <DeviceIllustration
              deviceClass="microcontroller"
              online={entry.lastStatusTone !== "bad"}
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
            onClick={() => onPing(entry.port)}
          >
            Ping
          </button>
          <input
            type="text"
            inputMode="numeric"
            className="text-input pin-input"
            value={pinText}
            placeholder="Pin"
            aria-label={`GPIO pin on ${entry.port}`}
            disabled={halted}
            onChange={(event) =>
              setPinText(event.target.value.replace(/\D/g, "").slice(0, 3))
            }
          />
          {[true, false].map((high) => (
            <button
              key={String(high)}
              type="button"
              className="ghost-btn"
              disabled={halted || pin === null}
              aria-label={`Set GPIO ${pin ?? "pin"} ${high ? "high" : "low"} on ${entry.port}`}
              onClick={() => {
                if (pin !== null) {
                  onSetPin(entry.port, pin, high);
                }
              }}
            >
              {high ? "High" : "Low"}
            </button>
          ))}
        </div>
      </div>
  );
}

export function NearbyView({
  candidates,
  mcuPorts,
  halted,
  onOpenAddDevice,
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
            Devices the Brain can see that are not paired yet.
          </p>
        </div>
        {candidates.length > 0 && (
          <span className="count">{candidates.length} unassigned</span>
        )}
      </div>

      {grouped.length === 0 ? (
        <EmptyState
          title="Nothing waiting to pair"
          framed
          actions={
            <button type="button" className="primary-btn" onClick={onOpenAddDevice}>
              Add Device
            </button>
          }
        >
          A device appears here when the Brain finds one on your network, or
          plugged into a paired computer.
        </EmptyState>
      ) : (
        grouped.map((group) => (
          <section className="ledger-group" key={group.source}>
            <div className="ledger-head">
              <h2>{group.meta.label}</h2>
              <p>{group.meta.detail}</p>
              <span className="count">{group.items.length} found</span>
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
          <p>Ping a board, or set one of its GPIO pins.</p>
          {mcuPorts.length > 0 && (
            <span className="count">
              {mcuPorts.length} {mcuPorts.length === 1 ? "port" : "ports"}
            </span>
          )}
        </div>

        {mcuPorts.length === 0 ? (
          <div className="quiet-note">
            No USB serial MCU ports detected. Plug in a board, or run{" "}
            <span className="mono">autarky-one mcu scan</span> on a host spoke.
          </div>
        ) : (
          <div>
            {mcuPorts.map((entry) => (
              <McuRow
                key={entry.port}
                entry={entry}
                halted={halted}
                onPing={onPingMcu}
                onSetPin={onSetMcuPin}
              />
            ))}
          </div>
        )}
      </section>
    </section>
  );
}
