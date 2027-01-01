# autarky-one

Open-source (Apache-2.0) Rust control plane uniting fleet orchestration (`autarky-central`), Evaristo local voice and `/v1/decisions` routing, and a 1Password core secret plane over Cloudflare One Mesh (`100.96.0.0/12`).

## Workspace

- `crates/core`: Pure domain model, secrecy boundary, fleet manifest parser, decision gating, clause splitting, and `ts-rs` UI contracts.
- `crates/runtime`: Side-effect facades (`secrets`, `mesh`, `decisions`, `voice`, `orca`, `mcu`) gated by `brain-full`, `spoke`, and `edge` Cargo features.
- `crates/node`: `autarky-one` CLI binary (`brain`, `spoke`, `pair`, `secrets bootstrap`, `secrets status`, `doctor`).
- `apps/autarky-central`: React, Vite, and strict TypeScript fleet viewer consuming generated bindings from `src/generated/`.

## Build and Verification

Build the embedded frontend assets before compiling or testing `autarky-one`.

```sh
cd apps/autarky-central && bun install && bunx tsc --noEmit && bun run build
cd ../..
cargo test --workspace
cargo test -p autarky-core export_bindings
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets --no-default-features --features edge -- -D warnings
cargo clippy --workspace --all-targets --no-default-features --features spoke -- -D warnings
```
