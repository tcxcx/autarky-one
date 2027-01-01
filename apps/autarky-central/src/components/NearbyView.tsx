import { useState } from "react";
import type { NearbyCandidateView } from "../generated";
import { CLASS_META, DISCOVERY_META, DISCOVERY_ORDER } from "../lib/catalog";
import { DeviceIllustration } from "./DeviceIllustration";

interface NearbyViewProps {
  candidates: readonly NearbyCandidateView[];
  onPair: (candidateId: string, name: string) => void;
}

export function NearbyView({ candidates, onPair }: NearbyViewProps) {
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
    </section>
  );
}
