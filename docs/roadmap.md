# Roadmap

Each item is sized to hand to one implementer. "Done when" is the acceptance
check.

## M1 — core + single node ✅

- `dibs-core` state machine, 16 tests. `dibsd` TCP/NDJSON server, snapshot to disk.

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

## M3 — SDKs (TypeScript, .NET, Python)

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
- Container image, systemd unit, Helm chart.

## Before going public

- Confirm IP ownership with the employer the design came out of.
- Pick final registry names (`dibs` is taken on crates.io, npm, PyPI).
- CONTRIBUTING, code of conduct, CI (fmt, clippy, test, conformance).
