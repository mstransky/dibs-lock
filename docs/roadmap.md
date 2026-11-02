# Roadmap

Each item is sized to hand to one implementer. "Done when" is the acceptance
check.

## M1 — core + single node ✅

- `dibs-core` state machine, 16 tests. `dibsd` TCP/NDJSON server, snapshot to disk.

## M1.5 — state machine extensions (before Raft)

Raft freezes the `Command` and snapshot formats, so these land first. Each
item: core change + tests in `src/tests.rs` + `dibsd` wiring + `docs/protocol.md`.

1. **Resumable subscriptions.** Per-key monotonic `seq` on every event. Bounded
   per-key log of recent `changed` events (`change_log_len`, `change_log_ttl_ms`
   in `Config`), kept after the key goes idle, purged by `Tick`. Lives in the
   core state, not `dibsd`'s `Hub`, so a follower can serve it later.
   `watch {key, since?}` replays missed `changed` events, then streams live; if
   `since` is older than the log, reply `gap{seq}` so the client re-reads its DB.
   *Done when:* a watcher misses 3 changes, reconnects with `since`, and gets
   exactly those 3 in order; a too-old `since` gets `gap`.
2. **Observers (read presence).** `observe {key, actor, window_ms, fields?}`
   creates a viewer claim: token + lease, renewed with `renew`, ended with
   `leave`, expires like an owner. Never queues, never blocks, never promoted.
   `status` lists viewers; events `viewer_joined` / `viewer_left` to everyone
   subscribed. With `fields`, the viewer gets `changed` only when fields
   overlap (empty change fields = always). Viewers do not keep a key from
   being idle-collected for ownership purposes but do keep the record alive.
   *Done when:* a viewer sees `changed` for an overlapping field, not for a
   disjoint one; the owner sees `viewer_joined`/`viewer_left`; an unrenewed
   viewer expires.
3. **Priority + aging** ✅ — [ADR 0006](decisions/0006-urgency-and-aging.md).
   `urgency` on `acquire`, `reprioritize`, aging, per-prefix `set_policy`,
   `why`/`bypassed_by` visibility. *Done when:* an urgent waiter is granted
   ahead of an earlier cut-in and FIFO waiters; an aged long waiter outranks a
   fresh short one; `reprioritize` is audited and idempotent.
4. **Batch reads.** `status_many {keys[]}` → map of records (idle keys
   omitted). *Done when:* one call answers 1 000 keys; test covers mixed
   idle/held/queued keys.

## Agent-ready adoption

Goal: an agent can wire Dibs into an unfamiliar codebase from the docs alone.

1. **Conformance fixtures** — language-neutral scenario files
   (`conformance/*.ndjson`: requests, expected replies and events, with a
   controllable clock via a test-only `dibsd --manual-clock`). Core tests and
   every SDK run the same files. *Done when:* rules 1–9 each have a fixture and
   a runner in Rust passes them against `dibsd`.
   *Done:* `conformance/*.ndjson` (rules 1-9, 12, urgency/aging, errors) and
   `crates/dibs-conformance`; `cargo test` runs them.
2. **`dibs` CLI** — `dibs status|watch|acquire|release|ping` over the wire
   protocol, for humans and agents debugging an integration.
   *Done when:* `dibs watch title/42` prints live events.
3. **Zero-config dev mode** — `dibsd --dev`: ephemeral port printed on stdout,
   no data dir, so app test suites start one per run.
   *Done:* `dibsd --dev [--manual-clock]`, see protocol.md "Dev and test mode".
4. **`docs/integrate.md` + integration skill** — one page: pick the key
   (aggregate root), wrap writes in `hold` + version check, add `observe` to
   edit screens, test with `--dev`. Shipped also as an agent skill
   (`skills/dibs-integrate/SKILL.md`) and `llms.txt`.
   *Done when:* a fresh agent session integrates Dibs into a sample CRUD app
   using only these files.

## M2 — HA (Raft)

1. **Raft integration** (openraft, latest stable). `Command` = log entry;
   leader stamps `now`; leader proposes `Tick` every `tick_ms`. Log + snapshot
   on local disk (`--data`). Static membership from `--peers` first; dynamic
   membership later.
   *Done when:* 3-node cluster on one machine; kill leader during 20-way
   acquire/release load → new leader within 2 s, no token granted to two
   owners, no grant lost after commit (checked by a test harness).
2. **Client leader routing** — followers reply `not_leader{leader}`; SDKs follow.
3. **Linearizable vs stale reads** for `status`.
4. **Jepsen-style test** — randomized partitions + clock skew, checker asserts
   single owner per key at every committed index.

## M3 — SDKs (.NET and Java first, then TypeScript, Python)

Spec: [sdk-spec.md](sdk-spec.md). Tests: [testing.md](testing.md). Each SDK
ships with a testing package (`DibsTestServer`) and a sample CRUD app
(EF Core / Spring Data JPA) whose tests run on Linux and Windows CI.

- **Java** — client (Java 17+, `AutoCloseable` `hold`), `dibs-jpa`
  (scope annotations, key resolver, `OPTIMISTIC_FORCE_INCREMENT` listener),
  `dibs-testing` (JUnit 5).

- **Web middleware (all SDKs; .NET first)** — the small-footprint integration:
  one `AddDibs(...)` plus one `.WithDibs(key: "note/{id}")` per governed write
  endpoint (ASP.NET filter, Spring filter, Express middleware). It resolves the
  key ([scoping.md](scoping.md)), runs `hold` around the handler (acquire, wait,
  ack, auto-renew, release in `finally` with change + idempotency key) and
  maps failures to `423`/`409` with `{owner, queue_position, retry_after}`.
  Reads add a `dibs` block (owner, queue, viewers, `seq`) via `status` /
  `status_many`. Optional SSE/WebSocket relay of `watch`/`observe` for
  browsers. Fails closed with 503 when dibsd is unreachable; the caller's
  version check stays mandatory (ADR 0003). Editor sessions (acquire on open,
  heartbeat, release on save) are a separate helper from the per-request hold.
  *Done when:* a sample API gains locking, `dibs` read blocks and 423 responses
  with no more than one line per endpoint plus startup registration.

Same shape in each:

- `client.hold(key, actor, {window, class})` → waits for grant if queued,
  auto-renews at window/3, releases on dispose/`finally`.
- `release({change, idempotencyKey})`, `delegate(toToken)`, `watch(key, cb)`.
- `retryConflicts(fn, {attempts, baseMs, capMs})` — full-jitter backoff for
  the caller's version-check failures; checks `outcome()` before retrying.
- Fail-closed: connection loss → `DibsUnavailable`, governed writes refused.

Per language:

- **TypeScript** — Node client + browser-side presence helper (via the app
  backend's WebSocket; browsers never talk to dibsd directly).
- **.NET** — client + EF Core `SaveChangesInterceptor` that bumps the
  aggregate root version when any child entity changes.
- **Python** — client + MCP server exposing `acquire/release/status` so AI
  agents can call dibs natively.

*Done when:* each SDK passes a shared conformance suite (scripted scenarios
from `docs/design.md` rules 1–9) against a live `dibsd`.

## M4 — operate

- Metrics endpoint (Prometheus): cut-in time per key, queue depth, grants,
  expiries, not-acked skips, fail-closed time, version-conflict rate (reported
  by SDKs).
- Benchmark suite: p50/p99 per op, sequential and 20/200-way, single node and
  3-node, loopback and LAN.
- Release builds for linux-musl (x86_64, aarch64) and windows-msvc; CI runs
  the conformance suite on Linux and Windows. See [deploy.md](deploy.md).
- Windows Service mode (`dibsd service install`, `windows-service` crate,
  Event Log). *Done when:* installs, starts, survives reboot on Windows Server.
- Container image (`FROM scratch`), systemd unit, Helm chart.

## Before going public

- Pick final registry names (`dibs` is taken on crates.io, npm, PyPI).
- CONTRIBUTING, code of conduct, CI (fmt, clippy, test, conformance).
