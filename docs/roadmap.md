# Roadmap

Each item is sized to hand to one implementer. "Done when" is the acceptance
check.

## M1 — core + single node ✅

- `dibs-core` state machine, 16 tests. `dibsd` TCP/NDJSON server, snapshot to disk.

## M1.5 — state machine extensions (before Raft) ✅

Raft freezes the `Command` and snapshot formats, so these land first. Each
item: core change + tests in `src/tests.rs` + `dibsd` wiring + `docs/protocol.md`.

1. **Resumable subscriptions** ✅. Per-key monotonic `seq` on every event. Bounded
   per-key log of recent `changed` events (`change_log_len`, `change_log_ttl_ms`
   in `Config`), kept after the key goes idle, purged by `Tick`. Lives in the
   core state, not `dibsd`'s `Hub`, so a follower can serve it later.
   `watch {key, since?}` replays missed `changed` events, then streams live; if
   `since` is older than the log, reply `gap{seq}` so the client re-reads its DB.
   *Done when:* a watcher misses 3 changes, reconnects with `since`, and gets
   exactly those 3 in order; a too-old `since` gets `gap`.
2. **Observers (read presence)** ✅. `observe {key, actor, window_ms, fields?}`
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
4. **Batch reads** ✅. `status_many {keys[]}` → map of records (idle keys
   omitted). *Done when:* one call answers 1 000 keys; test covers mixed
   idle/held/queued keys.

## M2 — Agent-ready adoption (release 0.2)

Goal: an agent can wire Dibs into an unfamiliar codebase from the docs alone.

1. **Conformance fixtures** — language-neutral scenario files
   (`conformance/*.ndjson`: requests, expected replies and events, with a
   controllable clock via a test-only `dibsd --manual-clock`). Core tests and
   every SDK run the same files. *Done when:* rules 1–9 each have a fixture and
   a runner in Rust passes them against `dibsd`.
   *Done:* `conformance/*.ndjson` (rules 1-9, 11, 12, urgency/aging, every
   error code including `queue_full`, claims surviving a disconnect with
   `watch since` resume) and `crates/dibs-conformance`; `cargo test` runs them.
   Snapshot-and-restart durability is a Rust test (`tests/restart.rs`). Rule 10
   (fail closed) and SDK runners moved to M4; `not_leader` and failover to M3.
2. **`dibs` CLI** ✅ (v0.2.1) — `dibs status|watch|acquire|release|ping` (plus `observe`,
   `acquire --hold -- CMD` with auto-renew) over the wire protocol, for humans
   and agents debugging an integration. `crates/dibs-cli`, with integration tests
   (`watch`, `watch --since`, `--hold`, `--wait-timeout`, `observe`, `--dev`).
   *Done when:* `dibs watch title/42` prints live events.
3. **Zero-config dev mode** — `dibsd --dev`: ephemeral port printed on stdout,
   no data dir, so app test suites start one per run.
   *Done:* `dibsd --dev [--manual-clock]`, see protocol.md "Dev and test mode".
4. **`docs/integrate.md` + integration skill** ✅ — one page: pick the key
   (aggregate root), wrap writes in `hold` + version check, add `observe` to
   edit screens, test with `--dev`. Shipped also as an agent skill
   (`skills/dibs-integrate/SKILL.md`) and `llms.txt`.
   *Done when:* a fresh agent session integrates Dibs into a sample CRUD app
   using only these files. *(Fresh-agent check run: a new agent built a CRUD app with `If-Match` and fail-closed 503 from these files alone, tests 1–4 passed; the gaps it found are fixed in `integrate.md`.)*
5. **UTCP manual** ✅ — [ADR 0007](decisions/0007-utcp-manual-over-cli.md).
   `utcp/dibs-manual.json`: eight tools (`dibs_acquire`, `dibs_renew`,
   `dibs_release`, `dibs_release_with_change`, `dibs_leave`, `dibs_status`,
   `dibs_status_many`, `dibs_outcome`) as `cli` call templates over the `dibs`
   CLI. UTCP has no `tcp` template, so it can't describe `dibsd` directly; no
   MCP wrapper server either. `watch`/`observe` are not tools (they run until
   stopped). `crates/dibs-cli/tests/utcp.rs` expands every command and runs it
   against `dibsd --dev`.
   *Done when:* a UTCP-capable agent acquires, edits and releases a key
   against `dibsd --dev` using only the manual. *(Verified by our own
   expansion test and by the real Python client, `utcp/check_with_client.py`.)*

## M3 — HA (Raft) ✅

Server side complete. What remains is client-side and tracked in M4: SDKs follow
`not_leader{leader}` and map `unavailable` to `DibsUnavailable`. Known limits:
static membership, one tick log entry per 200 ms, and no snapshot streaming
(see M6).

0. **Decide the HA approach** ✅ — [ADR 0008](decisions/0008-ha-approach.md):
   embedded Raft (openraft), log flush on by default, `--no-flush` option for
   lower write latency (risk: loss of recent grants if two of three nodes lose
   power together). Three nodes across availability zones of one region.

1. **Raft integration** (openraft 0.10) — `crates/dibs-raft`; wired into
   `dibsd --node-id N --peers ... --data DIR [--no-flush]`, see protocol.md
   "Cluster". `Command` = log entry; the leader stamps `now` and applies
   `max(now, last applied now)`; the leader proposes a `Tick` every
   `max(tick_ms, 200)`. Log on local disk with fsync by default; `--no-flush`
   acknowledges on majority-in-memory (votes are always fsynced). Static
   membership from `--peers`; dynamic membership later.
   *Done:* in-process and TCP clusters, restart with both flush modes, and
   `crates/dibs-conformance/tests/cluster.rs` (three `dibsd` processes, leader
   killed, new leader in about 1.5 s with claims, queue and increasing tokens
   intact).
   Also a 20-way load test: 20 workers acquire/release four hot keys while the
   leader is killed; no (key, token) is granted twice and every acknowledged
   grant is still releasable on the new leader.
   *Compaction* ✅: every `--snapshot-every N` log entries (default 5000) the
   node writes `snapshot.json` (temp file, fsync, rename) and Raft purges the
   log behind it; a purge rewrites `raft.log` with only the live entries. A
   restart loads the snapshot and replays what follows. Tests:
   `snapshot_and_purge_bound_the_journal` (`dibs-raft`) and
   `compacted_cluster_restarts_with_its_claims` (three `dibsd` processes).
   Before this, a node that had purged its log lost state on restart.
   JSON audit log: `--audit-log`, see protocol.md "Audit log" (tests in
  `admin.rs` and `cluster.rs`). *Still open:* a follower that is far behind gets the snapshot over the peer
   link as one message, with no streaming or size limit tested.
   *Done when:* 3-node cluster on one machine; kill leader during 20-way
   acquire/release load → new leader within 2 s, no token granted to two
   owners, no grant lost after commit (checked by a test harness).
2. **Client leader routing** ✅ (server and `dibs` CLI) — followers reply
   `not_leader{leader}`; the CLI takes a list of addresses and follows the
   leader. SDKs following it is M4.
3. **Linearizable vs stale reads** ✅ — `"consistent":true` on `status`,
   `status_many`, `outcome` (Raft ReadIndex on the leader, `not_leader` from a
   follower); default is a local, possibly stale read. Fixture
   `conformance/ha/ha-consistent-reads.ndjson`.
4. **HA conformance fixtures** ✅ — `conformance/ha/`, runner cluster mode
   (see testing.md): `not_leader{leader}` redirect (and no subscription on the
   refusing follower), owner and queue and tokens kept across a leader kill
   with FIFO grant on the new leader, and `outcome` answered after a kill.
   Clients following the hint is open (CLI and SDKs, M4); "a granted token is
   never granted again" is checked by the 20-way load test in
   `crates/dibs-conformance/tests/cluster.rs`, not by a fixture.
5. **Fail closed during failover** ✅ (server and CLI) — with no quorum a node
   refuses writes and consistent reads promptly (`not_leader` or `unavailable`)
   while plain `status` keeps answering from its own state; when a quorum
   returns, claims and tokens are intact and writes resume without
   re-acquiring (`no_quorum_refuses_writes_keeps_reads_then_resumes` in
   `crates/dibs-conformance/tests/cluster.rs`). The `dibs` CLI takes a
   comma-separated `--addr`, connects to the leader, retries `not_leader`, reads
   from any node, and exits 3 on `unavailable`. The SDKs mapping this to
   `DibsUnavailable` and following `not_leader` is M4.
6. **Jepsen-style test** ✅ — `crates/dibs-raft/tests/jepsen.rs`: three
   in-process nodes with real journals, six concurrent clients and a ticker,
   while a nemesis randomly isolates a node, crashes and restarts nodes (never
   two at once) and skews each node's clock by up to 3 s. A checker then asserts:
   all nodes applied the same entries with the same results; a fresh `Engine`
   replaying the log reproduces every reply and event; every acknowledged op is
   in the log once, as acknowledged; a token names one (key, actor) and new
   tokens only increase; an owner changes only through an end, delegation or
   revert (never two owners at an index); all nodes end in the same state.
   Seeded and repeatable (`DIBS_JEPSEN_SEED=N`, `DIBS_JEPSEN_SECS=N`). Checked
   to have teeth: removing the `max(now, last_now)` rule makes it fail.
   Not covered: partitions between separate `dibsd` processes (the in-process
   router stands in), disk faults, and snapshot installs (M6).

**Pre-push review of M3** (an independent review found these). Fixed:
torn journal tail now truncated on open and mid-file damage refused
(`writes_after_a_torn_tail_survive_another_restart`); a write not confirmed
within 3 s is answered `unavailable`; a leader without a recent quorum ack
reports `role: follower` and writes are refused at once
(`stranded_leader_stops_claiming_leadership_and_refuses_writes`); a command
whose connection closed before it applied no longer leaves a subscription;
`--policy` with `--node-id` is refused (exit 2) instead of being ignored; the
snapshot RPC has a 30 s timeout. Second round, also fixed: config flags are
per node and a snapshot no longer overrides them (all nodes must run with the
same flags; documented in protocol.md); `--policy FILE` works on a cluster, the
first leader proposes it through the log (`policy_file_is_applied_through_the_cluster`);
a node that installs a snapshot closes the connections that watch keys, so
clients resume with `watch since` (and get `gap` if needed); the data directory
is fsynced after the journal and snapshot renames; the Jepsen crashes now leave
torn journal tails (some cut inside a multibyte character); the failover test
asserts under 2.5 s (measured about 1.5 s); the conformance runner resends only
reads after `unavailable`; `ha-redirect` now checks that the refused follower
connection hears nothing while the leader changes the key.

**Still open from the review (moved to M6, none blocks use):**
- Stream snapshots in chunks instead of one JSON message.
- Jepsen with snapshots on (the checker aligns histories by log position, which
  needs the applied index in the hook), linearizable reads in the history, a
  stricter owner check, and the no-op-write check.
- The 20-way load test does not check for simultaneous owners.

## M4 — SDKs (.NET and Java first, then TypeScript, Python)

Status: **✅ .NET client done** (`sdk/dotnet`, package `dibs-lock`: `hold`,
`observe`, reconnect and resume, `status`/`status_many`/`outcome`; tests start a
private `dibsd`; `examples/hello-dibs` uses it). Not started: Java, TypeScript,
Python (empty stubs), EF Core interceptor, `DibsTestServer` package, web
middleware, SDK conformance runs.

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
- **.NET** — ✅ client (done); still to do: EF Core `SaveChangesInterceptor` that bumps the
  aggregate root version when any child entity changes.
- **Python** — client for the Python ecosystem. Agent access is via UTCP (see
  M2 #5), not an MCP server.

- **SDK conformance runners** (moved from M2): the .NET and Java runners play
  `conformance/*.ndjson` against `dibsd --dev --manual-clock`.
- **Fail closed (rule 10)** (moved from M2): an SDK-level test stops the server
  and expects `DibsUnavailable` on new `hold`s while reads keep working. It is
  client behaviour, so it can't be a server fixture.

*Done when:* each SDK passes a shared conformance suite (scripted scenarios
from `docs/design.md` rules 1–9) against a live `dibsd`.

## M5 — operate

- **Monitoring interface.** *Started ✅:* `--admin-listen` with `/healthz`,
  `/readyz`, `/metrics` (queue depth, grants, ends by reason, connections,
  Raft role/term/lag) and `/debug/keys`, see protocol.md "Admin listener";
  tests in `crates/dibsd/tests/admin.rs` (queue depth rises and falls;
  `/readyz` is 503 on a node with no leader). *Still open:* cut-in time per
  key, fail-closed time, tick lag, snapshot age/duration, version-conflict
  rate from SDKs, Grafana dashboard and alert rules. Original
  scope: an HTTP listener (`--admin-listen`, off by default,
  separate from the client port) with:
  - `/metrics` (Prometheus): cut-in time per key, queue depth, grants,
    expiries, not-acked skips, fail-closed time, version-conflict rate (reported
    by SDKs), active keys, connections, tick lag, snapshot age/duration, and
    (M3) Raft role, term, commit lag.
  - `/healthz` (process up) and `/readyz` (serving; on a cluster, has a leader).
  - `/debug/keys` (read-only): active keys, owners, queues, for dashboards and
    the CLI. Never writes, never exposes record data.
  - Structured JSON logs of grants, expiries, skips and delegations (rule 5,
    "auditable"). Optional OpenTelemetry export later.
  - A sample Grafana dashboard and alert rules (no leader, queue depth,
    expiry rate).
  *Done when:* a Prometheus scrape of a `--dev` server shows queue depth rising
  as clients queue and falling as they release; `/readyz` flips on a follower
  with no leader.
- Benchmark suite: p50/p99 per op, sequential and 20/200-way, single node and
  3-node, loopback and LAN.
- Release builds for linux-musl (x86_64, aarch64) and windows-msvc; CI runs
  the conformance suite on Linux and Windows. See [deploy.md](deploy.md).
- Windows Service mode (`dibsd service install`, `windows-service` crate,
  Event Log). *Done when:* installs, starts, survives reboot on Windows Server.
- Container image (`FROM scratch`), systemd unit, Helm chart.

## M6 — hardening: performance, stress, security

Goal: find the limits and the breakage before users do. Each item has a
"Done when" and, where it makes sense, runs in CI (short form) and nightly
(long form). Results go in `docs/perf.md` and `docs/security.md`.

**Carried over from M3:** snapshot streaming, Jepsen with snapshots on and
linearizable reads, simultaneous-owner check in the 20-way test (see M3).

**Performance**
- Latency and throughput baselines: p50/p99/p999 per op, 1/20/200/2000
  clients, hot key vs many keys, single node and 3 nodes (flush and
  `--no-flush`), loopback and real network. Compare against the 2 s failover
  target and the cut-in budget. *Done when:* a repeatable `cargo run` bench
  prints a table and a regression of more than 20% fails CI.
- Profile and fix hotspots (JSON parsing, event fan-out, the hub lock, tick
  cost with many keys, snapshot serialization pausing writes).
- Scale limits: millions of idle keys, 100k live claims, 10k connections,
  large queues and big `watch` replays; memory per key and per claim.

**Stress and chaos**
- Soak: days of mixed load with random kills, restarts, slow disks and clock
  steps; no memory growth, no journal growth beyond the snapshot bound.
- Fault injection beyond M3 #6: disk full, fsync errors, torn writes at every
  journal offset, corrupt snapshot, slow or half-open peers, partial network
  partitions, a follower far behind (large snapshot install).
- Client abuse: slow readers (backpressure on event queues), connection
  floods, reconnect storms after a failover, oversized lines, malformed JSON,
  fuzzing the protocol parser and `Command` decoding.
- Property tests on `dibs-core` (random command sequences keep the rules:
  one owner, FIFO, no token reuse), with model-based comparison.

**Security**
- Auth on connect (the v1 item in protocol.md): token or mTLS, per-actor
  identity bound to the connection so `actor` cannot be spoofed; TLS for
  clients and between Raft peers; authorization per key prefix.
- Threat model in `docs/security.md`: who can reach the client port and the
  peer port, what a malicious client, a malicious peer and a stolen disk can
  do. Peer port authenticated (shared secret or mTLS), never exposed.
- Limits and resource guards: max line size, max keys per `status_many`,
  max queue, per-connection rate and subscription limits, idle timeouts.
- Dependency and supply-chain checks in CI (`cargo audit`, `cargo deny`),
  `cargo fuzz` targets, no `unsafe` outside reviewed spots; an external
  review before the first public release.
  *Done when:* an unauthenticated client can do nothing but fail; the fuzz
  targets run clean for a fixed budget; the threat model has a test or an
  explicit accepted risk for each item.

## Before going public

- Pick final registry names (`dibs` is taken on crates.io, npm, PyPI).
- CONTRIBUTING, code of conduct, CI (fmt, clippy, test, conformance).
