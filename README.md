# autarky-one

Open-source (Apache-2.0) Rust control plane uniting fleet orchestration (`autarky-central`), Evaristo local voice and `/v1/decisions` routing, privacy-gated `Clef-Flash 9B` screen triage, USB serial MCU bridges, and a 1Password core secret plane over Cloudflare One Mesh (`100.96.0.0/12`).

## Workspace

- `crates/core`: Pure domain model, secrecy boundary, fleet manifest parser, decision gating, clause splitting, screen triage contracts, and `ts-rs` UI contracts.
- `crates/runtime`: Side-effect facades (`secrets`, `mesh`, `decisions`, `screen`, `desktop`, `vision_agent`, `computer_use`, `voice`, `orca`, `mcu`) gated by `brain-full`, `spoke`, and `edge` Cargo features.
- `crates/node`: `autarky-one` CLI binary (`brain`, `fleet list`, `spoke`, `mcu`, `pair`, `secrets bootstrap`, `secrets status`, `doctor`).
- `apps/autarky-central`: React, Vite, and strict TypeScript fleet viewer consuming generated bindings from `src/generated/`. The viewer has no sample data. To develop it against a running Brain, start Vite with the link the Brain prints: `AUTARKY_BRAIN_URL="<link>" bun run dev`.

## Phase 5 capabilities

- **Runtime hardening (`v0.5.1`).** `DesktopTaskRegistry` holds active task state under one mutex so concurrent WebSocket requests serialize. Restored checkpoint controls linearize through the same registry. `ExclusiveSwap` handles bidirectional residency swaps between `Qwen3-VL-8B` and `Clef-Flash 9B` and guards VLM eviction. Live macOS display reconfiguration bumps `display_config_generation`, debounces a capability reprobe, and pushes `CapabilitiesUpdated` to clients.
- **Native Windows desktop backend (`v0.6`).** `crates/runtime/src/desktop/windows.rs` captures screens via GDI `BitBlt`, injects input via `SendInput` with `dwExtraInfo` tagging, `KEYEVENTF_UNICODE` text typing, negative-origin virtual desktop coordinate normalization, and UIPI elevation checks. It classifies native Win32 editable controls, carets, and Windows terminals as editable, renders overlays with `WS_EX_LAYERED` and `WDA_EXCLUDEFROMCAPTURE` (excluded from window enumeration), monitors physical input and global kill-switch hotkeys via lock-free `WH_MOUSE_LL` and `WH_KEYBOARD_LL` hooks in `WindowsTakeoverMonitor`, and probes RAM and VRAM via `GlobalMemoryStatusEx` and bounded `nvidia-smi`.
- **Native Linux Omarchy desktop backend (`v0.6`).** `crates/runtime/src/desktop/linux.rs` discovers displays, windows, and focus via `hyprctl` (plus `xdotool getactivewindow getwindowclassname` on X11), classifies known terminals and auth prompters, captures frames via `grim`, injects input via `ydotool`, `wtype` (text chunks), or `xdotool` with bounded subprocess execution, and probes discrete VRAM via `/sys/class/drm` `mem_info_vram_total` with a bounded `nvidia-smi` fallback.
- **Verification scope.** macOS is live-verified on Apple Silicon with `ScreenCaptureKit`, `CGEvent`, excluded `NSPanel` overlays, `Qwen3-VL-8B`, and `Clef-Flash 9B`. The Windows and Linux Omarchy backends are unit-tested in `crates/runtime/tests/cross_os_desktop.rs` and checked offline against `windows-sys 0.61.2` and stubbed behavioral tests. Web/DOM editability via Win32 UIA or Linux AT-SPI2, Linux native overlays and takeover monitoring, and live hardware verification on Windows Node 3 and Linux Omarchy remain pending.

## Phase 4 Capabilities

- **Local computer-use loop (`v0.5`)**: Brain drives `ComputerUseLoop` over a location-transparent `DesktopExecutor` (`LocalDesktopExecutor` for the local Brain host, `MeshDesktopExecutor` for paired remote spokes). All VLM actions operate in normalized `[0, 1000]` coordinates with static KV-prefix caching, single-tool-call enforcement, focus/text verification, blind-replay detection, and per-task atomic checkpoints (`checkpoints/task-<id>.json`).
- **Explicit targeting and safety**: Desktop tasks require an explicit `(spokeId, displayId, sessionBootId)` target validated against live `MeshCapabilities`. Offline spokes, unknown displays, stale `sessionBootId` values, and unpinned voice desktop requests fail explicitly without silent failover. Visible OS auth sheets block the entire frame; third-party blocked windows are masked with opaque black boxes in RAM before leaving the host.
- **Consent, takeover, and disconnect release**: Sensitive actions pause in `awaiting_consent` with a `120s` TTL and re-verify frame freshness, `KillSwitchLatch`, and `sessionBootId` on approval. Physical user input triggers `PausedByUserTakeover` and releases held inputs in LIFO order. `TaskCancel`, `HaltImmediate`, the global `Cmd+Opt+Ctrl+Escape` hotkey, and WebSocket disconnects release all held inputs synchronously.
- **Voice live steering**: Active desktop tasks route streaming partial transcripts and final utterances through `classify_live_steering` so halt phrases trip the kill switch, pause words suspend execution, and corrections steer the running loop.
- **New `brain` CLI flags**: `--vlm-model <PATH>`, `--vlm-mmproj <PATH>`, `--vlm-endpoint <URL>`, `--vlm-residency <auto|co-resident|exclusive-swap>`, and endpoint auth flags `--{vlm,decisions,clef}-api-key-env <ENV>` or `--{vlm,decisions,clef}-api-key-ref <OP_REF>`.
- **macOS permissions and OS backend status**: Interactive macOS GUI daemons run `NSApplication` (`.accessory`) on OS thread 0 and Tokio on a dedicated worker thread; CLI subcommands and headless/SSH sessions stay on standard Tokio. macOS uses live `ScreenCaptureKit` (`SCScreenshotManager`, macOS 14.0+), `CGEvent` / `CGEventTap` (Screen Recording, Accessibility, and Input Monitoring permissions), and excluded `NSPanel` overlays. Phase 5 adds native Windows and Linux Omarchy backends pending live hardware verification.

## Phase 3 Capabilities

- **Multi-node directed commands**: Single utterances address `node 1` through `node 4`, hostnames, aliases, and dynamically paired spokes (`autarky-one` persists assigned ordinals across restarts). Compound commands split into separate per-node tasks and dispatch in wall-clock parallel across local and remote workers.
- **Interactive Skydive `DeviceSheet`**: Addressing one or more nodes emits `fleet_dispatch_planned`, opening or focusing `DeviceSheet` immediately with live `Active Batch Targets` switching, an inline **Node Evaristo** quick prompt, structured quick-task buttons, single-node task cancellation, per-node screen triage verdicts, and recent task history.
- **Parallel remote mesh execution and privacy-gated screen triage**: Remote spokes split their authenticated Ed25519 WebSocket session into concurrent reader and writer paths so heartbeats, halt frames, and parallel tasks never block each other. Remote screen triage gates active windows against password managers, wallets, and private browsing on the source spoke before any `960x540` JPEG leaves the host; allowed frames are re-validated at Brain and triaged by Brain's single lazy `Clef-Flash 9B` client.
- **Multi-fleet isolation**: Pass `--fleet <id>` to run simultaneous independent Brain instances with isolated state directories (`~/.local/state/autarky-one/fleets/<id>`), kernel `flock` locks, ephemeral free UI and mesh ports, and fleet-and-port-scoped session cookies (`autarky_session_<fleet>_<port>`). Run `autarky-one fleet list` to inspect live fleets and `autarky-one pair --fleet <id>` to mint fleet-scoped pairing invites that `spoke join` auto-enrolls. Pass `--decisions-endpoint <URL>` to point Brain at a shared Qwen3 endpoint.

## Phase 2 Capabilities

- **Clef-Flash 9B screen triage**: Brain lazily spawns `llama-server` with multimodal `Clef-Flash` weights (`--clef-model` / `--clef-mmproj` or `AUTARKY_CLEF_MODEL` / `AUTARKY_CLEF_MMPROJ`) or connects to `--clef-endpoint`. Pass `--screen-watcher` at startup or toggle the watcher inside `autarky-central` Sessions. Active windows matching password managers, wallets, or private browsing are blocked before capture.
- **USB serial MCU bridges**: `autarky-one mcu scan`, `autarky-one mcu ping <PORT>`, and `autarky-one mcu set-pin <PORT> <PIN> <high|low>` work across `edge`, `spoke`, and `brain-full` profiles. Brain discovers local USB serial ports, enforces `KillSwitchLatch` and discovered-port validation, and surfaces `Ping` and GPIO pin controls in `autarky-central` Nearby.
- **Mesh liveness**: The mesh server closes silent peer connections after its idle timeout (default `30s`) and broadcasts offline transitions to `autarky-central`.
- **Pairing**: Pairing invites emit `autarky-one spoke join "<uri>"` without a hardcoded `--spoke-id` so each machine derives its own ID.

## Build and Verification

Build the embedded frontend assets before compiling or testing `autarky-one`.

```sh
cd apps/autarky-central && bun install --frozen-lockfile && bun test && bunx tsc --noEmit && bun run build
cd ../..
cargo test --workspace
cargo test -p autarky-core export_bindings
cargo clippy --workspace --lib --bins -- -D warnings
cargo clippy --workspace --lib --bins --no-default-features --features edge -- -D warnings
cargo clippy --workspace --lib --bins --no-default-features --features spoke -- -D warnings
cargo clippy --workspace --all-targets -- -D warnings
```
