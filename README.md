# Stomp Party

Stomp Party is a Rust-powered interactive depth-camera arcade for projector surfaces.
It supports wall and floor play, including a calibration wizard, target-smashing,
and floor-ripple experiences.

## Development

```bash
cd app
cargo test --workspace
cargo run -p app -- --demo
```

For hardware setup, architecture, and tuning details, see:

- `app/ARCHITECTURE.md`
- `app/MECHANICS.md`
