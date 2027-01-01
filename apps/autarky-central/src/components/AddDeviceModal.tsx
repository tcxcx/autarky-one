import { useEffect, useState } from "react";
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

export function describeInviteExpiry(uri: string, nowMs: number): string {
  const expiresAtMs = Number(/[?&]exp=(\d+)/.exec(uri)?.[1]);
  if (!Number.isFinite(expiresAtMs)) {
    return "Single use";
  }
  const seconds = Math.ceil((expiresAtMs - nowMs) / 1000);
  if (seconds <= 0) {
    return "Invite expired. Create a new one.";
  }
  return `Single use. Expires in ${Math.floor(seconds / 60)}m ${seconds % 60}s`;
}

function CopyBlock({
  label,
  value,
  onCopy,
}: {
  label: string;
  value: string;
  onCopy: () => void;
}) {
  return (
    <div>
      <div className="copy-header">
        <span>{label}</span>
        <button
          type="button"
          className="link-btn"
          aria-label={`Copy ${label}`}
          onClick={onCopy}
        >
          <IconCopy />
          <span>Copy</span>
        </button>
      </div>
      <div className="code-block">{value}</div>
    </div>
  );
}

export function AddDeviceModal({
  invite,
  onMintInvite,
  onCopy,
  onClose,
}: AddDeviceModalProps) {
  const [selectedClass, setSelectedClass] =
    useState<DeviceClass>(invite?.deviceClass ?? "linux_omarchy");

  const [nowMs, setNowMs] = useState(() => Date.now());

  useEffect(() => {
    const timer = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, []);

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
              Create a single-use invite, then run it on the device.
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
            <h3 className="section-label">1. Device class</h3>
            <div className="choice-list" role="radiogroup" aria-label="Device class">
              {ONBOARDING_CLASSES.map((deviceClass) => {
                const classMeta = CLASS_META[deviceClass];
                return (
                  <button
                    key={deviceClass}
                    type="button"
                    role="radio"
                    aria-checked={selectedClass === deviceClass}
                    className="choice"
                    onClick={() => setSelectedClass(deviceClass)}
                  >
                    <span className="radio-mark" />
                    <DeviceIllustration deviceClass={deviceClass} online compact />
                    <span className="choice-copy">
                      <span className="row-title">{classMeta.label}</span>
                      <br />
                      <span className="row-sub">{classMeta.subtitle}</span>
                    </span>
                  </button>
                );
              })}
            </div>
          </section>

          <section>
            <div className="section-head">
              <h3 className="section-label">2. Pairing invite</h3>
              <button
                type="button"
                className="primary-btn"
                onClick={() => onMintInvite(selectedClass)}
              >
                {activeInvite ? "Create new invite" : "Create invite"}
              </button>
            </div>

            {activeInvite && !isMcu && (
              <CopyBlock
                label="Pairing URI (single-use)"
                value={activeInvite.uri}
                onCopy={() => onCopy(activeInvite.uri, "Pairing URI")}
              />
            )}
            {activeInvite && (
              <CopyBlock
                label={isMcu ? "USB discovery" : "One-line bootstrap"}
                value={activeInvite.shellCommand}
                onCopy={() =>
                  onCopy(
                    activeInvite.shellCommand,
                    isMcu ? "USB discovery" : "Shell command",
                  )
                }
              />
            )}
          </section>

          <section>
            <h3 className="section-label">
              {isMcu ? "3. Zero-network USB / BLE setup" : "3. Run on the device"}
            </h3>
            <ol className="steps-list">
              {meta.onboardingSteps.map((step) => (
                <li key={step}>{step}</li>
              ))}
            </ol>
          </section>
        </div>

        <div className="modal-footer">
          <span className="security-footer-inline">
            <IconShield />
            <span>{activeInvite ? describeInviteExpiry(activeInvite.uri, nowMs) : "No invite created yet"}</span>
          </span>
          <span className="mono">{meta.shortLabel}</span>
        </div>
      </div>
    </div>
  );
}
