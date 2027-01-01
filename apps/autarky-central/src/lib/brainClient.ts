import type {
  CapabilityAction,
  DecisionSource,
  DeviceCardView,
  DeviceClass,
  DeviceDetailView,
  DeviceTier,
  DiscoverySource,
  FleetIntent,
  HaltSource,
  KillSwitchState,
  McuPortView,
  McuStatusTone,
  NearbyCandidateView,
  NodeEvaristoSummary,
  NodeTaskStatus,
  NodeTaskView,
  PermissionState,
  RoutePolicy,
  RoutePreference,
  ScreenAction,
  ScreenTriageView,
  ScreenWatcherStatus,
  SecretBindingHealthView,
  SecretPlaneStatus,
  SessionStatus,
  SessionSummaryView,
  TaskExecutionLocation,
  TaskOrigin,
  ThemePreset,
  TurnSummary,
  UiCommand,
  UiEvent,
  UiSnapshot,
} from "../generated";
import { CLASS_META, THEME_ORDER, TIER_URI_SLUG } from "./catalog";
import { buildFallbackDetail, PREVIEW_SNAPSHOT } from "./previewData";

export type ConnectionMode = "connecting" | "live" | "reconnecting" | "preview";

export const MAX_RECENT_TURNS = 25;
export const MAX_RECENT_NODE_TASKS = 20;

function taskStatusRank(status: NodeTaskStatus): number {
  switch (status) {
    case "queued":
      return 0;
    case "running":
    case "paused":
    case "paused_by_user_takeover":
    case "awaiting_consent":
      return 1;
    case "succeeded":
    case "failed":
    case "cancelled":
    case "halted":
      return 2;
  }
}

function isTaskStrictlyNewer(
  candidate: NodeTaskView,
  baseline: NodeTaskView,
): boolean {
  if (candidate.updatedAtMs !== baseline.updatedAtMs) {
    return candidate.updatedAtMs > baseline.updatedAtMs;
  }
  return taskStatusRank(candidate.status) > taskStatusRank(baseline.status);
}

function evaristoProgress(summary: NodeEvaristoSummary): {
  updatedAtMs: number;
  statusRank: number;
} {
  let bestUpdatedAtMs = -1;
  let bestRank = -1;
  for (const task of [summary.activeTask, summary.lastCompletedTask]) {
    if (!task) {
      continue;
    }
    const rank = taskStatusRank(task.status);
    if (
      task.updatedAtMs > bestUpdatedAtMs ||
      (task.updatedAtMs === bestUpdatedAtMs && rank > bestRank)
    ) {
      bestUpdatedAtMs = task.updatedAtMs;
      bestRank = rank;
    }
  }
  return { updatedAtMs: bestUpdatedAtMs, statusRank: bestRank };
}

export function isEvaristoSummaryNewer(
  candidate: NodeEvaristoSummary,
  baseline: NodeEvaristoSummary,
): boolean {
  const c = evaristoProgress(candidate);
  const b = evaristoProgress(baseline);
  if (c.updatedAtMs !== b.updatedAtMs) {
    return c.updatedAtMs > b.updatedAtMs;
  }
  return c.statusRank > b.statusRank;
}

export function mergeRecentTasks(
  existing: readonly NodeTaskView[],
  incoming: readonly NodeTaskView[],
  maxCount: number = MAX_RECENT_NODE_TASKS,
): NodeTaskView[] {
  const byId = new Map<number, NodeTaskView>();
  for (const task of incoming) {
    byId.set(task.taskId, task);
  }
  for (const task of existing) {
    const current = byId.get(task.taskId);
    if (!current || isTaskStrictlyNewer(task, current)) {
      byId.set(task.taskId, task);
      continue;
    }
    if (
      current.updatedAtMs === task.updatedAtMs &&
      taskStatusRank(current.status) === taskStatusRank(task.status)
    ) {
      const mergedSteps =
        task.recentSteps.length > current.recentSteps.length
          ? task.recentSteps
          : current.recentSteps;
      const mergedConsent =
        current.status === "awaiting_consent" &&
        current.pendingConsent === null &&
        task.pendingConsent !== null
          ? task.pendingConsent
          : current.pendingConsent;
      if (
        mergedSteps !== current.recentSteps ||
        mergedConsent !== current.pendingConsent
      ) {
        byId.set(task.taskId, {
          ...current,
          recentSteps: mergedSteps,
          pendingConsent: mergedConsent,
        });
      }
    }
  }
  return Array.from(byId.values())
    .sort(
      (a, b) =>
        b.updatedAtMs - a.updatedAtMs ||
        taskStatusRank(b.status) - taskStatusRank(a.status) ||
        b.taskId - a.taskId,
    )
    .slice(0, maxCount);
}
const PREVIEW_BRAIN_MESH_ADDR = "100.96.0.2:7421";
const PREVIEW_BRAIN_PUBKEY_HEX = "0123456789abcdef".repeat(4);
const PREVIEW_INVITE_TTL_MS = 10 * 60 * 1000;

export interface PairInviteState {
  uri: string;
  shellCommand: string;
  deviceClass: DeviceClass;
}

export interface FleetClientState {
  mode: ConnectionMode;
  snapshot: UiSnapshot;
  listening: boolean;
  speaking: boolean;
  pairInvite: PairInviteState | null;
}

export const THEME_STORAGE_KEY = "autarky-central.theme";

export function themeStorageKeyForFleet(fleetId: string = "default"): string {
  return `autarky_theme_${fleetId}`;
}

export function loadStoredTheme(fleetId: string = "default"): ThemePreset | null {
  try {
    const raw =
      window.localStorage.getItem(themeStorageKeyForFleet(fleetId)) ??
      (fleetId === "default" ? window.localStorage.getItem(THEME_STORAGE_KEY) : null);
    return THEME_ORDER.find((preset) => preset === raw) ?? null;
  } catch {
    return null;
  }
}

export function saveStoredTheme(theme: ThemePreset, fleetId: string = "default"): void {
  try {
    window.localStorage.setItem(themeStorageKeyForFleet(fleetId), theme);
  } catch {
    return;
  }
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isFiniteNumber(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value);
}

function isNullableString(value: unknown): value is string | null {
  return value === null || typeof value === "string";
}

function isNullableNumber(value: unknown): value is number | null {
  return value === null || isFiniteNumber(value);
}

function makeEnumSet<T extends string>(map: Record<T, true>): ReadonlySet<string> {
  return new Set<string>(Object.keys(map));
}

const THEME_SET: ReadonlySet<string> = new Set<string>(THEME_ORDER);

const DEVICE_CLASS_SET = makeEnumSet<DeviceClass>({
  mac_studio_or_book: true,
  linux_omarchy: true,
  windows_pc: true,
  raspberry_pi: true,
  microcontroller: true,
  server: true,
});

const DEVICE_TIER_SET = makeEnumSet<DeviceTier>({
  tier_a_compute: true,
  tier_b_edge_sbc: true,
  tier_c_microcontroller: true,
});

const DISCOVERY_SOURCE_SET = makeEnumSet<DiscoverySource>({
  cloudflare_one_team: true,
  lan_mdns: true,
  usb_serial: true,
  ble_beacon: true,
});

const SESSION_STATUS_SET = makeEnumSet<SessionStatus>({
  running: true,
  idle: true,
  needs_attention: true,
  blocked: true,
});

const HALT_SOURCE_SET = makeEnumSet<HaltSource>({
  local_hotkey: true,
  ui_button: true,
  voice_command: true,
  brain_broadcast: true,
  panic_guard: true,
});

const CAPABILITY_ACTION_SET = makeEnumSet<CapabilityAction>({
  screen_share: true,
  ssh_terminal: true,
  orca_sessions: true,
  deskflow_input: true,
  autarky_git_sync: true,
  gpio_sensors: true,
  services_logs: true,
  ota_deploy: true,
  serial_monitor: true,
  pin_controls: true,
  flash_firmware: true,
  telemetry_stream: true,
});

const ROUTE_PREFERENCE_SET = makeEnumSet<RoutePreference>({
  local_first: true,
  cloudflare_one_first: true,
});

const SCREEN_ACTION_SET = makeEnumSet<ScreenAction>({
  no_action: true,
  notify_warning: true,
  notify_error: true,
  prompt_user: true,
  alert_halted: true,
});

const MCU_STATUS_TONE_SET = makeEnumSet<McuStatusTone>({
  ok: true,
  warn: true,
  bad: true,
});

const FLEET_INTENT_SET = makeEnumSet<FleetIntent>({
  check_tests: true,
  inspect_logs: true,
  focus_node: true,
  sync_git: true,
  status_summary: true,
  halt_automation: true,
  screen_triage: true,
  desktop_control: true,
});

const DECISION_SOURCE_SET = makeEnumSet<DecisionSource>({
  logprob_model: true,
  direct_action: true,
  quick_rule_fallback: true,
});

const TASK_ORIGIN_SET = makeEnumSet<TaskOrigin>({
  voice: true,
  quick_bar: true,
  device_sheet: true,
  background_watcher: true,
});

const TASK_EXECUTION_LOCATION_SET = makeEnumSet<TaskExecutionLocation>({
  local_brain: true,
  remote_mesh: true,
});

const NODE_TASK_STATUS_SET = makeEnumSet<NodeTaskStatus>({
  queued: true,
  running: true,
  paused: true,
  paused_by_user_takeover: true,
  awaiting_consent: true,
  succeeded: true,
  failed: true,
  cancelled: true,
  halted: true,
});

function isStringArray(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((item) => typeof item === "string");
}

const PERMISSION_STATE_SET = makeEnumSet<PermissionState>({
  granted: true,
  denied: true,
  not_applicable: true,
  unknown: true,
});

function isGlobalCgRect(value: unknown): boolean {
  return (
    isObject(value) &&
    isFiniteNumber(value.x) &&
    isFiniteNumber(value.y) &&
    isFiniteNumber(value.width) &&
    isFiniteNumber(value.height)
  );
}

function isDesktopTarget(value: unknown): boolean {
  return (
    isObject(value) &&
    typeof value.spokeId === "string" &&
    isFiniteNumber(value.displayId) &&
    typeof value.sessionBootId === "string"
  );
}

function isDisplayDescriptor(value: unknown): boolean {
  return (
    isObject(value) &&
    isFiniteNumber(value.displayId) &&
    typeof value.name === "string" &&
    typeof value.isPrimary === "boolean" &&
    isGlobalCgRect(value.bounds) &&
    isFiniteNumber(value.pixelWidth) &&
    isFiniteNumber(value.pixelHeight) &&
    isFiniteNumber(value.scaleFactor) &&
    isNullableNumber(value.refreshHz)
  );
}

function isPermissionState(value: unknown): boolean {
  return typeof value === "string" && PERMISSION_STATE_SET.has(value);
}

function isPermissionPosture(value: unknown): boolean {
  return (
    isObject(value) &&
    isPermissionState(value.screenRecording) &&
    isPermissionState(value.accessibility) &&
    isPermissionState(value.postInput) &&
    isPermissionState(value.listenInput) &&
    isPermissionState(value.portalRemoteDesktop) &&
    typeof value.elevatedUipiRestricted === "boolean" &&
    typeof value.secureEventInputActive === "boolean"
  );
}

function isPendingConsentView(value: unknown): boolean {
  return (
    isObject(value) &&
    isFiniteNumber(value.consentId) &&
    isDesktopTarget(value.target) &&
    typeof value.actionSummary === "string" &&
    typeof value.riskReason === "string" &&
    isFiniteNumber(value.frameSeq) &&
    isFiniteNumber(value.requestedAtMs) &&
    isFiniteNumber(value.expiresAtMs)
  );
}

function isStepRecord(value: unknown): boolean {
  return (
    isObject(value) &&
    isFiniteNumber(value.stepIdx) &&
    typeof value.actionSummary === "string" &&
    typeof value.fingerprintHex === "string" &&
    typeof value.verified === "boolean" &&
    isNullableString(value.postFrameSha256Hex) &&
    isFiniteNumber(value.executedAtMs)
  );
}

function isNodeTaskView(value: unknown): value is NodeTaskView {
  if (!isObject(value)) {
    return false;
  }
  return (
    isFiniteNumber(value.taskId) &&
    isNullableNumber(value.batchId) &&
    typeof value.spokeId === "string" &&
    typeof value.intent === "string" &&
    FLEET_INTENT_SET.has(value.intent) &&
    typeof value.origin === "string" &&
    TASK_ORIGIN_SET.has(value.origin) &&
    typeof value.location === "string" &&
    TASK_EXECUTION_LOCATION_SET.has(value.location) &&
    typeof value.status === "string" &&
    NODE_TASK_STATUS_SET.has(value.status) &&
    typeof value.instruction === "string" &&
    isNullableString(value.summary) &&
    isFiniteNumber(value.startedAtMs) &&
    isFiniteNumber(value.updatedAtMs) &&
    isNullableNumber(value.latencyMs) &&
    isNullableNumber(value.targetDisplay) &&
    isNullableNumber(value.currentStep) &&
    (value.pendingConsent === null || isPendingConsentView(value.pendingConsent)) &&
    Array.isArray(value.recentSteps) &&
    value.recentSteps.every(isStepRecord)
  );
}

function isNodeEvaristoSummary(value: unknown): value is NodeEvaristoSummary {
  if (!isObject(value)) {
    return false;
  }
  return (
    typeof value.busy === "boolean" &&
    isFiniteNumber(value.queuedCount) &&
    (value.activeTask === null || isNodeTaskView(value.activeTask)) &&
    (value.lastCompletedTask === null || isNodeTaskView(value.lastCompletedTask)) &&
    (value.lastScreenVerdict === null || isScreenTriageView(value.lastScreenVerdict))
  );
}

function isThemePreset(value: unknown): value is ThemePreset {
  return typeof value === "string" && THEME_SET.has(value);
}

function isRoutePolicy(value: unknown): value is RoutePolicy {
  if (!isObject(value) || typeof value.mode !== "string") {
    return false;
  }
  switch (value.mode) {
    case "automatic":
      return typeof value.prefer === "string" && ROUTE_PREFERENCE_SET.has(value.prefer);
    case "cloudflare_one_only":
    case "local_only":
      return true;
    default:
      return false;
  }
}

function isDeviceCardView(value: unknown): value is DeviceCardView {
  if (!isObject(value)) {
    return false;
  }
  return (
    typeof value.id === "string" &&
    typeof value.name === "string" &&
    isNullableNumber(value.ordinal) &&
    isStringArray(value.aliases) &&
    typeof value.class === "string" &&
    DEVICE_CLASS_SET.has(value.class) &&
    typeof value.tier === "string" &&
    DEVICE_TIER_SET.has(value.tier) &&
    typeof value.online === "boolean" &&
    isNullableString(value.meshIp) &&
    isNullableString(value.localHost) &&
    typeof value.activeTransport === "string" &&
    isRoutePolicy(value.routePolicy) &&
    isNullableNumber(value.latencyMs) &&
    isFiniteNumber(value.activeOrcaSessions) &&
    typeof value.evaristoActive === "boolean" &&
    isNodeEvaristoSummary(value.evaristo)
  );
}

function isNearbyCandidateView(value: unknown): value is NearbyCandidateView {
  if (!isObject(value)) {
    return false;
  }
  return (
    typeof value.candidateId === "string" &&
    typeof value.source === "string" &&
    DISCOVERY_SOURCE_SET.has(value.source) &&
    typeof value.suggestedName === "string" &&
    typeof value.class === "string" &&
    DEVICE_CLASS_SET.has(value.class) &&
    typeof value.endpointHint === "string" &&
    isNullableString(value.bridgeSpoke)
  );
}

function isSessionSummaryView(value: unknown): value is SessionSummaryView {
  if (!isObject(value)) {
    return false;
  }
  return (
    typeof value.sessionId === "string" &&
    typeof value.provider === "string" &&
    typeof value.spokeId === "string" &&
    typeof value.title === "string" &&
    typeof value.status === "string" &&
    SESSION_STATUS_SET.has(value.status) &&
    isNullableString(value.worktree)
  );
}

function isTurnSummary(value: unknown): value is TurnSummary {
  if (!isObject(value)) {
    return false;
  }
  return (
    isFiniteNumber(value.turnId) &&
    typeof value.transcript === "string" &&
    typeof value.outcomeLabel === "string" &&
    isFiniteNumber(value.latencyMs)
  );
}

function isKillSwitchState(value: unknown): value is KillSwitchState {
  if (!isObject(value)) {
    return false;
  }
  return (
    typeof value.halted === "boolean" &&
    isFiniteNumber(value.epoch) &&
    (value.source === null ||
      (typeof value.source === "string" && HALT_SOURCE_SET.has(value.source)))
  );
}

function isSecretBindingHealthView(value: unknown): value is SecretBindingHealthView {
  if (!isObject(value)) {
    return false;
  }
  return (
    typeof value.refUri === "string" &&
    typeof value.healthy === "boolean" &&
    isNullableNumber(value.rateLimitRemaining)
  );
}

function isSecretPlaneStatus(value: unknown): value is SecretPlaneStatus {
  if (!isObject(value)) {
    return false;
  }
  return (
    typeof value.backend === "string" &&
    typeof value.vaultName === "string" &&
    typeof value.sshAgentDetected === "boolean" &&
    isNullableNumber(value.rateLimitRemaining) &&
    Array.isArray(value.bindings) &&
    value.bindings.every(isSecretBindingHealthView)
  );
}

function isScreenTriageView(value: unknown): value is ScreenTriageView {
  if (!isObject(value)) {
    return false;
  }
  return (
    isNullableString(value.spokeId) &&
    typeof value.actionable === "boolean" &&
    isFiniteNumber(value.actionableProb) &&
    typeof value.recommendedAction === "string" &&
    SCREEN_ACTION_SET.has(value.recommendedAction) &&
    isFiniteNumber(value.urgencyScore) &&
    typeof value.appName === "string" &&
    typeof value.summaryLabel === "string" &&
    isFiniteNumber(value.capturedAtMs) &&
    isFiniteNumber(value.latencyMs) &&
    typeof value.blockedByPrivacy === "boolean"
  );
}

function isScreenWatcherStatus(value: unknown): value is ScreenWatcherStatus {
  if (!isObject(value)) {
    return false;
  }
  return (
    typeof value.enabled === "boolean" &&
    typeof value.backend === "string" &&
    isFiniteNumber(value.blockedCount) &&
    (value.lastVerdict === null || isScreenTriageView(value.lastVerdict)) &&
    isNullableString(value.lastError)
  );
}

function isMcuPortView(value: unknown): value is McuPortView {
  if (!isObject(value)) {
    return false;
  }
  return (
    typeof value.port === "string" &&
    typeof value.label === "string" &&
    isNullableString(value.lastStatus) &&
    (value.lastStatusTone === null ||
      (typeof value.lastStatusTone === "string" &&
        MCU_STATUS_TONE_SET.has(value.lastStatusTone))) &&
    isNullableString(value.lastTelemetry)
  );
}

export function isSnapshot(value: unknown): value is UiSnapshot {
  if (!isObject(value)) {
    return false;
  }
  return (
    isFiniteNumber(value.version) &&
    typeof value.fleetId === "string" &&
    isThemePreset(value.theme) &&
    isKillSwitchState(value.killSwitch) &&
    isSecretPlaneStatus(value.secretPlane) &&
    isScreenWatcherStatus(value.screenWatcher) &&
    Array.isArray(value.mcuPorts) &&
    value.mcuPorts.every(isMcuPortView) &&
    Array.isArray(value.library) &&
    value.library.every(isDeviceCardView) &&
    Array.isArray(value.nearby) &&
    value.nearby.every(isNearbyCandidateView) &&
    Array.isArray(value.sessions) &&
    value.sessions.every(isSessionSummaryView) &&
    Array.isArray(value.recentTurns) &&
    value.recentTurns.every(isTurnSummary) &&
    typeof value.securityBadge === "string" &&
    isStringArray(value.redactionRules) &&
    typeof value.retentionPolicySummary === "string"
  );
}

export function isUiEvent(value: unknown): value is UiEvent {
  if (!isObject(value) || typeof value.type !== "string") {
    return false;
  }
  switch (value.type) {
    case "library_updated":
      return Array.isArray(value.devices) && value.devices.every(isDeviceCardView);
    case "nearby_updated":
      return Array.isArray(value.candidates) && value.candidates.every(isNearbyCandidateView);
    case "sessions_updated":
      return Array.isArray(value.sessions) && value.sessions.every(isSessionSummaryView);
    case "kill_switch_changed":
      return isKillSwitchState(value.state);
    case "secret_plane_updated":
      return isSecretPlaneStatus(value.secretPlane);
    case "voice_state_changed":
      return typeof value.listening === "boolean" && typeof value.speaking === "boolean";
    case "pair_invite_issued":
      return typeof value.uri === "string" && typeof value.shellCommand === "string";
    case "theme_changed":
      return isThemePreset(value.theme);
    case "turn_recorded":
      return isTurnSummary(value.turn);
    case "screen_watcher_updated":
      return isScreenWatcherStatus(value.status);
    case "mcu_ports_updated":
      return Array.isArray(value.ports) && value.ports.every(isMcuPortView);
    case "fleet_dispatch_planned":
      return (
        isFiniteNumber(value.batchId) &&
        typeof value.source === "string" &&
        DECISION_SOURCE_SET.has(value.source) &&
        isStringArray(value.targetSpokes) &&
        isNullableString(value.focusSheet)
      );
    case "node_task_updated":
      return (
        typeof value.spokeId === "string" &&
        isNodeEvaristoSummary(value.summary) &&
        isNodeTaskView(value.task)
      );
    case "capabilities_updated":
      return typeof value.spokeId === "string" && isDeviceDetail(value.detail);
    case "overlays_cleared":
      return typeof value.spokeId === "string" && isNullableNumber(value.displayId);
    case "error":
      return typeof value.message === "string";
    default:
      return false;
  }
}

function isDeviceDetail(value: unknown): value is DeviceDetailView {
  if (!isObject(value)) {
    return false;
  }
  return (
    isDeviceCardView(value.card) &&
    typeof value.osSummary === "string" &&
    isNullableString(value.chipSummary) &&
    isNullableNumber(value.loadPct) &&
    isNullableNumber(value.batteryPct) &&
    Array.isArray(value.capabilities) &&
    value.capabilities.every(
      (item) => typeof item === "string" && CAPABILITY_ACTION_SET.has(item),
    ) &&
    Array.isArray(value.secretHealth) &&
    value.secretHealth.every(isSecretBindingHealthView) &&
    isNullableString(value.dualBootPair) &&
    Array.isArray(value.recentTasks) &&
    value.recentTasks.every(isNodeTaskView) &&
    typeof value.securityFooter === "string" &&
    isNullableString(value.sessionBootId) &&
    Array.isArray(value.displays) &&
    value.displays.every(isDisplayDescriptor) &&
    isPermissionPosture(value.permissions) &&
    typeof value.canCaptureScreen === "boolean" &&
    typeof value.canInjectInput === "boolean" &&
    typeof value.canRenderOverlay === "boolean" &&
    isNullableString(value.keyboardLayout)
  );
}

function prependTurn(
  turns: readonly TurnSummary[],
  next: TurnSummary,
): TurnSummary[] {
  return [next, ...turns.filter((item) => item.turnId !== next.turnId)].slice(
    0,
    MAX_RECENT_TURNS,
  );
}

export function applyUiEvent(
  state: FleetClientState,
  event: UiEvent,
  pendingClass: DeviceClass,
): FleetClientState {
  switch (event.type) {
    case "library_updated":
      return {
        ...state,
        snapshot: { ...state.snapshot, library: event.devices },
      };
    case "nearby_updated":
      return {
        ...state,
        snapshot: { ...state.snapshot, nearby: event.candidates },
      };
    case "sessions_updated":
      return {
        ...state,
        snapshot: { ...state.snapshot, sessions: event.sessions },
      };
    case "kill_switch_changed":
      return {
        ...state,
        snapshot: { ...state.snapshot, killSwitch: event.state },
      };
    case "secret_plane_updated":
      return {
        ...state,
        snapshot: { ...state.snapshot, secretPlane: event.secretPlane },
      };
    case "voice_state_changed":
      return {
        ...state,
        listening: event.listening,
        speaking: event.speaking,
      };
    case "pair_invite_issued":
      return {
        ...state,
        pairInvite: {
          uri: event.uri,
          shellCommand: event.shellCommand,
          deviceClass: pendingClass,
        },
      };
    case "theme_changed":
      return {
        ...state,
        snapshot: { ...state.snapshot, theme: event.theme },
      };
    case "turn_recorded":
      return {
        ...state,
        snapshot: {
          ...state.snapshot,
          recentTurns: prependTurn(state.snapshot.recentTurns, event.turn),
        },
      };
    case "screen_watcher_updated":
      return {
        ...state,
        snapshot: { ...state.snapshot, screenWatcher: event.status },
      };
    case "mcu_ports_updated":
      return {
        ...state,
        snapshot: { ...state.snapshot, mcuPorts: event.ports },
      };
    case "fleet_dispatch_planned":
      return state;
    case "node_task_updated":
      return {
        ...state,
        snapshot: {
          ...state.snapshot,
          library: state.snapshot.library.map((card) =>
            card.id === event.spokeId
              ? {
                  ...card,
                  evaristoActive: event.summary.busy,
                  evaristo: event.summary,
                }
              : card,
          ),
        },
      };
    case "capabilities_updated":
      return {
        ...state,
        snapshot: {
          ...state.snapshot,
          library: state.snapshot.library.map((card) => {
            if (card.id !== event.spokeId) {
              return card;
            }
            const keepCurrentSummary = isEvaristoSummaryNewer(
              card.evaristo,
              event.detail.card.evaristo,
            );
            return keepCurrentSummary
              ? {
                  ...event.detail.card,
                  evaristoActive: card.evaristoActive,
                  evaristo: card.evaristo,
                }
              : event.detail.card;
          }),
        },
      };
    case "overlays_cleared":
      return state;
    case "error":
      return state;
  }
}

function transportForPolicy(card: DeviceCardView, policy: RoutePolicy): string {
  if (!card.online) {
    return "Offline";
  }
  if (card.tier === "tier_c_microcontroller") {
    return "Bridge Serial";
  }
  if (policy.mode === "cloudflare_one_only") {
    return "Cloudflare One";
  }
  if (policy.mode === "local_only") {
    return "Local mDNS";
  }
  return policy.prefer === "local_first" ? "Local mDNS" : "Cloudflare One";
}

export function buildPreviewInvite(
  deviceClass: DeviceClass,
  nowMs: number = Date.now(),
): PairInviteState {
  const token = `tok_${nowMs.toString(36)}_${Math.random().toString(36).slice(2, 10)}`;
  const exp = nowMs + PREVIEW_INVITE_TTL_MS;
  const tier = TIER_URI_SLUG[CLASS_META[deviceClass].tier];
  const uri = `evaristo://pair?token=${token}&brain=${PREVIEW_BRAIN_MESH_ADDR}&exp=${exp}&tier=${tier}&pk=${PREVIEW_BRAIN_PUBKEY_HEX}`;
  if (deviceClass === "microcontroller") {
    return {
      uri,
      deviceClass,
      shellCommand:
        "Connect MCU via USB to Brain host (brain-mac); auto-detected in Nearby",
    };
  }
  return {
    uri,
    deviceClass,
    shellCommand: `autarky-one spoke join "${uri}"`,
  };
}

export function applyLocalCommand(
  state: FleetClientState,
  command: UiCommand,
): FleetClientState {
  switch (command.type) {
    case "set_theme":
      saveStoredTheme(command.theme, state.snapshot.fleetId);
      return {
        ...state,
        snapshot: { ...state.snapshot, theme: command.theme },
      };
    case "set_route":
      return {
        ...state,
        snapshot: {
          ...state.snapshot,
          library: state.snapshot.library.map((card) =>
            card.id === command.spokeId
              ? {
                  ...card,
                  routePolicy: command.route,
                  activeTransport: transportForPolicy(card, command.route),
                }
              : card,
          ),
        },
      };
    case "toggle_mic":
      return {
        ...state,
        listening: !state.listening,
      };
    case "trigger_kill_switch":
      return {
        ...state,
        listening: false,
        speaking: false,
        snapshot: {
          ...state.snapshot,
          killSwitch: {
            halted: true,
            epoch: state.snapshot.killSwitch.epoch + 1,
            source: "ui_button",
          },
        },
      };
    case "reset_kill_switch":
      return {
        ...state,
        snapshot: {
          ...state.snapshot,
          killSwitch: {
            halted: false,
            epoch: state.snapshot.killSwitch.epoch + 1,
            source: null,
          },
        },
      };
    case "start_pair":
      return {
        ...state,
        pairInvite: buildPreviewInvite(command.class),
      };
    case "pair_nearby": {
      const candidate = state.snapshot.nearby.find(
        (item) => item.candidateId === command.candidateId,
      );
      if (!candidate) {
        return state;
      }
      const meta = CLASS_META[candidate.class];
      const nextCard: DeviceCardView = {
        id: candidate.candidateId,
        name: command.name.trim() || candidate.suggestedName,
        ordinal: null,
        aliases: [candidate.candidateId, (command.name.trim() || candidate.suggestedName).toLowerCase()],
        class: candidate.class,
        tier: meta.tier,
        online: true,
        meshIp: candidate.endpointHint.startsWith("100.96.")
          ? candidate.endpointHint
          : null,
        localHost: candidate.bridgeSpoke
          ? `${candidate.bridgeSpoke} ${candidate.endpointHint}`
          : candidate.endpointHint,
        activeTransport: candidate.bridgeSpoke
          ? "Bridge Serial"
          : candidate.source === "cloudflare_one_team"
            ? "Cloudflare One"
            : "Local mDNS",
        routePolicy:
          meta.tier === "tier_c_microcontroller"
            ? { mode: "local_only" }
            : { mode: "automatic", prefer: "local_first" },
        latencyMs: candidate.bridgeSpoke ? 9 : 4,
        activeOrcaSessions: 0,
        evaristoActive: false,
        evaristo: {
          busy: false,
          queuedCount: 0,
          activeTask: null,
          lastCompletedTask: null,
          lastScreenVerdict: null,
        },
      };
      return {
        ...state,
        snapshot: {
          ...state.snapshot,
          nearby: state.snapshot.nearby.filter(
            (item) => item.candidateId !== command.candidateId,
          ),
          library: [...state.snapshot.library, nextCard],
        },
      };
    }
    case "broadcast_command": {
      const nextTurnId =
        state.snapshot.recentTurns.reduce(
          (max, turn) => (turn.turnId > max ? turn.turnId : max),
          0,
        ) + 1;
      return {
        ...state,
        snapshot: {
          ...state.snapshot,
          recentTurns: prependTurn(state.snapshot.recentTurns, {
            turnId: nextTurnId,
            transcript: command.text,
            outcomeLabel: "broadcast_preview",
            latencyMs: 142,
          }),
        },
      };
    }
    case "toggle_screen_watcher": {
      const effectiveEnabled =
        command.enabled && !state.snapshot.killSwitch.halted;
      return {
        ...state,
        snapshot: {
          ...state.snapshot,
          screenWatcher: {
            ...state.snapshot.screenWatcher,
            enabled: effectiveEnabled,
          },
        },
      };
    }
    case "start_desktop_task": {
      if (state.snapshot.killSwitch.halted) {
        return state;
      }
      const targetCard = state.snapshot.library.find(
        (card) => card.id === command.target.spokeId,
      );
      if (!targetCard || !targetCard.online) {
        return state;
      }
      const nowMs = Date.now();
      const nextTaskId =
        state.snapshot.library.reduce((max, card) => {
          const activeId = card.evaristo.activeTask?.taskId ?? 0;
          const lastId = card.evaristo.lastCompletedTask?.taskId ?? 0;
          return Math.max(max, activeId, lastId);
        }, 0) + 1;
      const nextTask: NodeTaskView = {
        taskId: nextTaskId,
        batchId: null,
        spokeId: command.target.spokeId,
        intent: "desktop_control",
        origin: "device_sheet",
        location:
          command.target.spokeId === "brain-mac"
            ? "local_brain"
            : "remote_mesh",
        status: "running",
        instruction: command.instruction,
        summary: `Pinned Display #${command.target.displayId} (boot ${command.target.sessionBootId.slice(0, 8)})`,
        startedAtMs: nowMs,
        updatedAtMs: nowMs,
        latencyMs: null,
        targetDisplay: command.target.displayId,
        currentStep: 1,
        pendingConsent: null,
        recentSteps: [
          {
            stepIdx: 0,
            actionSummary: `Bound target Display #${command.target.displayId}`,
            fingerprintHex: "00000001",
            verified: true,
            postFrameSha256Hex: null,
            executedAtMs: nowMs,
          },
        ],
      };
      return {
        ...state,
        snapshot: {
          ...state.snapshot,
          library: state.snapshot.library.map((card) =>
            card.id === command.target.spokeId
              ? {
                  ...card,
                  evaristoActive: true,
                  evaristo: {
                    ...card.evaristo,
                    busy: true,
                    activeTask: nextTask,
                  },
                }
              : card,
          ),
        },
      };
    }
    case "pause_node_task": {
      const nowMs = Date.now();
      return {
        ...state,
        snapshot: {
          ...state.snapshot,
          library: state.snapshot.library.map((card) => {
            const active = card.evaristo.activeTask;
            if (
              card.id !== command.spokeId ||
              !active ||
              active.taskId !== command.taskId ||
              active.status !== "running"
            ) {
              return card;
            }
            return {
              ...card,
              evaristo: {
                ...card.evaristo,
                busy: true,
                activeTask: {
                  ...active,
                  status: "paused",
                  summary: "Paused by operator",
                  updatedAtMs: nowMs,
                },
              },
            };
          }),
        },
      };
    }
    case "resume_node_task": {
      if (state.snapshot.killSwitch.halted) {
        return state;
      }
      const nowMs = Date.now();
      return {
        ...state,
        snapshot: {
          ...state.snapshot,
          library: state.snapshot.library.map((card) => {
            const active = card.evaristo.activeTask;
            if (
              card.id !== command.spokeId ||
              !active ||
              active.taskId !== command.taskId ||
              (active.status !== "paused" &&
                active.status !== "paused_by_user_takeover")
            ) {
              return card;
            }
            return {
              ...card,
              evaristoActive: true,
              evaristo: {
                ...card.evaristo,
                busy: true,
                activeTask: {
                  ...active,
                  status: "running",
                  summary: "Resumed by operator",
                  updatedAtMs: nowMs,
                },
              },
            };
          }),
        },
      };
    }
    case "steer_node_task": {
      const trimmed = command.correction.trim();
      if (trimmed.length === 0) {
        return state;
      }
      const nowMs = Date.now();
      return {
        ...state,
        snapshot: {
          ...state.snapshot,
          library: state.snapshot.library.map((card) => {
            const active = card.evaristo.activeTask;
            if (
              card.id !== command.spokeId ||
              !active ||
              active.taskId !== command.taskId
            ) {
              return card;
            }
            const nextStepIdx =
              active.recentSteps.length > 0
                ? active.recentSteps[active.recentSteps.length - 1].stepIdx + 1
                : 0;
            const nextSteps = [
              ...active.recentSteps,
              {
                stepIdx: nextStepIdx,
                actionSummary: `Operator steer: ${trimmed}`,
                fingerprintHex: "57ee0001",
                verified: true,
                postFrameSha256Hex: null,
                executedAtMs: nowMs,
              },
            ];
            return {
              ...card,
              evaristo: {
                ...card.evaristo,
                activeTask: {
                  ...active,
                  currentStep: nextStepIdx + 1,
                  summary: `Steered: ${trimmed}`,
                  updatedAtMs: nowMs,
                  recentSteps: nextSteps,
                },
              },
            };
          }),
        },
      };
    }
    case "resolve_consent": {
      const nowMs = Date.now();
      return {
        ...state,
        snapshot: {
          ...state.snapshot,
          library: state.snapshot.library.map((card) => {
            const active = card.evaristo.activeTask;
            if (
              card.id !== command.spokeId ||
              !active ||
              active.taskId !== command.taskId ||
              active.status !== "awaiting_consent" ||
              !active.pendingConsent ||
              active.pendingConsent.consentId !== command.consentId
            ) {
              return card;
            }
            if (command.decision === "approve") {
              if (
                state.snapshot.killSwitch.halted ||
                nowMs >= active.pendingConsent.expiresAtMs
              ) {
                return card;
              }
              const nextStepIdx =
                active.recentSteps.length > 0
                  ? active.recentSteps[active.recentSteps.length - 1].stepIdx + 1
                  : 0;
              return {
                ...card,
                evaristoActive: true,
                evaristo: {
                  ...card.evaristo,
                  busy: true,
                  activeTask: {
                    ...active,
                    status: "running",
                    pendingConsent: null,
                    currentStep: nextStepIdx + 1,
                    summary: "Consent approved; resuming action",
                    updatedAtMs: nowMs,
                    recentSteps: [
                      ...active.recentSteps,
                      {
                        stepIdx: nextStepIdx,
                        actionSummary: `Approved consent #${command.consentId}: ${active.pendingConsent.actionSummary}`,
                        fingerprintHex: "a9900e01",
                        verified: true,
                        postFrameSha256Hex: null,
                        executedAtMs: nowMs,
                      },
                    ],
                  },
                },
              };
            }
            const deniedTask: NodeTaskView = {
              ...active,
              status: "cancelled",
              pendingConsent: null,
              summary: `Consent #${command.consentId} denied by operator`,
              updatedAtMs: nowMs,
            };
            return {
              ...card,
              evaristoActive: false,
              evaristo: {
                ...card.evaristo,
                busy: false,
                activeTask: null,
                lastCompletedTask: deniedTask,
              },
            };
          }),
        },
      };
    }
    case "cancel_node_task": {
      const targetCard = state.snapshot.library.find(
        (card) =>
          card.id === command.spokeId &&
          card.evaristo.activeTask?.taskId === command.taskId,
      );
      if (!targetCard) {
        return state;
      }
      const nowMs = Date.now();
      return {
        ...state,
        snapshot: {
          ...state.snapshot,
          library: state.snapshot.library.map((card) => {
            const active = card.evaristo.activeTask;
            if (
              card.id !== command.spokeId ||
              !active ||
              active.taskId !== command.taskId
            ) {
              return card;
            }
            const cancelledTask: NodeTaskView = {
              ...active,
              status: "cancelled",
              pendingConsent: null,
              summary: "Cancelled by operator",
              updatedAtMs: nowMs,
            };
            return {
              ...card,
              evaristoActive: false,
              evaristo: {
                ...card.evaristo,
                busy: false,
                activeTask: null,
                lastCompletedTask: cancelledTask,
              },
            };
          }),
        },
      };
    }
    case "dispatch_node_task":
    case "clear_overlays":
    case "ping_mcu":
    case "set_mcu_pin":
      return state;
  }
}

export function createInitialClientState(): FleetClientState {
  const stored = loadStoredTheme();
  return {
    mode: "connecting",
    snapshot: {
      ...PREVIEW_SNAPSHOT,
      theme: stored ?? PREVIEW_SNAPSHOT.theme,
    },
    listening: false,
    speaking: false,
    pairInvite: null,
  };
}

export async function fetchDeviceDetail(
  mode: ConnectionMode,
  card: DeviceCardView,
  secretPlane: SecretPlaneStatus,
): Promise<DeviceDetailView> {
  if (mode === "preview") {
    return buildFallbackDetail(card, secretPlane);
  }
  try {
    const controller = new AbortController();
    const timeout = window.setTimeout(() => controller.abort(), 1600);
    const response = await fetch(`/api/devices/${encodeURIComponent(card.id)}`, {
      credentials: "same-origin",
      signal: controller.signal,
    });
    window.clearTimeout(timeout);
    if (!response.ok) {
      return buildFallbackDetail(card, secretPlane);
    }
    const payload: unknown = await response.json();
    return isDeviceDetail(payload) ? payload : buildFallbackDetail(card, secretPlane);
  } catch {
    return buildFallbackDetail(card, secretPlane);
  }
}

export interface BrainConnectionHandle {
  send: (command: UiCommand) => boolean;
  close: () => void;
}

export function connectBrainClient(callbacks: {
  onLiveSnapshot: (snapshot: UiSnapshot) => void;
  onEvent: (event: UiEvent) => void;
  onMode: (mode: ConnectionMode) => void;
}): BrainConnectionHandle {
  let closed = false;
  let hasBeenLive = false;
  let socket: WebSocket | null = null;
  let activeFetchController: AbortController | null = null;
  let reconnectTimer: number | null = null;
  let backoffMs = 500;

  const scheduleReconnect = () => {
    if (closed || reconnectTimer !== null) {
      return;
    }
    reconnectTimer = window.setTimeout(() => {
      reconnectTimer = null;
      void openSocket();
    }, backoffMs);
    backoffMs = Math.min(backoffMs * 2, 5000);
  };

  const handleFetchFailure = () => {
    if (closed) {
      return;
    }
    if (hasBeenLive) {
      scheduleReconnect();
      return;
    }
    callbacks.onMode("preview");
  };

  const openSocket = async () => {
    if (closed) {
      return;
    }
    const params = new URLSearchParams(window.location.search);
    const token = params.get("token");
    const snapshotUrl = token
      ? `/api/snapshot?token=${encodeURIComponent(token)}`
      : "/api/snapshot";

    const controller = new AbortController();
    activeFetchController = controller;
    const timeout = window.setTimeout(() => controller.abort(), 1500);
    try {
      const response = await fetch(snapshotUrl, {
        credentials: "same-origin",
        signal: controller.signal,
      });
      window.clearTimeout(timeout);
      if (activeFetchController === controller) {
        activeFetchController = null;
      }
      if (closed) {
        return;
      }

      const contentType = response.headers.get("content-type") ?? "";
      if (!response.ok || !contentType.includes("application/json")) {
        handleFetchFailure();
        return;
      }

      const payload: unknown = await response.json();
      if (closed) {
        return;
      }
      if (!isSnapshot(payload)) {
        handleFetchFailure();
        return;
      }

      hasBeenLive = true;
      callbacks.onLiveSnapshot(payload);

      const wsProto = window.location.protocol === "https:" ? "wss:" : "ws:";
      const wsUrl = token
        ? `${wsProto}//${window.location.host}/ws?token=${encodeURIComponent(token)}`
        : `${wsProto}//${window.location.host}/ws`;

      const nextSocket = new WebSocket(wsUrl);
      socket = nextSocket;
      nextSocket.onopen = () => {
        if (closed) {
          nextSocket.close();
          return;
        }
        backoffMs = 500;
        callbacks.onMode("live");
      };
      nextSocket.onmessage = (message) => {
        if (closed) {
          return;
        }
        try {
          const parsed: unknown = JSON.parse(String(message.data));
          if (isUiEvent(parsed)) {
            callbacks.onEvent(parsed);
          }
        } catch {
          return;
        }
      };
      nextSocket.onclose = () => {
        if (socket === nextSocket) {
          socket = null;
        }
        if (!closed) {
          callbacks.onMode("reconnecting");
          scheduleReconnect();
        }
      };
      nextSocket.onerror = () => {
        nextSocket.close();
      };
    } catch {
      window.clearTimeout(timeout);
      if (activeFetchController === controller) {
        activeFetchController = null;
      }
      handleFetchFailure();
    }
  };

  void openSocket();

  return {
    send: (command: UiCommand) => {
      if (!socket || socket.readyState !== WebSocket.OPEN) {
        return false;
      }
      socket.send(JSON.stringify(command));
      return true;
    },
    close: () => {
      closed = true;
      activeFetchController?.abort();
      activeFetchController = null;
      if (reconnectTimer !== null) {
        window.clearTimeout(reconnectTimer);
        reconnectTimer = null;
      }
      socket?.close();
      socket = null;
    },
  };
}
