# Improve Code Quality Plan

## Context
- Started: 2026-11-26
- App: Interactive projector game controller for walls and floors, using a projector and depth camera.
- Worst failure: application crash.
- Starting module: `app/crates/arcade_core` gameplay module, selected as the core domain and change target.
- Test baseline: `cd app && cargo test --workspace` passed before changes with 10 contract tests; after Phase 1, all 11 contract tests pass, including 3 in `arcade_core`.
- Stack: Rust 2021 workspace; egui/eframe/winit app UI; nalgebra, serde, png, rodio, tracing, and vendor/native Orbbec SDK depth-camera integration. No framework/ORM/database was identified by intake.
- Production: not in production; no real user data or active-user/request count.
- Outbound dependencies: projector and depth-camera hardware; no network/third-party API dependencies identified.
- Journey scope: full journey, with scaling/data phases held until real load and storage requirements exist.

## Phase Status
| Phase | Skill | Status | Artifact | Date |
|---|---|---|---|---|
| 1 - Build the safety net | working-with-legacy-code | done | TESTING.md + TECH-DEBT.md (GATE) | 2026-11-26 |
| 2 - Make the code readable | clean-code | done | TECH-DEBT.md | 2026-11-26 |
| 3 - Apply named refactorings | refactoring-patterns | done | TECH-DEBT.md | 2026-11-26 |
| 4 - Reduce complexity | software-design-philosophy | in-progress | TECH-DEBT.md | 2026-11-28 |
| 5 - Draw the architecture boundary | clean-architecture | pending | ARCHITECTURE.md | |
| 6 - Lock in the habits | pragmatic-programmer | pending | TECH-DEBT.md | |
| 7 - Make it survive production | release-it | pending | RELIABILITY.md | |
| 8 - Size for real load | system-design | deferred: no real load or storage baseline | ARCHITECTURE.md + RELIABILITY.md | |
| 9 - Get the data layer right | ddia-systems | deferred: no identified database or real concurrency baseline | ARCHITECTURE.md | |
| Optional - Domain language | domain-driven-design | pending | ARCHITECTURE.md | |

Statuses: pending · in-progress · awaiting-evidence · done · deferred: <reason> · skipped: <reason>

## Key Decisions
| Date | Phase | Decision | Rationale |
|---|---|---|---|
| 2026-11-26 | Intake | Start with `app/crates/arcade_core` gameplay | Core domain and explicitly selected starting module. |
| 2026-11-26 | Intake | Run the full journey; defer, not skip, load and data phases | Full scope requested, but production load and database requirements are not yet available. |
| 2026-11-26 | 1 | Pin quirks and bugs as current behavior; log fixes in debt | Characterization tests prevent accidental behavior changes while callers remain unknown. |
| 2026-11-26 | 1 | Use the available `working-with-legacy-code` skill without dependency-breaking or refactoring edits | Existing seams and public test controls were sufficient; only a characterization test was added. |
| 2026-11-26 | 1 | Keep the round-expiry ordering quirk pinned and defer any fix | The current behavior emits the high-score event before processing same-frame hits; changing it requires a separate behavior decision. |
| 2026-11-26 | 2 | Apply only low-risk arcade_core readability fixes | Low-risk scope preserved the behavior while improving naming, helper extraction, comment discipline, and I/O error context. |
| 2026-11-26 | 2 | Adopt Rust naming/error conventions and test-only CI gate | A subjective score will not gate CI; scoped formatting remains debt until whole-workspace formatting issues are resolved. |
| 2026-11-26 | 2 | Defer deeper update-method splitting and test DSL work | Larger structural changes belong to Phase 3 and broader test-contract work needs separate approval. |
| 2026-11-26 | 3 | Apply behavior-preserving Extract Method refactorings to both pinned update methods and adjacent responsibilities | Refactor both `TargetSmashGame` and `FloorRipplesGame`; make no preparatory feature changes or CI-gate changes; preserve the round-expiry behavior and keep `cd app && cargo test --workspace` as the sole gate |

## Next Actions
- [x] Confirm the proposed phase plan and entry point (owner: user, due: before Phase 1)
- [x] Verify the Rust workspace test command and baseline from `app/` (owner: agent, priority: P0)
- [x] Add a focused characterization test for the observed round-expiry ordering (owner: agent, priority: P0)
- [x] Write the approved Phase 1 safety-net and debt artifacts (owner: agent, priority: P0)
- [ ] Confirm the next journey phase before starting it (owner: user, priority: P1)
