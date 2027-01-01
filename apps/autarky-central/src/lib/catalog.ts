import type {
  CapabilityAction,
  DeviceClass,
  DeviceTier,
  DiscoverySource,
  FleetIntent,
  HaltSource,
  NodeTaskStatus,
  PermissionState,
  RoutePolicy,
  ScreenAction,
  SessionStatus,
  TaskExecutionLocation,
  ThemePreset,
} from "../generated";

export const THEME_ORDER: readonly ThemePreset[] = [
  "tokyo_night",
  "catppuccin",
  "everforest",
  "gruvbox",
  "matte_black",
  "light",
];

export const THEME_META: Record<
  ThemePreset,
  { label: string; description: string; swatches: readonly [string, string, string] }
> = {
  tokyo_night: {
    label: "Tokyo Night",
    description: "Default cool indigo dark",
    swatches: ["#1a1b26", "#24283b", "#7aa2f7"],
  },
  catppuccin: {
    label: "Catppuccin",
    description: "Soft Mocha slate",
    swatches: ["#1e1e2e", "#313244", "#89b4fa"],
  },
  everforest: {
    label: "Everforest",
    description: "Warm mossy forest dark",
    swatches: ["#2d353b", "#3c484e", "#a7c080"],
  },
  gruvbox: {
    label: "Gruvbox",
    description: "Retro amber charcoal",
    swatches: ["#282828", "#3c3836", "#fe8019"],
  },
  matte_black: {
    label: "Matte Black",
    description: "High-contrast monochrome",
    swatches: ["#0c0c0d", "#1c1c1f", "#e8e8ec"],
  },
  light: {
    label: "Light",
    description: "Tactile daylight surface",
    swatches: ["#f2f2f5", "#ffffff", "#1d64e8"],
  },
};

export const TIER_ORDER: readonly DeviceTier[] = [
  "tier_a_compute",
  "tier_b_edge_sbc",
  "tier_c_microcontroller",
];

export const TIER_META: Record<DeviceTier, { label: string; shortLabel: string }> = {
  tier_a_compute: { label: "Workstations", shortLabel: "Tier A" },
  tier_b_edge_sbc: { label: "Edge SBCs", shortLabel: "Tier B" },
  tier_c_microcontroller: { label: "Microcontrollers", shortLabel: "Tier C" },
};

export const CLASS_META: Record<
  DeviceClass,
  {
    label: string;
    shortLabel: string;
    tier: DeviceTier;
    subtitle: string;
    onboardingSteps: readonly string[];
  }
> = {
  mac_studio_or_book: {
    label: "Mac (Studio / Book)",
    shortLabel: "Mac",
    tier: "tier_a_compute",
    subtitle: "macOS Apple Silicon compute spoke",
    onboardingSteps: [
      'Run autarky-one spoke join "<uri>" on the target Mac.',
      "Confirm Cloudflare One WARP is enrolled on 100.96.0.0/12.",
      "Start autarky-one spoke connect and approve Screen Recording and Accessibility permissions.",
    ],
  },
  linux_omarchy: {
    label: "Linux / Omarchy",
    shortLabel: "Omarchy",
    tier: "tier_a_compute",
    subtitle: "Hyprland / Wayland compute spoke",
    onboardingSteps: [
      'Run autarky-one spoke join "<uri>" inside an Omarchy terminal.',
      "Verify Cloudflare One WARP mesh IP is reachable on 100.96.0.0/12.",
      "Start autarky-one spoke connect to sync sessions and telemetry with Brain.",
    ],
  },
  windows_pc: {
    label: "Windows PC",
    shortLabel: "Windows",
    tier: "tier_a_compute",
    subtitle: "Windows DXGI + UIA compute spoke",
    onboardingSteps: [
      'Run autarky-one spoke join "<uri>" in a Windows terminal.',
      "Confirm Cloudflare One WARP is active on 100.96.0.0/12.",
      "Start autarky-one spoke connect; optional RTX Clef-Flash 9B endpoint pairs automatically.",
    ],
  },
  raspberry_pi: {
    label: "Raspberry Pi",
    shortLabel: "Pi SBC",
    tier: "tier_b_edge_sbc",
    subtitle: "Static ARM64 edge spoke (<20 MB RAM)",
    onboardingSteps: [
      'Run autarky-one spoke join "<uri>" on the Pi over SSH.',
      "Confirm Cloudflare One WARP is active on 100.96.0.0/12.",
      "Start autarky-one spoke connect to expose edge status and USB serial bridges.",
    ],
  },
  microcontroller: {
    label: "Arduino / ESP32",
    shortLabel: "MCU",
    tier: "tier_c_microcontroller",
    subtitle: "Zero-network USB Serial / BLE bridged board",
    onboardingSteps: [
      "Plug the board into any paired Mac, Windows, Omarchy, or Raspberry Pi spoke via USB.",
      "Run autarky-one mcu scan on the host spoke or wait for USB auto-detection in Nearby.",
      "Use Ping and GPIO 13 controls in Nearby once the serial port appears.",
    ],
  },
  server: {
    label: "Server",
    shortLabel: "Server",
    tier: "tier_a_compute",
    subtitle: "Headless Linux / bare Git hub",
    onboardingSteps: [
      'Run autarky-one spoke join "<uri>" as the dedicated service user.',
      "Confirm Cloudflare One WARP mesh-only bind on 100.96.0.0/12.",
      "Start autarky-one spoke connect to stream health telemetry and service logs.",
    ],
  },
};

export const DISCOVERY_ORDER: readonly DiscoverySource[] = [
  "cloudflare_one_team",
  "lan_mdns",
  "usb_serial",
  "ble_beacon",
];

export const DISCOVERY_META: Record<
  DiscoverySource,
  { label: string; badge: string; detail: string }
> = {
  cloudflare_one_team: {
    label: "Cloudflare One Team",
    badge: "Zero Trust",
    detail: "Enrolled devices on your Cloudflare One Zero Trust mesh (100.96.0.0/12) not yet paired to this Brain.",
  },
  lan_mdns: {
    label: "LAN mDNS",
    badge: "_autarky._tcp",
    detail: "Local WiFi / Ethernet nodes broadcasting on .local for low-latency pairing.",
  },
  usb_serial: {
    label: "USB Serial",
    badge: "Bridge USB",
    detail: "Microcontrollers plugged into a paired compute or Raspberry Pi bridge spoke.",
  },
  ble_beacon: {
    label: "BLE Beacon",
    badge: "Bridge BLE",
    detail: "Nearby low-energy boards advertising autarky-mcu telemetry.",
  },
};

export const CAPABILITY_META: Record<
  CapabilityAction,
  { label: string; description: string; group: "compute" | "edge" | "mcu" }
> = {
  screen_share: {
    label: "Screen Triage",
    description: "Privacy-gated Clef-Flash 9B screen check on Brain",
    group: "compute",
  },
  ssh_terminal: {
    label: "SSH Terminal",
    description: "Mutual Ed25519 shell over 100.96.0.x",
    group: "compute",
  },
  orca_sessions: {
    label: "Orca Sessions",
    description: "Inspect chats, terminals, and active git worktrees",
    group: "compute",
  },
  deskflow_input: {
    label: "Deskflow Input",
    description: "Route keyboard and pointer over local TLS 1.3 link",
    group: "compute",
  },
  autarky_git_sync: {
    label: "Autarky Git Sync",
    description: "Check scheduled bare-hub sync status and drift",
    group: "compute",
  },
  gpio_sensors: {
    label: "GPIO & Sensors",
    description: "Read I2C/SPI telemetry and toggle allowlisted pins",
    group: "edge",
  },
  services_logs: {
    label: "Services & Logs",
    description: "Tail systemd units and spoke daemon health",
    group: "edge",
  },
  ota_deploy: {
    label: "OTA Deploy",
    description: "Push signed static ARM binary updates over Mesh",
    group: "edge",
  },
  serial_monitor: {
    label: "Serial Monitor",
    description: "Stream framed CBOR/JSON output from bridge spoke",
    group: "mcu",
  },
  pin_controls: {
    label: "Pin Controls",
    description: "Trigger safe PWM/digital actuators via allowlist",
    group: "mcu",
  },
  flash_firmware: {
    label: "Flash Firmware",
    description: "Upload signed autarky-mcu sketch from bridge spoke",
    group: "mcu",
  },
  telemetry_stream: {
    label: "Telemetry Stream",
    description: "Live voltage, temperature, and sample rate metrics",
    group: "mcu",
  },
};

export const SESSION_STATUS_META: Record<
  SessionStatus,
  { label: string; tone: "ok" | "muted" | "warn" | "bad" }
> = {
  running: { label: "Running", tone: "ok" },
  idle: { label: "Idle", tone: "muted" },
  needs_attention: { label: "Attention", tone: "warn" },
  blocked: { label: "Blocked", tone: "bad" },
};

export const SCREEN_ACTION_META: Record<
  ScreenAction,
  { label: string; tone: "ok" | "muted" | "warn" | "bad" }
> = {
  no_action: { label: "No Action", tone: "ok" },
  notify_warning: { label: "Warning", tone: "warn" },
  notify_error: { label: "Error", tone: "bad" },
  prompt_user: { label: "Prompt User", tone: "warn" },
  alert_halted: { label: "Alert Halted", tone: "bad" },
};

export const INTENT_META: Record<
  FleetIntent,
  { label: string; shortLabel: string; tone: "ok" | "muted" | "warn" | "bad" | "info" | "accent" }
> = {
  check_tests: { label: "Check Tests", shortLabel: "Tests", tone: "info" },
  inspect_logs: { label: "Inspect Logs", shortLabel: "Logs", tone: "accent" },
  focus_node: { label: "Focus Node", shortLabel: "Focus", tone: "accent" },
  sync_git: { label: "Sync Git", shortLabel: "Git", tone: "info" },
  status_summary: { label: "Status", shortLabel: "Status", tone: "ok" },
  halt_automation: { label: "Halt", shortLabel: "Halt", tone: "bad" },
  screen_triage: { label: "Screen Triage", shortLabel: "Triage", tone: "warn" },
  desktop_control: { label: "Desktop Control", shortLabel: "Desktop", tone: "accent" },
};

export const TASK_STATUS_META: Record<
  NodeTaskStatus,
  { label: string; tone: "ok" | "muted" | "warn" | "bad" | "info" | "accent" }
> = {
  queued: { label: "Queued", tone: "info" },
  running: { label: "Running", tone: "accent" },
  paused: { label: "Paused", tone: "warn" },
  paused_by_user_takeover: { label: "Takeover Paused", tone: "warn" },
  awaiting_consent: { label: "Awaiting Consent", tone: "warn" },
  succeeded: { label: "Succeeded", tone: "ok" },
  failed: { label: "Failed", tone: "bad" },
  cancelled: { label: "Cancelled", tone: "muted" },
  halted: { label: "Halted", tone: "bad" },
};

export const TASK_LOCATION_LABELS: Record<TaskExecutionLocation, string> = {
  local_brain: "Local Brain",
  remote_mesh: "Remote Mesh",
};

export const QUICK_NODE_TASKS: readonly { intent: FleetIntent; label: string }[] = [
  { intent: "check_tests", label: "Check Tests" },
  { intent: "inspect_logs", label: "Inspect Logs" },
  { intent: "status_summary", label: "Status" },
  { intent: "screen_triage", label: "Screen Triage" },
];

export const HALT_SOURCE_LABELS: Record<HaltSource, string> = {
  local_hotkey: "Hardware hotkey",
  ui_button: "Viewer kill-switch",
  voice_command: "Evaristo voice halt",
  brain_broadcast: "Brain broadcast",
  panic_guard: "Safety panic guard",
};

export const ROUTE_OPTIONS: readonly {
  id: string;
  label: string;
  description: string;
  policy: RoutePolicy;
}[] = [
  {
    id: "auto_local",
    label: "Automatic: Local first",
    description: "Prefer <1ms .local mDNS on LAN, fail over to 100.96.0.x.",
    policy: { mode: "automatic", prefer: "local_first" },
  },
  {
    id: "auto_cf",
    label: "Automatic: Cloudflare One first",
    description: "Prefer Zero Trust 100.96.0.x, fall back to .local if needed.",
    policy: { mode: "automatic", prefer: "cloudflare_one_first" },
  },
  {
    id: "cf_only",
    label: "Cloudflare One only",
    description: "Pin strictly to encrypted WARP Mesh 100.96.0.0/12.",
    policy: { mode: "cloudflare_one_only" },
  },
  {
    id: "local_only",
    label: "Local only",
    description: "Stay strictly on LAN mDNS or host serial bridge path.",
    policy: { mode: "local_only" },
  },
];

export function routePolicyKey(policy: RoutePolicy): string {
  if (policy.mode === "automatic") {
    return policy.prefer === "local_first" ? "auto_local" : "auto_cf";
  }
  return policy.mode === "cloudflare_one_only" ? "cf_only" : "local_only";
}

export function routePolicyShortLabel(policy: RoutePolicy): string {
  if (policy.mode === "automatic") {
    return policy.prefer === "local_first" ? "Auto: Local" : "Auto: CF One";
  }
  return policy.mode === "cloudflare_one_only" ? "CF One only" : "Local only";
}

export function transportTone(transport: string, online: boolean): "ok" | "info" | "warn" | "muted" {
  if (!online) {
    return "muted";
  }
  const normalized = transport.toLowerCase();
  if (normalized.includes("cloudflare")) {
    return "info";
  }
  if (normalized.includes("serial") || normalized.includes("bridge") || normalized.includes("ble")) {
    return "warn";
  }
  return "ok";
}

export const PERMISSION_STATE_META: Record<
  PermissionState,
  { label: string; tone: "ok" | "bad" | "warn" | "muted" }
> = {
  granted: { label: "Granted", tone: "ok" },
  denied: { label: "Denied", tone: "bad" },
  not_applicable: { label: "N/A", tone: "muted" },
  unknown: { label: "Unknown", tone: "warn" },
};

export const DEFAULT_CAPABILITIES_BY_TIER: Record<DeviceTier, readonly CapabilityAction[]> = {
  tier_a_compute: [
    "screen_share",
    "ssh_terminal",
    "orca_sessions",
    "deskflow_input",
    "autarky_git_sync",
  ],
  tier_b_edge_sbc: ["ssh_terminal", "gpio_sensors", "services_logs", "ota_deploy"],
  tier_c_microcontroller: [
    "serial_monitor",
    "pin_controls",
    "flash_firmware",
    "telemetry_stream",
  ],
};

export const ONBOARDING_CLASSES: readonly DeviceClass[] = [
  "mac_studio_or_book",
  "linux_omarchy",
  "windows_pc",
  "raspberry_pi",
  "microcontroller",
];

export const CAPABILITY_SUPPORT: Record<
  CapabilityAction,
  "sessions" | "screen_triage" | "phase_2"
> = {
  screen_share: "screen_triage",
  ssh_terminal: "phase_2",
  orca_sessions: "sessions",
  deskflow_input: "phase_2",
  autarky_git_sync: "phase_2",
  gpio_sensors: "phase_2",
  services_logs: "phase_2",
  ota_deploy: "phase_2",
  serial_monitor: "phase_2",
  pin_controls: "phase_2",
  flash_firmware: "phase_2",
  telemetry_stream: "phase_2",
};

export const TIER_URI_SLUG: Record<DeviceTier, "tier-a" | "tier-b" | "tier-c"> = {
  tier_a_compute: "tier-a",
  tier_b_edge_sbc: "tier-b",
  tier_c_microcontroller: "tier-c",
};
