# Testing

## Test Strategy
Use deterministic, hardware-independent integration tests at the public game/canvas boundary. Run `cd app && cargo test --workspace`; this is the green gate for the current workspace. Game tests drive `MiniGame::update` with explicit `GameContext`, hits, and presences; avoid replacing pure domain logic with mocks. PNG output uses a temporary file and is removed by the test.

## Safety Net Map
| Module | Pinned behaviors | Test files | Gaps |
|---|---|---|---|
| `app/crates/arcade_core` | TargetSmash simultaneous target hits, score/combo, round end/replay, and current final-frame high-score event ordering; FloorRipples response to multiple moving players, ripple/audio output; canvas rasterization and PNG output | `app/crates/arcade_core/tests/contract.rs` | Reset state/aspect transitions; pixel-level alpha blending and clipping; broader timing and malformed/non-finite input behavior |

## Characterization Backlog
- [ ] Pin reset state and aspect-ratio transition behavior for both games (owner: agent, priority: P1).
- [ ] Pin rasterizer pixel blending/clipping boundaries (owner: agent, priority: P2).
- [ ] Add cases for non-finite/out-of-range gameplay inputs only when those input contracts are chosen (owner: product, priority: P2).

## CI Gates
- [ ] Add `cd app && cargo test --workspace` as a CI gate (owner: engineering, priority: P0).
