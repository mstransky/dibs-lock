# CLAUDE.md

Orientation for agents working in this repo.

## What this is
Dibs is a standalone, HA, in-memory ownership + FIFO-queue service for records
edited by humans, AI agents and jobs. Read these in order:
1. `README.md`
2. `docs/design.md` (rules 1–11)
3. `docs/protocol.md`
4. `docs/decisions/`
5. `docs/agentic-coding.md` — how work is handed to agents and reviewed

Integration and SDK work also needs `docs/scoping.md`, `docs/sdk-spec.md`,
`docs/testing.md` and `docs/deploy.md`.

## Layout
- `crates/dibs-core` is the pure state machine. **No I/O, no clock, no async**
  (ADR 0001). Every behaviour change needs a test in `src/tests.rs`.
- `crates/dibsd` is the server: TCP/NDJSON, ticker, snapshots, and Raft later.
- `sdk/{dotnet,java,python,typescript}` are the clients (hold, status, one-line guards and observe in all four).
- `docs/roadmap.md` is the work items, each with a "Done when" acceptance check.

## Rules
- `cargo fmt`, `cargo clippy --all-targets` (0 warnings) and `cargo test` must
  pass before commit.
- Speed and footprint are the product. After any change to `crates/dibs-core` (or the request path in `dibsd`), build
  release and run `dibs-bench target/release/dibsd --clients 1,20 --secs 2` and `dibs-bench --core 1000,100000`, then
  compare with `docs/performance.md`; a drop of more than 20% in ops/s or p50 needs a fix or a written reason in the
  commit. A new dependency needs a reason too (`cargo tree` size, release binary size).
- Never put correctness on Dibs. The caller's version check stays mandatory (ADR 0003).
- Time comes from the leader and never goes backwards (ADR 0002).
- If you change the protocol, update `docs/protocol.md` in the same change.
- Keep the text generic. Apart from the one-line Origin note in `README.md`, don't
  name the organisation, its systems, vendors or domain data. Don't copy material
  from that project.
