import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import type {
  DeviceDetailView,
  NodeTaskView,
  PendingConsentView,
} from "../generated";
import { ConsentBanner, formatConsentExpiry } from "../components/ConsentBanner";
import { DeviceCard } from "../components/DeviceCard";
import { DeviceSheet, resolveSelectedDisplayAfterHotplug } from "../components/DeviceSheet";
import { SettingsDrawer } from "../components/SettingsDrawer";
import { TopBar } from "../components/TopBar";
import type { ConnectionMode } from "./brainClient";
import { THEME_ORDER } from "./catalog";
import { SAMPLE_DETAILS, SAMPLE_SNAPSHOT } from "./testFixtures";

const FIXED_NOW_MS = 1_700_000_100_000;

const SAMPLE_CONSENT: PendingConsentView = {
  consentId: 42,
  target: {
    spokeId: "brain-mac",
    displayId: 2,
    sessionBootId: "boot-mac-p4-0001",
  },
  actionSummary: "Submit terminal deployment command",
  riskReason: "Modifies remote environment variables",
  frameSeq: 17,
  requestedAtMs: FIXED_NOW_MS - 10_000,
  expiresAtMs: FIXED_NOW_MS + 95_000,
};

function makeDesktopTask(
  overrides: Partial<NodeTaskView> = {},
): NodeTaskView {
  return {
    taskId: 501,
    batchId: null,
    spokeId: "brain-mac",
    intent: "desktop_control",
    origin: "device_sheet",
    location: "local_brain",
    status: "running",
    instruction: "Arrange terminal windows on secondary monitor",
    summary: "Executing step 1",
    startedAtMs: FIXED_NOW_MS - 5000,
    updatedAtMs: FIXED_NOW_MS - 1000,
    latencyMs: 320,
    targetDisplay: 2,
    currentStep: 2,
    pendingConsent: null,
    recentSteps: [
      {
        stepIdx: 0,
        actionSummary: "Focused Terminal window",
        fingerprintHex: "11223344",
        verified: true,
        postFrameSha256Hex: "a".repeat(64),
        executedAtMs: FIXED_NOW_MS - 4000,
      },
      {
        stepIdx: 1,
        actionSummary: "Moved window to Display #2",
        fingerprintHex: "55667788",
        verified: false,
        postFrameSha256Hex: null,
        executedAtMs: FIXED_NOW_MS - 2000,
      },
    ],
    ...overrides,
  };
}

const noop = () => {};
const accept = () => true;

function renderSheet(
  detail: DeviceDetailView,
  halted = false,
  load: "ready" | "loading" | "failed" = "ready",
): string {
  return renderToStaticMarkup(
    <DeviceSheet
      card={detail.card}
      detail={load === "ready" ? detail : null}
      detailFailed={load === "failed"}
      recentTasks={load === "ready" ? detail.recentTasks : []}
      onRetryDetail={noop}
      batchTargets={[]}
      halted={halted}
      nowMs={FIXED_NOW_MS}
      onClose={noop}
      onSwitchNode={noop}
      onSetRoute={noop}
      onTriggerCapability={noop}
      onDispatchTask={noop}
      onSubmitNodePrompt={accept}
      onCancelTask={noop}
      onStartDesktopTask={accept}
      onPauseTask={noop}
      onResumeTask={noop}
      onSteerTask={accept}
      onResolveConsent={noop}
      onClearOverlays={noop}
    />,
  );
}

describe("ConsentBanner SSR", () => {
  test("renders active consent target details and enabled approve button", () => {
    const html = renderToStaticMarkup(
      <ConsentBanner
        spokeId="brain-mac"
        spokeName="Brain M4 Pro"
        taskId={501}
        consent={SAMPLE_CONSENT}
        halted={false}
        nowMs={FIXED_NOW_MS}
        onResolve={noop}
        onInspectNode={noop}
      />,
    );
    expect(html).toContain("Consent Required");
    expect(html).toContain("brain-mac");
    expect(html).toContain("Display #2");
    expect(html).toContain("boot boot-mac");
    expect(html).toContain("frame #17");
    expect(html).toContain("Submit terminal deployment command");
    expect(html).toContain("Modifies remote environment variables");
    expect(html).toContain("Expires in 1m 35s");
    expect(html).toContain("Inspect node");
    expect(html).toMatch(/Approve<\/button>/i);
    expect(html).toContain('aria-label="Approve consent #42 on Brain M4 Pro"');
    expect(html).not.toContain('disabled=""');
  });

  test("marks expired consent and disables Approve while keeping Deny active", () => {
    const expiredConsent: PendingConsentView = {
      ...SAMPLE_CONSENT,
      expiresAtMs: FIXED_NOW_MS - 500,
    };
    expect(formatConsentExpiry(expiredConsent.expiresAtMs, FIXED_NOW_MS)).toEqual({
      expired: true,
      label: "Expired",
    });
    const html = renderToStaticMarkup(
      <ConsentBanner
        spokeId="brain-mac"
        spokeName="Brain M4 Pro"
        taskId={501}
        consent={expiredConsent}
        halted={false}
        nowMs={FIXED_NOW_MS}
        onResolve={noop}
      />,
    );
    expect(html).toContain('data-expired="true"');
    expect(html).toContain("Consent Expired");
    const approveButtonMatch = html.match(/<button[^>]*aria-label="Approve consent #42 on Brain M4 Pro"[^>]*>/);
    expect(approveButtonMatch === null).toBe(false);
    expect(approveButtonMatch?.[0] ?? "").toContain('disabled=""');
    const denyButtonMatch = html.match(/<button[^>]*aria-label="Deny consent #42 on Brain M4 Pro"[^>]*>/);
    expect(denyButtonMatch === null).toBe(false);
    expect(denyButtonMatch?.[0] ?? "").not.toContain('disabled=""');
  });

  test("disables Approve when kill-switch is halted", () => {
    const html = renderToStaticMarkup(
      <ConsentBanner
        spokeId="brain-mac"
        spokeName="Brain M4 Pro"
        taskId={501}
        consent={SAMPLE_CONSENT}
        halted
        nowMs={FIXED_NOW_MS}
        onResolve={noop}
      />,
    );
    expect(html).toContain('data-halted="true"');
    expect(html).toContain("Fleet Halted");
    const approveButtonMatch = html.match(/<button[^>]*aria-label="Approve consent #42 on Brain M4 Pro"[^>]*>/);
    expect(approveButtonMatch === null).toBe(false);
    expect(approveButtonMatch?.[0] ?? "").toContain('disabled=""');
    const denyButtonMatch = html.match(/<button[^>]*aria-label="Deny consent #42 on Brain M4 Pro"[^>]*>/);
    expect(denyButtonMatch === null).toBe(false);
    expect(denyButtonMatch?.[0] ?? "").not.toContain('disabled=""');
  });
});

describe("DeviceSheet SSR", () => {
  test("renders dual mixed-DPI display selector, permissions, and Clear Overlays", () => {
    const html = renderSheet(SAMPLE_DETAILS["brain-mac"]);
    expect(html).toContain("Display #1");
    expect(html).toContain("Display #2");
    expect(html).toContain("1512×982");
    expect(html).toContain("3024×1964 px");
    expect(html).toContain("2x");
    expect(html).toContain("1050×1680");
    expect(html).toContain("1x");
    expect(html).toContain("Primary");
    expect(html).toContain("Screen Recording");
    expect(html).toContain("Accessibility");
    expect(html).toContain("Post Input");
    expect(html).toContain("Listen Input");
    expect(html).toContain("Granted");
    expect(html).toContain("Clear Overlays (#1)");
    expect(html).toContain("Explicit target: brain-mac");
  });

  test("shows no telemetry, permissions, or displays until the Brain returns details", () => {
    const sample = SAMPLE_DETAILS["brain-mac"];
    for (const load of ["loading", "failed"] as const) {
      const html = renderSheet(sample, false, load);
      expect(html).toContain("Brain M4 Pro");
      expect(html).toContain('aria-label="Route policy"');
      for (const invented of ["CPU load", "Display #1", "Screen Recording", "Capabilities", "healthy"]) {
        expect(html).not.toContain(invented);
      }
    }
    expect(renderSheet(sample, false, "loading")).toContain("Loading details");
    const failed = renderSheet(sample, false, "failed");
    expect(failed).toContain("Details unavailable");
    expect(failed).toContain("Retry");
  });

  test("does not pass off the Brain's fixed OS and security text as device status", () => {
    const sample = SAMPLE_DETAILS["workstation-linux"];
    const html = renderSheet(sample);
    expect(html).toContain("Linux / Omarchy");
    expect(html).not.toContain(sample.osSummary);
    expect(html).not.toContain(sample.securityFooter);
  });

  test("says permissions are unreported instead of listing unknowns", () => {
    const html = renderSheet(SAMPLE_DETAILS["workstation-linux"]);
    expect(html).toContain("has not reported its permissions");
    expect(html).not.toContain("Unknown");
  });

  test("shows warning badges for UIPI restriction and secure input", () => {
    const detail: DeviceDetailView = {
      ...SAMPLE_DETAILS["workstation-win"],
      permissions: {
        ...SAMPLE_DETAILS["workstation-win"].permissions,
        portalRemoteDesktop: "granted",
        elevatedUipiRestricted: true,
        secureEventInputActive: true,
      },
    };
    const html = renderSheet(detail);
    expect(html).toContain("Portal");
    expect(html).toContain("UIPI Restricted");
    expect(html).toContain("Secure Input Active");
  });

  test("disables Start Desktop Task when offline or missing sessionBootId", () => {
    const offlineHtml = renderSheet(SAMPLE_DETAILS["workstation-linux"]);
    expect(offlineHtml).toContain("Node is offline.");
    expect(offlineHtml).toMatch(/aria-label="Desktop task instruction"[^>]*disabled=""/);

    const missingBootDetail: DeviceDetailView = {
      ...SAMPLE_DETAILS["brain-mac"],
      sessionBootId: null,
    };
    const missingBootHtml = renderSheet(missingBootDetail);
    expect(missingBootHtml).toContain("Session boot ID unavailable.");
    expect(missingBootHtml).toMatch(/aria-label="Desktop task instruction"[^>]*disabled=""/);
  });

  test("display-unplug guard clears vanished selection and disables Start Desktop Task instead of falling back to Display #1", () => {
    const primary = SAMPLE_DETAILS["brain-mac"].displays[0];
    const secondary = SAMPLE_DETAILS["brain-mac"].displays[1];
    const afterUnplug = resolveSelectedDisplayAfterHotplug(
      secondary.displayId,
      false,
      [primary],
    );
    expect(afterUnplug).toEqual({
      selectedDisplayId: null,
      displayUnplugged: true,
    });
    const afterSubsequentRender = resolveSelectedDisplayAfterHotplug(
      afterUnplug.selectedDisplayId,
      afterUnplug.displayUnplugged,
      [primary],
    );
    expect(afterSubsequentRender).toEqual({
      selectedDisplayId: null,
      displayUnplugged: true,
    });

    const noDisplaysHtml = renderSheet({
      ...SAMPLE_DETAILS["brain-mac"],
      displays: [],
    });
    expect(noDisplaysHtml).toContain(
      "Select an explicit target display above before starting.",
    );
    expect(noDisplaysHtml).toMatch(
      /aria-label="Desktop task instruction"[^>]*disabled=""/,
    );
  });

  test("renders Pause, Stop, Steer, and Step Timeline for running task", () => {
    const runningTask = makeDesktopTask({ status: "running" });
    const detail: DeviceDetailView = {
      ...SAMPLE_DETAILS["brain-mac"],
      card: {
        ...SAMPLE_DETAILS["brain-mac"].card,
        evaristoActive: true,
        evaristo: {
          busy: true,
          queuedCount: 0,
          activeTask: runningTask,
          lastCompletedTask: null,
          lastScreenVerdict: null,
        },
      },
      recentTasks: [runningTask],
    };
    const html = renderSheet(detail);
    expect(html).toContain("Pause");
    expect(html).toContain("Stop");
    expect(html).toContain("Steer");
    expect(html).toContain("Step #0");
    expect(html).toContain("Focused Terminal window");
    expect(html).toContain("Verified");
    expect(html).toContain("Step #1");
    expect(html).toContain("Unverified");
  });

  test("renders Resume for paused_by_user_takeover and inline ConsentBanner for awaiting_consent", () => {
    const takeoverTask = makeDesktopTask({ status: "paused_by_user_takeover" });
    const takeoverDetail: DeviceDetailView = {
      ...SAMPLE_DETAILS["brain-mac"],
      card: {
        ...SAMPLE_DETAILS["brain-mac"].card,
        evaristo: {
          busy: true,
          queuedCount: 0,
          activeTask: takeoverTask,
          lastCompletedTask: null,
          lastScreenVerdict: null,
        },
      },
      recentTasks: [takeoverTask],
    };
    const takeoverHtml = renderSheet(takeoverDetail);
    expect(takeoverHtml).toContain("Takeover Paused");
    expect(takeoverHtml).toContain("Resume");

    const consentTask = makeDesktopTask({
      status: "awaiting_consent",
      pendingConsent: SAMPLE_CONSENT,
    });
    const consentDetail: DeviceDetailView = {
      ...SAMPLE_DETAILS["brain-mac"],
      card: {
        ...SAMPLE_DETAILS["brain-mac"].card,
        evaristo: {
          busy: true,
          queuedCount: 0,
          activeTask: consentTask,
          lastCompletedTask: null,
          lastScreenVerdict: null,
        },
      },
      recentTasks: [consentTask],
    };
    const consentHtml = renderSheet(consentDetail);
    expect(consentHtml).toContain("Awaiting Consent");
    expect(consentHtml).toContain("Submit terminal deployment command");
    expect(consentHtml).toContain("Modifies remote environment variables");
  });
});

describe("DeviceCard SSR", () => {
  test("highlights awaiting_consent and paused_by_user_takeover statuses", () => {
    const consentCard = {
      ...SAMPLE_SNAPSHOT.library[0],
      evaristoActive: true,
      evaristo: {
        busy: true,
        queuedCount: 0,
        activeTask: makeDesktopTask({
          status: "awaiting_consent",
          pendingConsent: SAMPLE_CONSENT,
        }),
        lastCompletedTask: null,
        lastScreenVerdict: null,
      },
    };
    const html = renderToStaticMarkup(
      <DeviceCard
        card={consentCard}
        shortcutIndex={1}
        isBatchTarget={false}
        viewMode="grid"
        menuOpen={false}
        onMenuOpenChange={noop}
        onOpen={noop}
        onSetLocalFirst={noop}
        onSetCloudflareFirst={noop}
        onCopyEndpoint={noop}
      />,
    );
    expect(html).toContain('data-attention="true"');
    expect(html).toContain("Awaiting Consent");
  });
});

describe("TopBar SSR", () => {
  const renderTopBar = (
    halted: boolean,
    listening: boolean,
    mode: ConnectionMode = "live",
  ): string =>
    renderToStaticMarkup(
      <TopBar
        fleetId="lab-fleet"
        library={SAMPLE_SNAPSHOT.library}
        mode={mode}
        brainHost="127.0.0.1:7420"
        onRetryConnection={noop}
        viewMode="grid"
        onViewModeChange={noop}
        listening={listening}
        speaking={false}
        killSwitch={{ halted, epoch: 7, source: halted ? "ui_button" : null }}
        onOpenSettings={noop}
        onOpenAddDevice={noop}
        onToggleMic={noop}
        onToggleKillSwitch={noop}
        onBroadcast={accept}
      />,
    );

  test("keeps mic, broadcast and kill-switch visible without opening a popover", () => {
    const html = renderTopBar(false, true);
    expect(html).toContain("lab-fleet");
    expect(html).toContain("Live WS");
    expect(html).toContain("127.0.0.1:7420");
    expect(html).toContain("Brain M4 Pro check tests, Studio Mac Hub inspect logs");
    expect(html).toContain('aria-label="Broadcast command"');
    expect(html).toContain("Listening");
    expect(html).toContain('aria-label="Trigger kill-switch"');
    expect(html).not.toContain("Global kill-switch active");
  });

  test("warns that commands are not sent while the Brain connection is lost", () => {
    const html = renderTopBar(false, false, "reconnecting");
    expect(html).toContain("Connection to the Brain lost");
    expect(html).toContain("Reconnecting");
    expect(html).not.toContain("Live WS");
    expect(renderTopBar(false, false)).not.toContain("Connection to the Brain lost");
  });

  test("announces the halt with epoch and source, and offers a reset", () => {
    const html = renderTopBar(true, false);
    expect(html).toContain('role="alert"');
    expect(html).toContain("epoch 7 · Viewer kill-switch");
    expect(html).toContain("Reset fleet");
    expect(html).toContain('aria-label="Reset kill-switch"');
  });
});

describe("SettingsDrawer SSR", () => {
  test("renders live synced redactionRules and retentionPolicySummary", () => {
    const rules = [
      "com.apple.passwords",
      "com.apple.securityagent",
      "com.apple.localauthentication.uiagent",
      "1password",
    ];
    const summary = "RAM-only Zeroizing buffers; scrubbed checkpoints only";
    const html = renderToStaticMarkup(
      <SettingsDrawer
        theme="light"
        onSelectTheme={noop}
        mode="live"
        brainHost="127.0.0.1:7420"
        library={SAMPLE_SNAPSHOT.library}
        secretPlane={SAMPLE_SNAPSHOT.secretPlane}
        redactionRules={rules}
        retentionPolicySummary={summary}
        onClose={noop}
      />,
    );
    for (const rule of rules) {
      expect(html).toContain(rule);
    }
    expect(html).toContain(summary);
    expect(html).toContain("Synced Redaction Rules (4)");
    expect(html).not.toContain("Wallet Extensions");
  });
});

function relativeLuminance(hex: string): number {
  const channels = [1, 3, 5].map((start) => {
    const value = Number.parseInt(hex.slice(start, start + 2), 16) / 255;
    return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2];
}

function contrastRatio(a: string, b: string): number {
  const [light, dark] = [relativeLuminance(a), relativeLuminance(b)].sort(
    (x, y) => y - x,
  );
  return (light + 0.05) / (dark + 0.05);
}

describe("DESIGN.md rules", () => {
  const readStyles = (name: string): Promise<string> =>
    Bun.file(new URL(`../styles/${name}`, import.meta.url)).text();

  test("text and status tokens reach 4.5:1 on every background in all 6 themes", async () => {
    const themesCss = await readStyles("themes.css");
    const failures: string[] = [];
    for (const theme of THEME_ORDER) {
      const block =
        themesCss.match(new RegExp(`\\[data-theme="${theme}"\\]\\s*\\{([^}]*)\\}`))?.[1] ?? "";
      const tokens = new Map<string, string>();
      for (const match of block.matchAll(/--([a-z-]+):\s*(#[0-9a-f]{6});/gi)) {
        tokens.set(match[1], match[2]);
      }
      const pairs: [string, string][] = [["text-inverse", "status-bad"]];
      for (const background of ["bg-canvas", "bg-surface", "bg-hover", "bg-recessed"]) {
        for (const text of ["text-primary", "text-secondary", "text-muted", "status-bad"]) {
          pairs.push([text, background]);
        }
      }
      for (const [text, background] of pairs) {
        const ratio = contrastRatio(
          tokens.get(text) ?? "#000000",
          tokens.get(background) ?? "#000000",
        );
        if (ratio < 4.5) {
          failures.push(`${theme}: ${text} on ${background} is ${ratio.toFixed(2)}`);
        }
      }
    }
    expect(failures).toEqual([]);
  });

  test("stays flat and square with no weight above 300 and no text below 13px", async () => {
    const appCss = await readStyles("app.css");
    const values = (property: string): string[] =>
      [...appCss.matchAll(new RegExp(`[\\s;{]${property}:\\s*([^;]+);`, "g"))].map((match) => match[1]);
    expect(values("border-radius").filter((value) => value !== "0")).toEqual([]);
    expect(values("box-shadow")).toEqual([]);
    expect(values("backdrop-filter")).toEqual([]);
    expect(/gradient\(/.test(appCss)).toBe(false);
    expect(values("font-weight").filter((value) => !/^(inherit|var\(--font-weight-(thin|light)\))$/.test(value))).toEqual([]);
    expect(values("font-size").filter((value) => value.endsWith("px") && Number.parseFloat(value) < 13)).toEqual([]);
    const themesCss = await readStyles("themes.css");
    expect(themesCss).toContain("--font-weight-light: 300;");
    expect(themesCss).toContain("--text-caption: 13px;");
  });

  test("orange never colors text", async () => {
    const appCss = await readStyles("app.css");
    expect(/(^|[\s;{])color:\s*var\(--te-accent\)/.test(appCss)).toBe(false);
  });
});

describe("CSS theme token integrity", () => {
  test("every var(--token) referenced in app.css is defined in :root or all 6 themes", async () => {
    const appCss = await Bun.file(new URL("../styles/app.css", import.meta.url)).text();
    const themesCss = await Bun.file(new URL("../styles/themes.css", import.meta.url)).text();

    const extractDefs = (block: string): Set<string> => {
      const defs = new Set<string>();
      for (const match of block.matchAll(/(--[a-z0-9-]+)\s*:/gi)) {
        defs.add(match[1]);
      }
      return defs;
    };

    const rootMatch = themesCss.match(/:root\s*\{([^}]*)\}/);
    expect(rootMatch === null).toBe(false);
    const rootDefs = extractDefs(rootMatch?.[1] ?? "");

    const themeDefs = new Map<string, Set<string>>();
    for (const theme of THEME_ORDER) {
      const re = new RegExp(`\\[data-theme="${theme}"\\]\\s*\\{([^}]*)\\}`);
      const match = themesCss.match(re);
      expect(match === null).toBe(false);
      themeDefs.set(theme, extractDefs(match?.[1] ?? ""));
    }

    const usedVars = new Set<string>();
    for (const match of appCss.matchAll(/var\((--[a-z0-9-]+)/gi)) {
      usedVars.add(match[1]);
    }
    expect(usedVars.size).toBeGreaterThan(10);

    const missing: string[] = [];
    for (const token of usedVars) {
      if (rootDefs.has(token)) {
        continue;
      }
      for (const theme of THEME_ORDER) {
        if (!themeDefs.get(theme)?.has(token)) {
          missing.push(`${theme}:${token}`);
        }
      }
    }
    expect(missing).toEqual([]);
  });
});

describe("production bundle", () => {
  test("no app source imports sample data or names a sample device", async () => {
    const sourceRoot = new URL("..", import.meta.url).pathname;
    const names = SAMPLE_SNAPSHOT.library.flatMap((card) => [card.id, card.name]);
    const offenders: string[] = [];
    for await (const path of new Bun.Glob("**/*.{ts,tsx}").scan(sourceRoot)) {
      if (/\.test\.|testFixtures|generated\//.test(path)) {
        continue;
      }
      const text = await Bun.file(`${sourceRoot}/${path}`).text();
      const found = ["testFixtures", "100.96.", ...names].filter((needle) => text.includes(needle));
      if (found.length > 0) {
        offenders.push(`${path}: ${found.join(", ")}`);
      }
    }
    expect(offenders).toEqual([]);
  });
});
