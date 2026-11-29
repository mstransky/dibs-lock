## What and why

## Checklist
- [ ] `cargo fmt`, `cargo clippy --all-targets` (no warnings) and `cargo test` pass
- [ ] A behaviour change in `dibs-core` has a test in `src/tests.rs`
- [ ] After a change to `dibs-core` or the request path: `dibs-bench` numbers compared with `docs/performance.md`
- [ ] A protocol change updates `docs/protocol.md` and `CHANGELOG.md`
- [ ] The caller's version check is still mandatory (ADR 0003)
