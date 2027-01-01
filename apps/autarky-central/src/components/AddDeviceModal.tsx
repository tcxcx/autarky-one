import { useState } from "react";
import type { DeviceClass } from "../generated";
import type { PairInviteState } from "../lib/brainClient";
import { CLASS_META, ONBOARDING_CLASSES } from "../lib/catalog";
import { DeviceIllustration } from "./DeviceIllustration";
import { IconClose, IconCopy, IconShield } from "./Icons";

interface AddDeviceModalProps {
  invite: PairInviteState | null;
  onMintInvite: (deviceClass: DeviceClass) => void;
  onCopy: (text: string, label: string) => void;
  onClose: () => void;
}

export function AddDeviceModal({
  invite,
  onMintInvite,
  onCopy,
  onClose,
}: AddDeviceModalProps) {
  const [selectedClass, setSelectedClass] =
    useState<DeviceClass>(invite?.deviceClass ?? "linux_omarchy");

  const meta = CLASS_META[selectedClass];
  const isMcu = selectedClass === "microcontroller";
  const activeInvite = invite && invite.deviceClass === selectedClass ? invite : null;

  return (
    <div
      className="modal-backdrop"
      data-instant="false"
      role="dialog"
      aria-modal="true"
      aria-label="Add device onboarding"
      onClick={onClose}
    >
      <div
        className="modal-sheet"
        data-animated="true"
        onClick={(event) => event.stopPropagation()}
      >
        <div className="modal-header">
          <div>
            <h2 className="sheet-title">Add Device</h2>
            <p className="sheet-sub">
              Mint a single-use Ed25519 pairing invite over Cloudflare One Mesh.
            </p>
          </div>
          <button
            type="button"
            className="icon-btn"
            onClick={onClose}
            aria-label="Close add device modal"
          >
            <IconClose />
          </button>
        </div>

        <div className="modal-body">
          <section>
            <h3 className="section-label">1. Target Device Class</h3>
            <div className="class-picker-grid">
              {ONBOARDING_CLASSES.map((deviceClass) => {
                const classMeta = CLASS_META[deviceClass];
                return (
                  <button
                    key={deviceClass}
                    type="button"
                    className="class-tile"
                    data-active={selectedClass === deviceClass}
                    onClick={() => setSelectedClass(deviceClass)}
                  >
                    <DeviceIllustration deviceClass={deviceClass} online compact />
                    <div>
                      <div className="capability-title">{classMeta.label}</div>
                      <div className="capability-desc">{classMeta.subtitle}</div>
                    </div>
                  </button>
                );
              })}
            </div>
          </section>

          <section>
            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: "12px" }}>
              <h3 className="section-label" style={{ margin: 0 }}>2. Pairing Invite</h3>
              <button
                type="button"
                className="primary-btn"
                onClick={() => onMintInvite(selectedClass)}
              >
                {activeInvite ? "Re-mint token" : "Generate invite"}
              </button>
            </div>
          </section>

          {isMcu ? (
            <section className="panel" style={{ padding: "14px" }}>
              <div className="capability-title" style={{ marginBottom: "6px" }}>
                Zero-network USB / BLE setup
              </div>
              <ol className="steps-list">
                {meta.onboardingSteps.map((step) => (
                  <li key={step}>{step}</li>
                ))}
              </ol>
              {activeInvite && (
                <div className="copy-row" style={{ marginTop: "12px" }}>
                  <div className="copy-header">
                    <span>USB discovery</span>
                    <button
                      type="button"
                      className="ghost-btn"
                      style={{ height: "26px", fontSize: "11px" }}
                      onClick={() => onCopy(activeInvite.shellCommand, "USB discovery")}
                    >
                      <IconCopy />
                      <span>Copy</span>
                    </button>
                  </div>
                  <div className="code-block">{activeInvite.shellCommand}</div>
                </div>
              )}
            </section>
          ) : activeInvite ? (
            <section>
              <h3 className="section-label">3. Run Bootstrap Command</h3>
              <div style={{ display: "flex", flexDirection: "column", gap: "10px", minWidth: 0 }}>
                <div className="copy-row">
                  <div className="copy-header">
                    <span>Pairing URI (single-use)</span>
                    <button
                      type="button"
                      className="ghost-btn"
                      style={{ height: "24px", fontSize: "11px", padding: "0 8px" }}
                      onClick={() => onCopy(activeInvite.uri, "Pairing URI")}
                    >
                      <IconCopy />
                      <span>Copy</span>
                    </button>
                  </div>
                  <div className="code-block">{activeInvite.uri}</div>
                </div>

                <div className="copy-row">
                  <div className="copy-header">
                    <span>One-line bootstrap</span>
                    <button
                      type="button"
                      className="ghost-btn"
                      style={{ height: "24px", fontSize: "11px", padding: "0 8px" }}
                      onClick={() => onCopy(activeInvite.shellCommand, "Shell command")}
                    >
                      <IconCopy />
                      <span>Copy</span>
                    </button>
                  </div>
                  <div className="code-block">{activeInvite.shellCommand}</div>
                </div>
              </div>

              <ol className="steps-list" style={{ marginTop: "12px" }}>
                {meta.onboardingSteps.map((step) => (
                  <li key={step}>{step}</li>
                ))}
              </ol>
            </section>
          ) : (
            <section className="panel" style={{ padding: "14px" }}>
              <ol className="steps-list">
                {meta.onboardingSteps.map((step) => (
                  <li key={step}>{step}</li>
                ))}
              </ol>
            </section>
          )}
        </div>

        <div className="modal-footer">
          <span className="security-footer-inline">
            <IconShield />
            <span>Short-lived Ed25519 token · No plaintext secrets embedded</span>
          </span>
          <span className="mono-tag">{meta.shortLabel}</span>
        </div>
      </div>
    </div>
  );
}
