# Standalone container editing implementation plan

**Goal** — Edit Docker containers outside stacks and improve Inspector details.

**Architecture** — The shell uses the existing Docker command channel and watched store responses. The Docker backend re-inspects before applying changes. FakeBackend simulates the same operations.

**Tech stack** — Rust, Tokio, Bollard and Iced.

**Spec** — [Editing standalone containers](../specs/2026-12-20-container-edit-design.md)

## Global constraints

Keep secrets out of resource snapshots and output. Use fixtures and local stand-ins for writes.

## Review focus

- Stack labels without a parent still block editing.
- An external rename invalidates an open form.
- Preserve argument boundaries and environment whitespace.
- Stopped containers stay stopped.
- Start failure restores the original container.

## Tasks

### Task 1 — Inspector in crates/docker/src/mapping.rs and crates/ui/src/inspector.rs
   - [x] Test address, mount, health and exit formatting on sparse and complete snapshots.
   - [x] Map missing fields and render optional detail rows. Run focused inspector tests.
### Task 2 — Contracts in crates/core/src/{command,event,store,fake}.rs
   - [x] Test managed and stale targets, watched responses and fake edits.
   - [x] Add ReadContainerConfig and EditContainer commands using RunSpec, with validation and redacted debug output. Run core tests.
### Task 3 — Docker execution in crates/docker/src/{lib,container_edit}.rs
   - [x] Test inspect conversion, preservation, stopped state and rollback using fixtures and a local stand-in.
   - [x] Apply name and restart changes directly. For recreation stage a replacement from fresh inspect data, switch names and restore on failure. Run Docker tests.
### Task 4 — UI in crates/ui/src/{shell,menu,image_actions}.rs
   - [x] Test prefill, command and environment round trips, confirmation and stale target rejection.
   - [x] Wire Edit to the inspector and menu, reuse the Run form, confirm against host and name. Update UI docs and handoff.
   - [x] Run cargo fmt --all --check, cargo clippy --workspace --all-targets --locked -- -D warnings, cargo test --workspace --locked and cargo build -p app --locked.
