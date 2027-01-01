import { describe, expect, test } from "bun:test";
import type { DeviceCardView } from "../generated";
import { detectMentionedNodes } from "./nodePreview";

function makeCard(
  overrides: Partial<DeviceCardView> & Pick<DeviceCardView, "id" | "name">,
): DeviceCardView {
  return {
    ordinal: null,
    aliases: [],
    class: "mac_studio_or_book",
    tier: "tier_a_compute",
    online: true,
    meshIp: null,
    localHost: `${overrides.id}.local`,
    activeTransport: "Local mDNS",
    routePolicy: { mode: "automatic", prefer: "local_first" },
    latencyMs: 2,
    activeOrcaSessions: 0,
    evaristoActive: false,
    evaristo: {
      busy: false,
      queuedCount: 0,
      activeTask: null,
      lastCompletedTask: null,
      lastScreenVerdict: null,
    },
    ...overrides,
  };
}

const FLEET: DeviceCardView[] = [
  makeCard({
    id: "node1-mac",
    name: "Studio M4",
    ordinal: 1,
    aliases: ["brain", "mac-one"],
    localHost: "node1-mac.local",
  }),
  makeCard({
    id: "node2-mac",
    name: "Hub Mac",
    ordinal: 2,
    aliases: ["hub", "laptop"],
    localHost: "node2-mac.local",
  }),
  makeCard({
    id: "node3-omarchy",
    name: "Workstation Omarchy",
    ordinal: 3,
    online: false,
    aliases: ["omarchy", "linux-box"],
    localHost: "node3-omarchy.local",
    class: "linux_omarchy",
  }),
  makeCard({
    id: "node3-win",
    name: "Workstation Win",
    ordinal: 3,
    online: true,
    aliases: ["windows", "win-box"],
    localHost: "node3-win.local",
    class: "windows_pc",
  }),
  makeCard({
    id: "rpi-lab-01",
    name: "Pi Bench",
    ordinal: 4,
    aliases: ["edge-pi", "garage.local"],
    localHost: "pi-bench.local",
    class: "raspberry_pi",
    tier: "tier_b_edge_sbc",
  }),
];

describe("detectMentionedNodes", () => {
  test("detects a single node by ordinal, id, name, hostname, and alias", () => {
    expect(detectMentionedNodes("status on node 1", FLEET).map((c) => c.id)).toEqual([
      "node1-mac",
    ]);
    expect(detectMentionedNodes("check node2-mac logs", FLEET).map((c) => c.id)).toEqual([
      "node2-mac",
    ]);
    expect(detectMentionedNodes("focus Hub Mac", FLEET).map((c) => c.id)).toEqual([
      "node2-mac",
    ]);
    expect(detectMentionedNodes("ping pi-bench.local", FLEET).map((c) => c.id)).toEqual([
      "rpi-lab-01",
    ]);
    expect(detectMentionedNodes("ping garage", FLEET).map((c) => c.id)).toEqual([
      "rpi-lab-01",
    ]);
    expect(detectMentionedNodes("inspect brain", FLEET).map((c) => c.id)).toEqual([
      "node1-mac",
    ]);
  });

  test("preserves mention order and deduplicates across 4-node compound commands", () => {
    const command =
      "node 1 check tests, node 2 inspect logs, node 3 triage screen, node 4 status";
    expect(detectMentionedNodes(command, FLEET).map((c) => c.id)).toEqual([
      "node1-mac",
      "node2-mac",
      "node3-win",
      "rpi-lab-01",
    ]);

    const reversed = "check #4 then node 1 and #4 again plus node2";
    expect(detectMentionedNodes(reversed, FLEET).map((c) => c.id)).toEqual([
      "rpi-lab-01",
      "node1-mac",
      "node2-mac",
    ]);
  });

  test("matches Spanish ordinals, No. N, #N, and compact nodeN forms", () => {
    expect(
      detectMentionedNodes("revisa nodo dos y No. 1", FLEET).map((c) => c.id),
    ).toEqual(["node2-mac", "node1-mac"]);
    expect(detectMentionedNodes("triage #4", FLEET).map((c) => c.id)).toEqual([
      "rpi-lab-01",
    ]);
    expect(detectMentionedNodes("run tests on node4", FLEET).map((c) => c.id)).toEqual([
      "rpi-lab-01",
    ]);
  });

  test("prefers online dual-boot node on ordinal and alias ties", () => {
    expect(detectMentionedNodes("node 3 status", FLEET).map((c) => c.id)).toEqual([
      "node3-win",
    ]);
    expect(detectMentionedNodes("omarchy status", FLEET).map((c) => c.id)).toEqual([
      "node3-win",
    ]);
    expect(detectMentionedNodes("node3-omarchy status", FLEET).map((c) => c.id)).toEqual([
      "node3-omarchy",
    ]);
  });

  test("enforces word boundaries and ignores empty input", () => {
    expect(detectMentionedNodes("", FLEET)).toEqual([]);
    expect(detectMentionedNodes("   ", FLEET)).toEqual([]);
    expect(detectMentionedNodes("brainstorm ideas on the hubbub", FLEET)).toEqual([]);
    expect(detectMentionedNodes("check node1-mac", [])).toEqual([]);
  });
});
