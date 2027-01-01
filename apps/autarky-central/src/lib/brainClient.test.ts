import { describe, expect, test } from "bun:test";
import type {
  DeviceCardView,
  DeviceClass,
  DeviceDetailView,
  McuPortView,
  NearbyCandidateView,
  NodeTaskView,
  ScreenWatcherStatus,
  SessionSummaryView,
  ThemePreset,
  TurnSummary,
  UiCommand,
  UiEvent,
} from "../generated";
import {
  applyLocalCommand,
  applyUiEvent,
  buildPreviewInvite,
  connectBrainClient,
  isEvaristoSummaryNewer,
  isSnapshot,
  isUiEvent,
  loadStoredTheme,
  MAX_RECENT_NODE_TASKS,
  MAX_RECENT_TURNS,
  mergeRecentTasks,
  saveStoredTheme,
  themeStorageKeyForFleet,
  type BrainConnectionHandle,
  type ConnectionMode,
  type FleetClientState,
} from "./brainClient";
import { THEME_ORDER } from "./catalog";
import { PREVIEW_SNAPSHOT } from "./previewData";

function makeState(): FleetClientState {
  return {
    mode: "live",
    snapshot: structuredClone(PREVIEW_SNAPSHOT),
    listening: false,
    speaking: false,
    pairInvite: null,
  };
}

const SAMPLE_CARD: DeviceCardView = {
  id: "edge-pi-02",
  name: "Edge Pi Two",
  ordinal: 4,
  aliases: ["edge-pi-02", "edge pi two"],
  class: "raspberry_pi",
  tier: "tier_b_edge_sbc",
  online: true,
  meshIp: "100.96.0.19",
  localHost: "edge-pi-02.local",
  activeTransport: "Cloudflare One",
  routePolicy: { mode: "cloudflare_one_only" },
  latencyMs: 5,
  activeOrcaSessions: 0,
  evaristoActive: true,
  evaristo: {
    busy: false,
    queuedCount: 0,
    activeTask: null,
    lastCompletedTask: null,
    lastScreenVerdict: null,
  },
};

const SAMPLE_TASK: NodeTaskView = {
  taskId: 7,
  batchId: 3,
  spokeId: "edge-pi-02",
  intent: "screen_triage",
  origin: "device_sheet",
  location: "remote_mesh",
  status: "running",
  instruction: "triage screen",
  summary: null,
  startedAtMs: 1_700_000_000_000,
  updatedAtMs: 1_700_000_000_050,
  latencyMs: 50,
  targetDisplay: null,
  currentStep: null,
  pendingConsent: null,
  recentSteps: [],
};

const SAMPLE_CANDIDATE: NearbyCandidateView = {
  candidateId: "mdns-node-11",
  source: "lan_mdns",
  suggestedName: "lab-laptop",
  class: "linux_omarchy",
  endpointHint: "lab-laptop.local:7421",
  bridgeSpoke: null,
};

const SAMPLE_SESSION: SessionSummaryView = {
  sessionId: "sess-101",
  provider: "orca",
  spokeId: "brain-mac",
  title: "Verify live event reducer",
  status: "running",
  worktree: "feat/v2-ui-polish-visual",
};

const SAMPLE_TURN: TurnSummary = {
  turnId: 900,
  transcript: "Switch viewer theme to gruvbox.",
  outcomeLabel: "theme_updated",
  latencyMs: 42,
};

const SAMPLE_SCREEN_STATUS: ScreenWatcherStatus = {
  enabled: true,
  backend: "clef-flash",
  blockedCount: 2,
  lastVerdict: {
    spokeId: "brain-mac",
    actionable: true,
    actionableProb: 0.91,
    recommendedAction: "notify_warning",
    urgencyScore: 2.4,
    appName: "Terminal",
    summaryLabel: "Terminal: notify_warning (urgency 2.4)",
    capturedAtMs: 1_700_000_000_000,
    latencyMs: 148,
    blockedByPrivacy: false,
  },
  lastError: null,
};

const SAMPLE_MCU_PORTS: McuPortView[] = [
  {
    port: "/dev/cu.usbmodem1101",
    label: "cu.usbmodem1101",
    lastStatus: "pong",
    lastStatusTone: "ok",
    lastTelemetry: "temp=23.5C",
  },
];

const INVITE_URI_RE =
  /^evaristo:\/\/pair\?token=[^\s&]+&brain=100\.96\.0\.2:7421&exp=\d+&tier=(tier-a|tier-b|tier-c)&pk=[0-9a-f]{64}$/;

describe("isSnapshot", () => {
  test("accepts the preview snapshot fixture and every theme preset", () => {
    expect(isSnapshot(PREVIEW_SNAPSHOT)).toBe(true);
    for (const theme of THEME_ORDER) {
      expect(isSnapshot({ ...PREVIEW_SNAPSHOT, theme })).toBe(true);
    }
  });

  test("rejects unknown themes, arrays, and missing required fields", () => {
    expect(isSnapshot(null)).toBe(false);
    expect(isSnapshot([])).toBe(false);
    expect(isSnapshot({ ...PREVIEW_SNAPSHOT, theme: "solarized" })).toBe(false);

    const missingBadge: Record<string, unknown> = { ...PREVIEW_SNAPSHOT };
    delete missingBadge.securityBadge;
    expect(isSnapshot(missingBadge)).toBe(false);

    const missingKillSwitch: Record<string, unknown> = { ...PREVIEW_SNAPSHOT };
    delete missingKillSwitch.killSwitch;
    expect(isSnapshot(missingKillSwitch)).toBe(false);

    const badKillSwitch = {
      ...PREVIEW_SNAPSHOT,
      killSwitch: { halted: true, epoch: 2, source: "unknown_source" },
    };
    expect(isSnapshot(badKillSwitch)).toBe(false);

    const badLibrary = {
      ...PREVIEW_SNAPSHOT,
      library: [{ id: "broken-card" }],
    };
    expect(isSnapshot(badLibrary)).toBe(false);

    const badTurns = {
      ...PREVIEW_SNAPSHOT,
      recentTurns: [{ turnId: "not-a-number", transcript: "x", outcomeLabel: "y", latencyMs: 1 }],
    };
    expect(isSnapshot(badTurns)).toBe(false);

    const badScreenWatcher = {
      ...PREVIEW_SNAPSHOT,
      screenWatcher: {
        ...SAMPLE_SCREEN_STATUS,
        lastVerdict: {
          ...SAMPLE_SCREEN_STATUS.lastVerdict,
          recommendedAction: "unknown_action",
        },
      },
    };
    expect(isSnapshot(badScreenWatcher)).toBe(false);

    const badMcuPorts = {
      ...PREVIEW_SNAPSHOT,
      mcuPorts: [{ port: "/dev/cu.usbmodem1" }],
    };
    expect(isSnapshot(badMcuPorts)).toBe(false);

    const badMcuTone = {
      ...PREVIEW_SNAPSHOT,
      mcuPorts: [{ ...SAMPLE_MCU_PORTS[0], lastStatusTone: "critical" }],
    };
    expect(isSnapshot(badMcuTone)).toBe(false);

    const badScreenError = {
      ...PREVIEW_SNAPSHOT,
      screenWatcher: { ...SAMPLE_SCREEN_STATUS, lastError: 123 },
    };
    expect(isSnapshot(badScreenError)).toBe(false);

    const validMcuTones = {
      ...PREVIEW_SNAPSHOT,
      mcuPorts: [
        { ...SAMPLE_MCU_PORTS[0], lastStatusTone: "ok" },
        { ...SAMPLE_MCU_PORTS[0], lastStatusTone: "warn" },
        { ...SAMPLE_MCU_PORTS[0], lastStatusTone: "bad" },
        { ...SAMPLE_MCU_PORTS[0], lastStatusTone: null },
      ],
    };
    expect(isSnapshot(validMcuTones)).toBe(true);

    const validScreenError = {
      ...PREVIEW_SNAPSHOT,
      screenWatcher: {
        ...SAMPLE_SCREEN_STATUS,
        lastError: "Clef-Flash unavailable: connection refused",
      },
    };
    expect(isSnapshot(validScreenError)).toBe(true);
  });
});

describe("isUiEvent", () => {
  test("accepts all 14 valid UiEvent variants", () => {
    const validEvents: UiEvent[] = [
      { type: "library_updated", devices: [SAMPLE_CARD] },
      { type: "nearby_updated", candidates: [SAMPLE_CANDIDATE] },
      { type: "sessions_updated", sessions: [SAMPLE_SESSION] },
      {
        type: "kill_switch_changed",
        state: { halted: true, epoch: 5, source: "ui_button" },
      },
      {
        type: "secret_plane_updated",
        secretPlane: {
          backend: "op-cli",
          vaultName: "Autarky",
          sshAgentDetected: true,
          rateLimitRemaining: 95,
          bindings: [
            {
              refUri: "op://Autarky/runtime/token",
              healthy: true,
              rateLimitRemaining: 95,
            },
          ],
        },
      },
      { type: "voice_state_changed", listening: true, speaking: false },
      {
        type: "pair_invite_issued",
        uri: buildPreviewInvite("linux_omarchy", 1_700_000_000_000).uri,
        shellCommand: 'autarky-one spoke join "evaristo://pair?..."',
      },
      { type: "theme_changed", theme: "everforest" },
      { type: "turn_recorded", turn: SAMPLE_TURN },
      { type: "screen_watcher_updated", status: SAMPLE_SCREEN_STATUS },
      { type: "mcu_ports_updated", ports: SAMPLE_MCU_PORTS },
      {
        type: "fleet_dispatch_planned",
        batchId: 3,
        source: "quick_rule_fallback",
        targetSpokes: ["edge-pi-02"],
        focusSheet: "edge-pi-02",
      },
      {
        type: "node_task_updated",
        spokeId: "edge-pi-02",
        summary: {
          busy: true,
          queuedCount: 0,
          activeTask: SAMPLE_TASK,
          lastCompletedTask: null,
          lastScreenVerdict: null,
        },
        task: SAMPLE_TASK,
      },
      { type: "error", message: "pairing token expired" },
    ];

    for (const event of validEvents) {
      expect(isUiEvent(event)).toBe(true);
    }
  });

  test("rejects unknown types and malformed variant payloads", () => {
    expect(isUiEvent(null)).toBe(false);
    expect(isUiEvent([])).toBe(false);
    expect(isUiEvent({ type: "device_status_changed" })).toBe(false);
    expect(isUiEvent({ type: "library_updated", devices: [{ id: "x" }] })).toBe(false);
    expect(
      isUiEvent({
        type: "nearby_updated",
        candidates: [{ ...SAMPLE_CANDIDATE, source: "carrier_pigeon" }],
      }),
    ).toBe(false);
    expect(
      isUiEvent({
        type: "sessions_updated",
        sessions: [{ ...SAMPLE_SESSION, status: "paused" }],
      }),
    ).toBe(false);
    expect(isUiEvent({ type: "kill_switch_changed" })).toBe(false);
    expect(
      isUiEvent({
        type: "kill_switch_changed",
        state: { halted: true, epoch: 2, source: "invalid" },
      }),
    ).toBe(false);
    expect(
      isUiEvent({
        type: "secret_plane_updated",
        secretPlane: { backend: "op-cli" },
      }),
    ).toBe(false);
    expect(
      isUiEvent({ type: "voice_state_changed", listening: "yes", speaking: false }),
    ).toBe(false);
    expect(
      isUiEvent({ type: "pair_invite_issued", uri: "evaristo://pair?x=1" }),
    ).toBe(false);
    expect(isUiEvent({ type: "theme_changed", theme: "nord" })).toBe(false);
    expect(isUiEvent({ type: "turn_recorded" })).toBe(false);
    expect(
      isUiEvent({
        type: "turn_recorded",
        turn: { ...SAMPLE_TURN, latencyMs: Number.NaN },
      }),
    ).toBe(false);
    expect(isUiEvent({ type: "screen_watcher_updated", status: { enabled: true } })).toBe(false);
    expect(isUiEvent({ type: "mcu_ports_updated", ports: [{ port: 123 }] })).toBe(false);
    expect(
      isUiEvent({
        type: "fleet_dispatch_planned",
        batchId: 3,
        source: "invented_source",
        targetSpokes: ["edge-pi-02"],
        focusSheet: null,
      }),
    ).toBe(false);
    expect(
      isUiEvent({
        type: "node_task_updated",
        spokeId: "edge-pi-02",
        summary: { busy: true },
        task: SAMPLE_TASK,
      }),
    ).toBe(false);
    expect(isUiEvent({ type: "error", message: 42 })).toBe(false);
  });
});

describe("applyUiEvent", () => {
  test("updates state across all 14 UiEvent variants", () => {
    let state = makeState();

    state = applyUiEvent(state, { type: "library_updated", devices: [SAMPLE_CARD] }, "raspberry_pi");
    expect(state.snapshot.library).toEqual([SAMPLE_CARD]);

    state = applyUiEvent(
      state,
      { type: "nearby_updated", candidates: [SAMPLE_CANDIDATE] },
      "linux_omarchy",
    );
    expect(state.snapshot.nearby).toEqual([SAMPLE_CANDIDATE]);

    state = applyUiEvent(
      state,
      { type: "sessions_updated", sessions: [SAMPLE_SESSION] },
      "linux_omarchy",
    );
    expect(state.snapshot.sessions).toEqual([SAMPLE_SESSION]);

    state = applyUiEvent(
      state,
      {
        type: "kill_switch_changed",
        state: { halted: true, epoch: 9, source: "voice_command" },
      },
      "linux_omarchy",
    );
    expect(state.snapshot.killSwitch).toEqual({
      halted: true,
      epoch: 9,
      source: "voice_command",
    });

    const updatedSecretPlane = {
      backend: "op-cli",
      vaultName: "Autarky",
      sshAgentDetected: true,
      rateLimitRemaining: 77,
      bindings: [
        {
          refUri: "op://Autarky/runtime/token",
          healthy: true,
          rateLimitRemaining: 77,
        },
      ],
    };
    state = applyUiEvent(
      state,
      { type: "secret_plane_updated", secretPlane: updatedSecretPlane },
      "linux_omarchy",
    );
    expect(state.snapshot.secretPlane).toEqual(updatedSecretPlane);

    state = applyUiEvent(
      state,
      { type: "voice_state_changed", listening: true, speaking: true },
      "linux_omarchy",
    );
    expect(state.listening).toBe(true);
    expect(state.speaking).toBe(true);

    const invite = buildPreviewInvite("windows_pc", 1_700_000_000_000);
    state = applyUiEvent(
      state,
      {
        type: "pair_invite_issued",
        uri: invite.uri,
        shellCommand: invite.shellCommand,
      },
      "windows_pc",
    );
    expect(state.pairInvite).toEqual(invite);

    const nextTheme: ThemePreset = "gruvbox";
    state = applyUiEvent(state, { type: "theme_changed", theme: nextTheme }, "windows_pc");
    expect(state.snapshot.theme).toBe("gruvbox");

    state = applyUiEvent(state, { type: "turn_recorded", turn: SAMPLE_TURN }, "windows_pc");
    expect(state.snapshot.recentTurns[0]).toEqual(SAMPLE_TURN);

    state = applyUiEvent(
      state,
      { type: "screen_watcher_updated", status: SAMPLE_SCREEN_STATUS },
      "windows_pc",
    );
    expect(state.snapshot.screenWatcher).toEqual(SAMPLE_SCREEN_STATUS);

    state = applyUiEvent(
      state,
      { type: "mcu_ports_updated", ports: SAMPLE_MCU_PORTS },
      "windows_pc",
    );
    expect(state.snapshot.mcuPorts).toEqual(SAMPLE_MCU_PORTS);

    const beforePlanned = state;
    state = applyUiEvent(
      state,
      {
        type: "fleet_dispatch_planned",
        batchId: 3,
        source: "quick_rule_fallback",
        targetSpokes: ["edge-pi-02"],
        focusSheet: "edge-pi-02",
      },
      "windows_pc",
    );
    expect(state).toBe(beforePlanned);

    const taskSummary = {
      busy: true,
      queuedCount: 1,
      activeTask: SAMPLE_TASK,
      lastCompletedTask: null,
      lastScreenVerdict: null,
    };
    state = applyUiEvent(
      state,
      { type: "library_updated", devices: [SAMPLE_CARD] },
      "windows_pc",
    );
    state = applyUiEvent(
      state,
      {
        type: "node_task_updated",
        spokeId: "edge-pi-02",
        summary: taskSummary,
        task: SAMPLE_TASK,
      },
      "windows_pc",
    );
    expect(state.snapshot.library[0]?.evaristoActive).toBe(true);
    expect(state.snapshot.library[0]?.evaristo).toEqual(taskSummary);

    const beforeError = state;
    state = applyUiEvent(state, { type: "error", message: "boom" }, "windows_pc");
    expect(state).toBe(beforeError);
  });

  test("caps recentTurns to MAX_RECENT_TURNS and deduplicates by turnId", () => {
    let state = makeState();
    state = {
      ...state,
      snapshot: { ...state.snapshot, recentTurns: [] },
    };

    for (let i = 1; i <= MAX_RECENT_TURNS + 5; i += 1) {
      state = applyUiEvent(
        state,
        {
          type: "turn_recorded",
          turn: {
            turnId: i,
            transcript: `turn ${i}`,
            outcomeLabel: "ok",
            latencyMs: 10 + i,
          },
        },
        "linux_omarchy",
      );
    }

    expect(state.snapshot.recentTurns).toHaveLength(MAX_RECENT_TURNS);
    expect(state.snapshot.recentTurns[0]?.turnId).toBe(MAX_RECENT_TURNS + 5);
    expect(state.snapshot.recentTurns[MAX_RECENT_TURNS - 1]?.turnId).toBe(6);

    const updatedTurn: TurnSummary = {
      turnId: 20,
      transcript: "turn 20 updated",
      outcomeLabel: "deduped",
      latencyMs: 99,
    };
    state = applyUiEvent(state, { type: "turn_recorded", turn: updatedTurn }, "linux_omarchy");
    expect(state.snapshot.recentTurns).toHaveLength(MAX_RECENT_TURNS);
    expect(state.snapshot.recentTurns[0]).toEqual(updatedTurn);
    expect(
      state.snapshot.recentTurns.filter((turn) => turn.turnId === 20),
    ).toHaveLength(1);
  });
});

describe("buildPreviewInvite", () => {
  test("matches PairInviteUri format and Rust CLI commands across device classes", () => {
    const fixedNow = 1_700_000_000_000;
    const cases: readonly (readonly [DeviceClass, string])[] = [
      ["mac_studio_or_book", "tier-a"],
      ["linux_omarchy", "tier-a"],
      ["windows_pc", "tier-a"],
      ["server", "tier-a"],
      ["raspberry_pi", "tier-b"],
      ["microcontroller", "tier-c"],
    ];

    for (const [deviceClass, expectedTier] of cases) {
      const invite = buildPreviewInvite(deviceClass, fixedNow);
      expect(invite.deviceClass).toBe(deviceClass);
      expect(invite.uri).toMatch(INVITE_URI_RE);
      expect(invite.uri).toContain(`&tier=${expectedTier}&pk=`);
      expect(invite.uri).toContain(`&exp=${fixedNow + 10 * 60 * 1000}&`);

      if (deviceClass === "microcontroller") {
        expect(invite.shellCommand).toBe(
          "Connect MCU via USB to Brain host (brain-mac); auto-detected in Nearby",
        );
      } else {
        expect(invite.shellCommand).toBe(
          `autarky-one spoke join "${invite.uri}"`,
        );
      }
    }
  });
});

describe("applyLocalCommand", () => {
  test("toggles screen watcher enabled state and respects halted latch", () => {
    const initial = makeState();
    const enabledState = applyLocalCommand(initial, {
      type: "toggle_screen_watcher",
      enabled: true,
    });
    expect(enabledState.snapshot.screenWatcher).toEqual({
      ...initial.snapshot.screenWatcher,
      enabled: true,
    });

    const disabledState = applyLocalCommand(enabledState, {
      type: "toggle_screen_watcher",
      enabled: false,
    });
    expect(disabledState.snapshot.screenWatcher).toEqual({
      ...initial.snapshot.screenWatcher,
      enabled: false,
    });

    const haltedState: FleetClientState = {
      ...initial,
      snapshot: {
        ...initial.snapshot,
        killSwitch: { halted: true, epoch: 2, source: "ui_button" },
      },
    };
    const refusedEnable = applyLocalCommand(haltedState, {
      type: "toggle_screen_watcher",
      enabled: true,
    });
    expect(refusedEnable.snapshot.screenWatcher.enabled).toBe(false);

    const haltedActive: FleetClientState = {
      ...haltedState,
      snapshot: {
        ...haltedState.snapshot,
        screenWatcher: { ...haltedState.snapshot.screenWatcher, enabled: true },
      },
    };
    const allowedDisable = applyLocalCommand(haltedActive, {
      type: "toggle_screen_watcher",
      enabled: false,
    });
    expect(allowedDisable.snapshot.screenWatcher.enabled).toBe(false);
  });

  test("leaves local snapshot intact for live-only node task and MCU commands", () => {
    const initial = makeState();
    expect(
      applyLocalCommand(initial, {
        type: "dispatch_node_task",
        spokeId: null,
        intent: "screen_triage",
        instruction: null,
      }),
    ).toBe(initial);
    expect(
      applyLocalCommand(initial, {
        type: "cancel_node_task",
        spokeId: "edge-pi-02",
        taskId: 7,
      }),
    ).toBe(initial);
    expect(
      applyLocalCommand(initial, {
        type: "ping_mcu",
        port: "/dev/cu.usbserial-2140",
      }),
    ).toBe(initial);
    expect(
      applyLocalCommand(initial, {
        type: "set_mcu_pin",
        port: "/dev/cu.usbserial-2140",
        pin: 13,
        high: true,
      }),
    ).toBe(initial);
  });
});

describe("fleet-scoped theme storage", () => {
  test("keys theme persistence by fleetId without cross-fleet collisions", () => {
    const originalWindow = globalThis.window;
    const store = new Map<string, string>();
    Object.defineProperty(globalThis, "window", {
      value: {
        localStorage: {
          getItem: (key: string) => store.get(key) ?? null,
          setItem: (key: string, val: string) => {
            store.set(key, val);
          },
        },
      },
      configurable: true,
      writable: true,
    });

    try {
      expect(themeStorageKeyForFleet("studio")).toBe("autarky_theme_studio");
      expect(themeStorageKeyForFleet("lab")).toBe("autarky_theme_lab");
      saveStoredTheme("gruvbox", "studio");
      saveStoredTheme("everforest", "lab");
      expect(loadStoredTheme("studio")).toBe("gruvbox");
      expect(loadStoredTheme("lab")).toBe("everforest");
      expect(loadStoredTheme("default")).toBeNull();
    } finally {
      Object.defineProperty(globalThis, "window", {
        value: originalWindow,
        configurable: true,
        writable: true,
      });
    }
  });
});

interface FakeBrain {
  sockets: FakeBrainSocket[];
  delays: number[];
  modes: ConnectionMode[];
  fetchCount: () => number;
  setReachable: (reachable: boolean) => void;
  runReconnect: () => Promise<void>;
  handle: BrainConnectionHandle;
}

class FakeBrainSocket {
  static readonly OPEN = 1;
  static created: FakeBrainSocket[] = [];
  readyState = 0;
  sent: string[] = [];
  onopen: (() => void) | null = null;
  onclose: (() => void) | null = null;
  onmessage: ((event: { data: string }) => void) | null = null;
  onerror: (() => void) | null = null;
  constructor(_url: string) {
    FakeBrainSocket.created.push(this);
  }
  send(data: string): void {
    this.sent.push(data);
  }
  close(): void {
    this.readyState = 3;
  }
  open(): void {
    this.readyState = FakeBrainSocket.OPEN;
    this.onopen?.();
  }
  drop(): void {
    this.readyState = 3;
    this.onclose?.();
  }
}

async function flushMicrotasks(): Promise<void> {
  for (let i = 0; i < 5; i += 1) {
    await Promise.resolve();
  }
}

async function withFakeBrain(
  run: (brain: FakeBrain) => Promise<void>,
): Promise<void> {
  const originals = new Map(
    ["window", "fetch", "WebSocket"].map((name) => [
      name,
      Object.getOwnPropertyDescriptor(globalThis, name),
    ]),
  );
  const replaceGlobal = (name: string, value: unknown) =>
    Object.defineProperty(globalThis, name, {
      value,
      configurable: true,
      writable: true,
    });

  FakeBrainSocket.created = [];
  const delays: number[] = [];
  const reconnects: Array<() => void> = [];
  const modes: ConnectionMode[] = [];
  let fetchCount = 0;
  let reachable = true;

  replaceGlobal("window", {
    location: { search: "", protocol: "http:", host: "127.0.0.1:7421" },
    setTimeout: (fn: () => void, ms: number) => {
      if (ms < 1500) {
        delays.push(ms);
        reconnects.push(fn);
      }
      return delays.length;
    },
    clearTimeout: (_id: number) => {},
    localStorage: { getItem: () => null, setItem: () => {} },
  });
  replaceGlobal("WebSocket", FakeBrainSocket);
  replaceGlobal("fetch", async () => {
    fetchCount += 1;
    if (!reachable) {
      throw new Error("brain restarting");
    }
    return new Response(JSON.stringify(PREVIEW_SNAPSHOT), {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  });

  try {
    const handle = connectBrainClient({
      onLiveSnapshot: () => {},
      onEvent: () => {},
      onMode: (mode) => modes.push(mode),
    });
    await flushMicrotasks();
    await run({
      sockets: FakeBrainSocket.created,
      delays,
      modes,
      fetchCount: () => fetchCount,
      setReachable: (next) => {
        reachable = next;
      },
      runReconnect: async () => {
        reconnects.shift()?.();
        await flushMicrotasks();
      },
      handle,
    });
    handle.close();
  } finally {
    for (const [name, descriptor] of originals) {
      if (descriptor) {
        Object.defineProperty(globalThis, name, descriptor);
      } else {
        Reflect.deleteProperty(globalThis, name);
      }
    }
  }
}

describe("connectBrainClient connection state", () => {
  test("keeps retrying with backoff instead of falling back to preview after a live session", async () => {
    await withFakeBrain(async (brain) => {
      brain.sockets[0].open();
      brain.setReachable(false);
      brain.sockets[0].drop();
      await brain.runReconnect();

      expect(brain.fetchCount()).toBe(2);
      expect(brain.delays).toEqual([500, 1000]);
      expect(brain.modes.includes("preview")).toBe(false);
    });
  });

  test("is live only while the command socket is open", async () => {
    await withFakeBrain(async (brain) => {
      expect(brain.modes).toEqual([]);
      brain.sockets[0].open();
      expect(brain.modes.at(-1)).toBe("live");
      brain.sockets[0].drop();
      expect(brain.modes.at(-1)).toBe("reconnecting");
      await brain.runReconnect();
      expect(brain.modes.at(-1)).toBe("reconnecting");
      brain.sockets[1].open();
      expect(brain.modes.at(-1)).toBe("live");
    });
  });

  test("send reports whether the kill-switch reached the socket", async () => {
    await withFakeBrain(async (brain) => {
      const halt: UiCommand = { type: "trigger_kill_switch" };
      expect(brain.handle.send(halt)).toBe(false);
      brain.sockets[0].open();
      expect(brain.handle.send(halt)).toBe(true);
      expect(brain.sockets[0].sent).toEqual([JSON.stringify(halt)]);
      brain.sockets[0].drop();
      expect(brain.handle.send(halt)).toBe(false);
      expect(brain.sockets[0].sent).toHaveLength(1);
    });
  });
});

describe("mergeRecentTasks", () => {
  const makeTask = (
    taskId: number,
    updatedAtMs: number,
    status: NodeTaskView["status"],
  ): NodeTaskView => ({
    taskId,
    batchId: null,
    spokeId: "node2-mac",
    intent: "check_tests",
    origin: "device_sheet",
    location: "remote_mesh",
    status,
    instruction: "run tests",
    summary: null,
    startedAtMs: 1000,
    updatedAtMs,
    latencyMs: null,
    targetDisplay: null,
    currentStep: null,
    pendingConsent: null,
    recentSteps: [],
  });

  test("preserves newer live WS tasks when stale HTTP detail resolves", () => {
    const existing = [
      makeTask(2, 2000, "running"),
      makeTask(1, 1800, "succeeded"),
    ];
    const incoming = [
      makeTask(1, 1200, "running"),
      makeTask(3, 1500, "succeeded"),
    ];
    const merged = mergeRecentTasks(existing, incoming);
    expect(merged.map((t) => [t.taskId, t.updatedAtMs, t.status])).toEqual([
      [2, 2000, "running"],
      [1, 1800, "succeeded"],
      [3, 1500, "succeeded"],
    ]);
  });

  test("caps merged list at MAX_RECENT_NODE_TASKS newest entries", () => {
    const incoming = Array.from({ length: MAX_RECENT_NODE_TASKS + 5 }, (_, i) =>
      makeTask(i + 1, 1000 + i, "succeeded"),
    );
    const merged = mergeRecentTasks([], incoming);
    expect(merged).toHaveLength(MAX_RECENT_NODE_TASKS);
    expect(merged[0]?.taskId).toBe(MAX_RECENT_NODE_TASKS + 5);
  });

  test("advances same-millisecond task status monotonically and ignores stale HTTP ties", () => {
    const afterRunning = mergeRecentTasks(
      [makeTask(1, 1000, "queued")],
      [makeTask(1, 1000, "running")],
    );
    expect(afterRunning[0]?.status).toBe("running");

    const afterFailed = mergeRecentTasks(afterRunning, [
      makeTask(1, 1000, "failed"),
    ]);
    expect(afterFailed[0]?.status).toBe("failed");

    const afterStaleHttpQueued = mergeRecentTasks(afterFailed, [
      makeTask(1, 1000, "queued"),
    ]);
    expect(afterStaleHttpQueued[0]?.status).toBe("failed");

    const afterSameRankIncoming = mergeRecentTasks(
      [{ ...makeTask(1, 1000, "failed"), summary: "old" }],
      [{ ...makeTask(1, 1000, "failed"), summary: "new" }],
    );
    expect(afterSameRankIncoming[0]?.summary).toBe("new");

    const step1 = {
      stepIdx: 0,
      actionSummary: "click button",
      fingerprintHex: "aa",
      verified: true,
      postFrameSha256Hex: null,
      executedAtMs: 1000,
    };
    const step2 = {
      stepIdx: 1,
      actionSummary: "type text",
      fingerprintHex: "bb",
      verified: true,
      postFrameSha256Hex: null,
      executedAtMs: 1000,
    };
    const mergedLongerSteps = mergeRecentTasks(
      [{ ...makeTask(1, 1000, "running"), recentSteps: [step1, step2] }],
      [{ ...makeTask(1, 1000, "running"), recentSteps: [step1] }],
    );
    expect(mergedLongerSteps[0]?.recentSteps).toHaveLength(2);
  });

  test("compares evaristo summary progress using max timestamp and status rank", () => {
    const liveCompleted = {
      busy: false,
      queuedCount: 0,
      activeTask: makeTask(2, 900, "queued"),
      lastCompletedTask: makeTask(1, 1000, "failed"),
      lastScreenVerdict: null,
    };
    const staleHttpQueued = {
      busy: true,
      queuedCount: 1,
      activeTask: makeTask(1, 1000, "queued"),
      lastCompletedTask: null,
      lastScreenVerdict: null,
    };
    expect(isEvaristoSummaryNewer(liveCompleted, staleHttpQueued)).toBe(true);
    expect(isEvaristoSummaryNewer(staleHttpQueued, liveCompleted)).toBe(false);
    expect(isEvaristoSummaryNewer(liveCompleted, liveCompleted)).toBe(false);
  });
});

describe("phase 4 desktop contracts", () => {
  const sampleDetail: DeviceDetailView = {
    card: SAMPLE_CARD,
    osSummary: "macOS 15",
    chipSummary: "M4 Pro",
    loadPct: 12,
    batteryPct: 100,
    capabilities: ["screen_share"],
    secretHealth: [],
    dualBootPair: null,
    recentTasks: [SAMPLE_TASK],
    securityFooter: "Secured",
    sessionBootId: "boot-001",
    displays: [
      {
        displayId: 3,
        name: "External",
        isPrimary: false,
        bounds: { x: -1050, y: -1050, width: 1050, height: 1680 },
        pixelWidth: 1050,
        pixelHeight: 1680,
        scaleFactor: 1.0,
        refreshHz: 60,
      },
    ],
    permissions: {
      screenRecording: "granted",
      accessibility: "granted",
      postInput: "granted",
      listenInput: "denied",
      portalRemoteDesktop: "not_applicable",
      elevatedUipiRestricted: false,
      secureEventInputActive: false,
    },
    canCaptureScreen: true,
    canInjectInput: true,
    canRenderOverlay: true,
    keyboardLayout: "US",
  };

  test("accepts capabilities_updated, overlays_cleared, desktop_control, and new statuses", () => {
    expect(
      isUiEvent({
        type: "capabilities_updated",
        spokeId: "edge-pi-02",
        detail: sampleDetail,
      }),
    ).toBe(true);
    expect(
      isUiEvent({
        type: "overlays_cleared",
        spokeId: "edge-pi-02",
        displayId: 3,
      }),
    ).toBe(true);
    expect(
      isUiEvent({
        type: "overlays_cleared",
        spokeId: "edge-pi-02",
        displayId: null,
      }),
    ).toBe(true);

    for (const status of ["paused", "paused_by_user_takeover", "awaiting_consent"] as const) {
      const task: NodeTaskView = {
        ...SAMPLE_TASK,
        intent: "desktop_control",
        status,
        targetDisplay: 3,
        currentStep: 1,
        recentSteps: [
          {
            stepIdx: 0,
            actionSummary: "click button",
            fingerprintHex: "deadbeef",
            verified: true,
            postFrameSha256Hex: "a".repeat(64),
            executedAtMs: 1_700_000_000_010,
          },
        ],
      };
      expect(
        isUiEvent({
          type: "node_task_updated",
          spokeId: "edge-pi-02",
          summary: {
            busy: true,
            queuedCount: 0,
            activeTask: task,
            lastCompletedTask: null,
            lastScreenVerdict: null,
          },
          task,
        }),
      ).toBe(true);
    }

    const baseState = makeState();
    const targetCardId = baseState.snapshot.library[0].id;
    const started = applyLocalCommand(baseState, {
      type: "start_desktop_task",
      target: { spokeId: targetCardId, displayId: 2, sessionBootId: "boot-001" },
      instruction: "open terminal",
    });
    const startedCard = started.snapshot.library.find((c) => c.id === targetCardId);
    expect(startedCard?.evaristo.busy).toBe(true);
    expect(startedCard?.evaristo.activeTask?.intent).toBe("desktop_control");
    expect(startedCard?.evaristo.activeTask?.status).toBe("running");
    expect(startedCard?.evaristo.activeTask?.targetDisplay).toBe(2);
    expect(startedCard?.evaristo.activeTask?.location).toBe("local_brain");
    const startedTaskId = startedCard?.evaristo.activeTask?.taskId ?? 0;
    expect(startedTaskId).toBeGreaterThan(0);

    const offlineBlocked = applyLocalCommand(baseState, {
      type: "start_desktop_task",
      target: {
        spokeId: "workstation-linux",
        displayId: 1,
        sessionBootId: "boot-off",
      },
      instruction: "open terminal",
    });
    expect(offlineBlocked).toEqual(baseState);

    const haltedState: FleetClientState = {
      ...baseState,
      snapshot: {
        ...baseState.snapshot,
        killSwitch: { halted: true, epoch: 9, source: "ui_button" },
      },
    };
    expect(
      applyLocalCommand(haltedState, {
        type: "start_desktop_task",
        target: { spokeId: targetCardId, displayId: 1, sessionBootId: "boot-001" },
        instruction: "open terminal",
      }),
    ).toEqual(haltedState);

    const paused = applyLocalCommand(started, {
      type: "pause_node_task",
      spokeId: targetCardId,
      taskId: startedTaskId,
    });
    expect(
      paused.snapshot.library.find((c) => c.id === targetCardId)?.evaristo
        .activeTask?.status,
    ).toBe("paused");

    const pausedHalted: FleetClientState = {
      ...paused,
      snapshot: {
        ...paused.snapshot,
        killSwitch: { halted: true, epoch: 10, source: "ui_button" },
      },
    };
    expect(
      applyLocalCommand(pausedHalted, {
        type: "resume_node_task",
        spokeId: targetCardId,
        taskId: startedTaskId,
      }),
    ).toEqual(pausedHalted);

    const resumed = applyLocalCommand(paused, {
      type: "resume_node_task",
      spokeId: targetCardId,
      taskId: startedTaskId,
    });
    expect(
      resumed.snapshot.library.find((c) => c.id === targetCardId)?.evaristo
        .activeTask?.status,
    ).toBe("running");

    const steered = applyLocalCommand(resumed, {
      type: "steer_node_task",
      spokeId: targetCardId,
      taskId: startedTaskId,
      correction: "use left window",
    });
    const steeredTask = steered.snapshot.library.find(
      (c) => c.id === targetCardId,
    )?.evaristo.activeTask;
    expect(steeredTask?.recentSteps).toHaveLength(2);
    expect(steeredTask?.recentSteps[1]?.actionSummary).toContain(
      "use left window",
    );

    const cleared = applyLocalCommand(steered, {
      type: "clear_overlays",
      spokeId: targetCardId,
      displayId: 2,
    });
    expect(cleared).toEqual(steered);

    const cancelled = applyLocalCommand(steered, {
      type: "cancel_node_task",
      spokeId: targetCardId,
      taskId: steeredTask!.taskId,
    });
    const cancelledCard = cancelled.snapshot.library.find(
      (c) => c.id === targetCardId,
    );
    expect(cancelledCard?.evaristo.activeTask).toBeNull();
    expect(cancelledCard?.evaristo.lastCompletedTask?.status).toBe("cancelled");

    const nowMs = Date.now();
    const pendingConsent = {
      consentId: 4,
      target: { spokeId: targetCardId, displayId: 2, sessionBootId: "boot-001" },
      actionSummary: "Delete temp archive",
      riskReason: "Destructive file action",
      frameSeq: 12,
      requestedAtMs: nowMs - 1000,
      expiresAtMs: nowMs + 60_000,
    };
    const consentTask: NodeTaskView = {
      ...SAMPLE_TASK,
      spokeId: targetCardId,
      taskId: 88,
      intent: "desktop_control",
      status: "awaiting_consent",
      targetDisplay: 2,
      currentStep: 2,
      pendingConsent,
      recentSteps: [],
    };
    const awaitingState: FleetClientState = {
      ...baseState,
      snapshot: {
        ...baseState.snapshot,
        library: baseState.snapshot.library.map((c) =>
          c.id === targetCardId
            ? {
                ...c,
                evaristoActive: true,
                evaristo: {
                  ...c.evaristo,
                  busy: true,
                  activeTask: consentTask,
                },
              }
            : c,
        ),
      },
    };
    const approved = applyLocalCommand(awaitingState, {
      type: "resolve_consent",
      spokeId: targetCardId,
      taskId: 88,
      consentId: 4,
      decision: "approve",
    });
    const approvedTask = approved.snapshot.library.find(
      (c) => c.id === targetCardId,
    )?.evaristo.activeTask;
    expect(approvedTask?.status).toBe("running");
    expect(approvedTask?.pendingConsent).toBeNull();
    expect(approvedTask?.recentSteps).toHaveLength(1);

    const denied = applyLocalCommand(awaitingState, {
      type: "resolve_consent",
      spokeId: targetCardId,
      taskId: 88,
      consentId: 4,
      decision: "deny",
    });
    const deniedCard = denied.snapshot.library.find((c) => c.id === targetCardId);
    expect(deniedCard?.evaristo.activeTask).toBeNull();
    expect(deniedCard?.evaristo.lastCompletedTask?.status).toBe("cancelled");

    const expiredAwaitingState: FleetClientState = {
      ...awaitingState,
      snapshot: {
        ...awaitingState.snapshot,
        library: awaitingState.snapshot.library.map((c) =>
          c.id === targetCardId
            ? {
                ...c,
                evaristo: {
                  ...c.evaristo,
                  activeTask: {
                    ...consentTask,
                    pendingConsent: {
                      ...pendingConsent,
                      expiresAtMs: nowMs - 1000,
                    },
                  },
                },
              }
            : c,
        ),
      },
    };
    const expiredApprove = applyLocalCommand(expiredAwaitingState, {
      type: "resolve_consent",
      spokeId: targetCardId,
      taskId: 88,
      consentId: 4,
      decision: "approve",
    });
    expect(
      expiredApprove.snapshot.library.find((c) => c.id === targetCardId)
        ?.evaristo.activeTask?.status,
    ).toBe("awaiting_consent");

    const capEventState = applyUiEvent(
      awaitingState,
      {
        type: "capabilities_updated",
        spokeId: targetCardId,
        detail: {
          ...sampleDetail,
          card: {
            ...SAMPLE_CARD,
            id: targetCardId,
            evaristo: {
              ...SAMPLE_CARD.evaristo,
              busy: false,
              activeTask: null,
            },
          },
        },
      },
      "mac_studio_or_book",
    );
    expect(
      capEventState.snapshot.library.find((c) => c.id === targetCardId)
        ?.evaristo.activeTask?.status,
    ).toBe("awaiting_consent");

    const mergedSteps = mergeRecentTasks(
      [
        {
          ...consentTask,
          recentSteps: [
            {
              stepIdx: 0,
              actionSummary: "click submit",
              fingerprintHex: "deadbeef",
              verified: true,
              postFrameSha256Hex: "a".repeat(64),
              executedAtMs: nowMs,
            },
          ],
        },
      ],
      [
        {
          ...consentTask,
          pendingConsent: null,
          recentSteps: [],
        },
      ],
    );
    expect(mergedSteps[0]?.recentSteps).toHaveLength(1);
    expect(mergedSteps[0]?.pendingConsent?.consentId).toBe(4);
  });

  test("rejects malformed recentSteps, displays, and permissions payloads", () => {
    const badStepsTask = {
      ...SAMPLE_TASK,
      recentSteps: [{ stepIdx: "zero" }],
    };
    expect(
      isUiEvent({
        type: "node_task_updated",
        spokeId: "edge-pi-02",
        summary: {
          busy: true,
          queuedCount: 0,
          activeTask: badStepsTask,
          lastCompletedTask: null,
          lastScreenVerdict: null,
        },
        task: badStepsTask,
      }),
    ).toBe(false);

    expect(
      isUiEvent({
        type: "capabilities_updated",
        spokeId: "edge-pi-02",
        detail: {
          ...sampleDetail,
          displays: [{ displayId: "bad" }],
        },
      }),
    ).toBe(false);

    expect(
      isUiEvent({
        type: "capabilities_updated",
        spokeId: "edge-pi-02",
        detail: {
          ...sampleDetail,
          permissions: {
            ...sampleDetail.permissions,
            screenRecording: "maybe",
          },
        },
      }),
    ).toBe(false);
  });
});
