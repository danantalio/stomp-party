# Technical Debt

## Debt Ledger
| Item | Location | Type | Risk | Effort | Priority | Status |
|---|---|---|---|---|---|---|
| Round-expiry high-score event is emitted before same-frame hits are processed; event can contain a score lower than the resulting HUD score | `app/crates/arcade_core/src/target_smash.rs` (`MiniGame::update`) | Behavior quirk | Stale event payload at round boundary | S | P1 | Characterized; fix deferred for separate behavior decision |
| `TargetSmashGame::update` mixes frame phases, target motion, hit resolution, effects, and canvas assembly | `app/crates/arcade_core/src/target_smash.rs` | Function concentration | High cognitive load for gameplay changes | M | P1 | Phase 3 refactored: round phase, playing/round-over phase, effect lifetime, and canvas assembly extracted; no behavior changes |
| `FloorRipplesGame::update` mixes cooldown/input handling, fluid/koi physics, ripple effects, and canvas assembly | `app/crates/arcade_core/src/floor_ripples.rs` | Function concentration | High cognitive load for gameplay changes | M | P1 | Phase 3 refactored: cooldown, orb, koi, ripple, and canvas assembly responsibilities extracted; no behavior changes |
| Test edge coverage is incomplete for reset/aspect transitions and malformed or non-finite gameplay inputs | `app/crates/arcade_core/tests/contract.rs` | Test gap | Untested state transitions or invalid input behavior | M | P1/P2 | Backlog; expand only after input contracts are defined |
| Scoped formatting should become an objective CI gate after the unrelated whole-workspace formatting debt is resolved | Rust source in `app/crates/arcade_core` | Tooling gap | Formatting drift inside the scoped module | S | P2 | Deferred; keep workspace tests as the current gate |

## Smell Inventory
| Smell | Location | Refactoring | Status |
|---|---|---|---|
| None recorded in Phase 1 | — | — | — |
| Update-method concentration | `app/crates/arcade_core/src/target_smash.rs`; `app/crates/arcade_core/src/floor_ripples.rs` | Extracted phase/physics/render responsibilities | Phase 3 complete; residual breadth remains in hit resolution and playing-phase logic for later review |

## Sprout / Wrap Register
None added in Phase 1.

## Debt Budget & Broken-Windows Policy
Not decided in Phase 1.

## Adopted Conventions
Pin observed behavior, including bugs/quirks, before any behavior change. Track a proposed fix in the Debt Ledger and make it a deliberate change after review; never silently repair it during characterization or refactoring.

Use Rust-standard snake_case and noun/verb naming. Preserve `Result` for fallible I/O and add operation/state context to public fallible errors; do not use generic `ErrorKind::Other` for new or modified paths. A subjective clean-code score is not a CI gate. The active CI gate remains `cd app && cargo test --workspace`; scoped Rust formatting may be added later after unrelated workspace formatting debt is resolved.
