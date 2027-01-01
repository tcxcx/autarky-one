# autarky-one

Open-source (Apache-2.0) Rust control plane uniting fleet orchestration (`autarky-central`), Evaristo local voice and `/v1/decisions` routing, privacy-gated `Clef-Flash 9B` screen triage, USB serial MCU bridges, and a 1Password core secret plane over Cloudflare One Mesh (`100.96.0.0/12`).

## Workspace

- `crates/core`: Pure domain model, secrecy boundary, fleet manifest parser, decision gating, clause splitting, screen triage contracts, and `ts-rs` UI contracts.
- `crates/runtime`: Side-effect facades (`secrets`, `mesh`, `decisions`, `screen`, `voice`, `orca`, `mcu`) gated by `brain-full`, `spoke`, and `edge` Cargo features.
- `crates/node`: `autarky-one` CLI binary (`brain`, `spoke`, `mcu`, `pair`, `secrets bootstrap`, `secrets status`, `doctor`).
- `apps/autarky-central`: React, Vite, and strict TypeScript fleet viewer consuming generated bindings from `src/generated/`.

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
