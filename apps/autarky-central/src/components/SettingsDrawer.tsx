import type { SecretPlaneStatus, ThemePreset } from "../generated";
import type { ConnectionMode } from "../lib/brainClient";
import { THEME_META, THEME_ORDER } from "../lib/catalog";
import { Encoder } from "./Encoder";
import { IconClose, IconShield } from "./Icons";
import { SecretBindings } from "./SecretBindings";

interface SettingsDrawerProps {
  theme: ThemePreset;
  onSelectTheme: (theme: ThemePreset) => void;
  mode: ConnectionMode;
  secretPlane: SecretPlaneStatus;
  redactionRules: readonly string[];
  retentionPolicySummary: string;
  onClose: () => void;
}

export function SettingsDrawer({
  theme,
  onSelectTheme,
  mode,
  secretPlane,
  redactionRules,
  retentionPolicySummary,
  onClose,
}: SettingsDrawerProps) {
  const themeIndex = THEME_ORDER.indexOf(theme);
  const nextTheme = THEME_ORDER[(themeIndex + 1) % THEME_ORDER.length];

  return (
    <div
      className="drawer-backdrop"
      data-instant="false"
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
              Theme, network, secrets and retention.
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
            <div className="section-head">
              <h3 className="section-label">Theme</h3>
              <span className="meta-row">
                <span>Cycle</span>
                <span className="kbd-cap">t</span>
              </span>
            </div>
            <div className="encoder-row">
              <button
                type="button"
                className="encoder-key"
                aria-label={`Turn to ${THEME_META[nextTheme].label} theme`}
                onClick={() => onSelectTheme(nextTheme)}
              >
                <Encoder positions={THEME_ORDER.length} index={themeIndex} />
              </button>
              <div>
                <div className="readout">{THEME_META[theme].label}</div>
                <div className="row-sub">{THEME_META[theme].description}</div>
              </div>
            </div>
            <div className="theme-grid" role="radiogroup" aria-label="Theme presets">
              {THEME_ORDER.map((preset) => {
                const meta = THEME_META[preset];
                const [canvas, surface, accent] = meta.swatches;
                return (
                  <button
                    key={preset}
                    type="button"
                    role="radio"
                    aria-checked={preset === theme}
                    className="theme-card"
                    title={meta.description}
                    onClick={() => onSelectTheme(preset)}
                  >
                    <div
                      className="theme-preview"
                      style={{ background: canvas }}
                      aria-hidden="true"
                    >
                      <span style={{ background: surface }} />
                      <span style={{ background: accent }} />
                    </div>
                    {meta.label}
                  </button>
                );
              })}
            </div>
          </section>

          <section>
            <h3 className="section-label">Cloudflare One Zero Trust</h3>
            <div>
              <div className="kv-row">
                <span>Network</span>
                <span>Zero Trust Mesh</span>
              </div>
              <div className="kv-row">
                <span>Mesh CIDR</span>
                <span className="mono">100.96.0.0/12</span>
              </div>
              <div className="kv-row">
                <span>Viewer link</span>
                <span className="state" data-tone={mode === "live" ? "ok" : "warn"}>
                  {mode === "live" ? "Live WS" : "Preview"}
                </span>
              </div>
              <div className="kv-row">
                <span>Transport auth</span>
                <span>WARP + Ed25519</span>
              </div>
            </div>
          </section>

          <section>
            <h3 className="section-label">1Password Service Account</h3>
            <div>
              <div className="kv-row">
                <span>Backend</span>
                <span>{secretPlane.backend}</span>
              </div>
              <div className="kv-row">
                <span>Dedicated vault</span>
                <span>{secretPlane.vaultName}</span>
              </div>
              <div className="kv-row">
                <span>SSH agent socket</span>
                <span
                  className="state"
                  data-tone={secretPlane.sshAgentDetected ? "ok" : "muted"}
                >
                  {secretPlane.sshAgentDetected ? "Detected" : "Not found"}
                </span>
              </div>
              <div className="kv-row">
                <span>Rate-limit headroom</span>
                <span className="mono">
                  {secretPlane.rateLimitRemaining !== null
                    ? `${secretPlane.rateLimitRemaining} req remaining`
                    : "n/a"}
                </span>
              </div>
            </div>
            {secretPlane.bindings.length > 0 ? (
              <SecretBindings bindings={secretPlane.bindings} />
            ) : (
              <div className="quiet-note">No op:// references bound.</div>
            )}
          </section>

          <section aria-label="Retention policy">
            <h3 className="section-label">RAM-only retention</h3>
            <div>{retentionPolicySummary}</div>
            <p className="row-sub">
              Audio buffers and captured frames live in zeroized RAM and are never written raw to disk. Task checkpoints persist scrubbed text only.
            </p>
          </section>

          <section aria-label="Synced redaction rules">
            {redactionRules.length === 0 ? (
              <div className="quiet-note">
                No active redaction rules reported by Brain.
              </div>
            ) : (
              <details className="disclosure">
                <summary>Synced Redaction Rules ({redactionRules.length})</summary>
                <div className="disclosure-body">
                  <div className="rule-list">
                    {redactionRules.map((rule) => (
                      <span className="mono" key={rule}>
                        {rule}
                      </span>
                    ))}
                  </div>
                  <p className="row-sub">
                    Synced from the Brain&apos;s live BlockedAppSet::security_defaults(). OS auth sheets block capture outright; third-party blocked windows are black-boxed in RAM.
                  </p>
                </div>
              </details>
            )}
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
