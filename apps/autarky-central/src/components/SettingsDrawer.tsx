import type { SecretPlaneStatus, ThemePreset } from "../generated";
import type { ConnectionMode } from "../lib/brainClient";
import { REDACTED_APPS, THEME_META, THEME_ORDER } from "../lib/catalog";
import { IconClose, IconKey, IconShield } from "./Icons";

interface SettingsDrawerProps {
  theme: ThemePreset;
  onSelectTheme: (theme: ThemePreset) => void;
  mode: ConnectionMode;
  secretPlane: SecretPlaneStatus;
  onClose: () => void;
}

export function SettingsDrawer({
  theme,
  onSelectTheme,
  mode,
  secretPlane,
  onClose,
}: SettingsDrawerProps) {
  return (
    <div
      className="drawer-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Settings and system health"
      onClick={onClose}
    >
      <aside
        className="drawer-panel"
        onClick={(event) => event.stopPropagation()}
      >
        <div className="modal-header">
          <div>
            <h2 className="sheet-title">Settings</h2>
            <p className="sheet-sub">
              Omarchy themes, Zero Trust health, and 1Password plane.
            </p>
          </div>
          <button
            type="button"
            className="icon-btn"
            onClick={onClose}
            aria-label="Close settings"
          >
            <IconClose />
          </button>
        </div>

        <div className="modal-body">
          <section>
            <h3 className="section-label">Omarchy Theme (Press t to cycle)</h3>
            <div className="theme-grid" role="radiogroup" aria-label="Theme presets">
              {THEME_ORDER.map((preset) => {
                const meta = THEME_META[preset];
                const active = preset === theme;
                return (
                  <button
                    key={preset}
                    type="button"
                    role="radio"
                    aria-checked={active}
                    className="theme-card"
                    data-active={active}
                    onClick={() => onSelectTheme(preset)}
                  >
                    <div className="swatch-strip" aria-hidden="true">
                      {meta.swatches.map((hex) => (
                        <span
                          key={hex}
                          className="swatch-dot"
                          style={{ background: hex }}
                        />
                      ))}
                    </div>
                    <div>
                      <div className="capability-title">{meta.label}</div>
                      <div className="capability-desc">{meta.description}</div>
                    </div>
                  </button>
                );
              })}
            </div>
          </section>

          <section>
            <h3 className="section-label">Cloudflare One Zero Trust</h3>
            <div className="kv-list">
              <div className="kv-row">
                <span className="kv-key">Network</span>
                <span className="kv-val">Zero Trust Mesh</span>
              </div>
              <div className="kv-row">
                <span className="kv-key">Mesh CIDR</span>
                <span className="kv-val">100.96.0.0/12</span>
              </div>
              <div className="kv-row">
                <span className="kv-key">Viewer link</span>
                <span className="badge" data-tone={mode === "live" ? "ok" : "warn"}>
                  {mode === "live" ? "Live WS" : "Preview"}
                </span>
              </div>
              <div className="kv-row">
                <span className="kv-key">Transport auth</span>
                <span className="kv-val">WARP + Ed25519</span>
              </div>
            </div>
          </section>

          <section>
            <h3 className="section-label">1Password Service Account</h3>
            <div className="kv-list" style={{ marginBottom: "10px" }}>
              <div className="kv-row">
                <span className="kv-key">Backend</span>
                <span className="kv-val">{secretPlane.backend}</span>
              </div>
              <div className="kv-row">
                <span className="kv-key">Dedicated vault</span>
                <span className="kv-val">{secretPlane.vaultName}</span>
              </div>
              <div className="kv-row">
                <span className="kv-key">SSH agent socket</span>
                <span
                  className="badge"
                  data-tone={secretPlane.sshAgentDetected ? "ok" : "muted"}
                >
                  {secretPlane.sshAgentDetected ? "Detected" : "Not found"}
                </span>
              </div>
              <div className="kv-row">
                <span className="kv-key">Bound op:// refs</span>
                <span className="kv-val">{secretPlane.bindings.length}</span>
              </div>
              <div className="kv-row">
                <span className="kv-key">Rate-limit headroom</span>
                <span className="kv-val">
                  {secretPlane.rateLimitRemaining !== null
                    ? `${secretPlane.rateLimitRemaining} req remaining`
                    : "n/a"}
                </span>
              </div>
            </div>

            {secretPlane.bindings.length > 0 && (
              <div className="secret-list">
                {secretPlane.bindings.map((binding) => (
                  <div className="secret-row" key={binding.refUri}>
                    <div style={{ display: "flex", alignItems: "center", gap: "8px", minWidth: 0 }}>
                      <IconKey />
                      <span className="secret-uri">{binding.refUri}</span>
                    </div>
                    <span
                      className="badge"
                      data-tone={binding.healthy ? "ok" : "bad"}
                    >
                      {binding.healthy ? "ok" : "err"}
                    </span>
                  </div>
                ))}
              </div>
            )}
          </section>

          <section>
            <h3 className="section-label">Spoke-Local Redaction Blocklist</h3>
            <div className="redaction-chips">
              {REDACTED_APPS.map((appName) => (
                <span className="mono-tag" key={appName}>
                  {appName}
                </span>
              ))}
            </div>
            <p className="section-subtitle" style={{ marginTop: "8px", fontSize: "11px" }}>
              Blocked windows and resolved secret values never leave the spoke or reach Evaristo prompts.
            </p>
          </section>
        </div>

        <div className="modal-footer">
          <span className="security-footer-inline">
            <IconShield />
            <span>Zero plaintext secrets in viewer state</span>
          </span>
        </div>
      </aside>
    </div>
  );
}
