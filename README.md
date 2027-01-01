# autarky-one

Open-source (Apache-2.0) Rust control plane uniting fleet orchestration (`autarky-central`), Evaristo local voice and `/v1/decisions` routing, privacy-gated `Clef-Flash 9B` screen triage, USB serial MCU bridges, and a 1Password core secret plane over Cloudflare One Mesh (`100.96.0.0/12`).

## Workspace

- `crates/core`: Pure domain model, secrecy boundary, fleet manifest parser, decision gating, clause splitting, screen triage contracts, and `ts-rs` UI contracts.
- `crates/runtime`: Side-effect facades (`secrets`, `mesh`, `decisions`, `screen`, `voice`, `orca`, `mcu`) gated by `brain-full`, `spoke`, and `edge` Cargo features.
- `crates/node`: `autarky-one` CLI binary (`brain`, `fleet list`, `spoke`, `mcu`, `pair`, `secrets bootstrap`, `secrets status`, `doctor`).
- `apps/autarky-central`: React, Vite, and strict TypeScript fleet viewer consuming generated bindings from `src/generated/`.

## Phase 3 Capabilities

- **Multi-node directed commands**: Single utterances address `node 1` through `node 4`, hostnames, aliases, and dynamically paired spokes (`autarky-one` persists assigned ordinals across restarts). Compound commands split into separate per-node tasks and dispatch in wall-clock parallel across local and remote workers.
- **Interactive Skydive `DeviceSheet`**: Addressing one or more nodes emits `fleet_dispatch_planned`, opening or focusing `DeviceSheet` immediately with live `Active Batch Targets` switching, an inline **Node Evaristo** quick prompt, structured quick-task buttons, single-node task cancellation, per-node screen triage verdicts, and recent task history.
- **Parallel remote mesh execution and privacy-gated screen triage**: Remote spokes split their authenticated Ed25519 WebSocket session into concurrent reader and writer paths so heartbeats, halt frames, and parallel tasks never block each other. Remote screen triage gates active windows against password managers, wallets, and private browsing on the source spoke before any `960x540` JPEG leaves the host; allowed frames are re-validated at Brain and triaged by Brain's single lazy `Clef-Flash 9B` client.
- **Multi-fleet isolation**: Pass `--fleet <id>` to run simultaneous independent Brain instances with isolated state directories (`~/.local/state/autarky-one/fleets/<id>`), kernel `flock` locks, ephemeral free UI and mesh ports, and fleet-and-port-scoped session cookies (`autarky_session_<fleet>_<port>`). Run `autarky-one fleet list` to inspect live fleets and `autarky-one pair --fleet <id>` to mint fleet-scoped pairing invites that `spoke join` auto-enrolls. Pass `--decisions-endpoint <URL>` to point Brain at a shared Qwen3 endpoint.

## Phase 2 Capabilities

- **Clef-Flash 9B screen triage**: Brain lazily spawns `llama-server` with multimodal `Clef-Flash` weights (`--clef-model` / `--clef-mmproj` or `AUTARKY_CLEF_MODEL` / `AUTARKY_CLEF_MMPROJ`) or connects to `--clef-endpoint`. Pass `--screen-watcher` at startup or toggle the watcher inside `autarky-central` Sessions. Active windows matching password managers, wallets, or private browsing are blocked before capture.
- **USB serial MCU bridges**: `autarky-one mcu scan`, `autarky-one mcu ping <PORT>`, and `autarky-one mcu set-pin <PORT> <PIN> <high|low>` work across `edge`, `spoke`, and `brain-full` profiles. Brain discovers local USB serial ports, enforces `KillSwitchLatch` and discovered-port validation, and surfaces `Ping` and `GPIO 13` controls in `autarky-central` Nearby.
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
