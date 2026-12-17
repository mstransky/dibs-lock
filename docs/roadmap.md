# Roadmap

Each item is sized to hand to one implementer. "Done when" is the acceptance
check.

## Where we are

*Updated 2026-11-29. The detail for each item is in its milestone below.*

**Working on now**
- **The 24-hour soak: one failed, one passed.** The first run (2026-11-29 to 30, three nodes on the laptop) ended with
  one "two owners of soak/hot" violation in 30.8 million cycles; cause unknown. The rerun (2026-12-01 to 02, same
  command) passed: 30.1 million cycles, 1,312 kills, 0 violations, 0 worker stalls, memory flat. That does not explain the
  first failure. `dibs-soak` now reports how long the first owner had been inside, so a repeat with a short time inside
  would be a bug and the first thing to fix. Details in [performance.md](performance.md).
- Adoption work from the repository review (quick start, demo recording and honest limits are done) and the remaining
  performance checks (see "Missing or open" and "Before going public").

**Done recently**
- CI is green on a self-hosted Docker runner (pipeline for `587f128`): `rust`, the four SDK jobs, `e2e-browser` and the
  eslint-plugin step. Two things only Linux CI showed were fixed: a clippy error on Rust 1.88 in the soak tool, and a
  socket-buffer assumption in one test. `rust-windows` is manual (it needs GitLab's paid Windows runner).
- `dibs lint`, the agent kit and its fresh-clone check, 29 compiled doc snippets, a "how it works inside" page per SDK,
  Java Testcontainers, the manual publish jobs (`publish-maven-central` has run, for 0.2.0; the PyPI, npm and NuGet
  packages were uploaded by hand from a laptop, and those three CI jobs have never run).
- SDKs and CLI send the secret and speak TLS; connection cap and rate limit; tokens bound to the caller's name; fuzz
  targets; certificate reload.

**Missing or open, roughly by how much it matters before a public release**
1. **Not yet seen in CI:** the scheduled `bench`, `audit`, `soak` and `fuzz` jobs (a schedule exists; wait for its
   first run) and the `publish-npm`, `publish-pypi` and `publish-nuget` jobs (`publish-maven-central` has run). The
   `v0.2.0` and `v0.2.1` tag pipelines were green.
   `publish-*` job.
2. **Stress and chaos** (M6): a days-long run. **The first 24-hour run (laptop, 2026-11-30) failed with one "two owners"
   violation, cause unknown; the rerun (2026-12-02) passed with 0 violations (see [performance.md](performance.md)).** A one-hour soak on a three-node arm64 cluster passed, and so are kills,
   fault injection, partitions, slow disks, reconnect storms and clock steps.
3. **Security:** an external review (you have to ask for it). No lockout on guessing a secret (accepted risk); an AI-assisted audit with the `security-audit` skill is planned first (see "To do for you").
4. **Performance checks not done:** open loop at tens of thousands of requests per second (needs a faster generator),
   a leader kill with a client that follows the hint, a baseline from a fixed runner, a snapshot receiver that streams
   to disk, sharded snapshot cloning. Done on Hetzner arm64 (2026-11-29): a 2,000-client run, one node, stall and leader kill.
5. **Operate** (M5): a reboot check on Windows Server. (Metrics, the Grafana dashboard and alert rules are done; the
   version-conflict rate was dropped on purpose, see M5.)
6. **Adoption** (not engineering, but it decides whether anyone finds Dibs): a quick start that needs only Docker, a
   recorded demo, honest limits on the first screen, a docs site (live at https://mstransky.gitlab.io/dibs-lock/), a push mirror (a public, read-only GitHub copy) and registry listings (done, see 7). Written already: the Question issue template, a good
   first issues note, the settings, mirror and launch text ([going-public.md](going-public.md)), comparison pages
   ([compare.md](compare.md)), [for-agents.md](for-agents.md), an examples index and a two-agent demo.
7. **Registries:** the names are final (`dibs-lock` everywhere, [ADR 0005](decisions/0005-naming-and-registry-ids.md);
   registered) and published: 0.5.0 on PyPI, npm and NuGet (by Trusted Publishing from CI: `publish-pypi-org`, `publish-npm-org`,
   `publish-nuget-org`) and in the GitLab Package Registry for Java (`publish-maven`, readable without a login). Maven Central has
   0.2.0 only: Sonatype reported the monthly release limit reached, with a grace period to 2027-01-03; what is blocked after
   that, and whether one multi-module deployment counts as one release, is not known.

## To do for you (only you can do these)

Things the agents cannot do: they need an account, a credential, a runner, or a decision. Tick them off here.

**Accounts and credentials**
- [x] Name: `dibs` stays (decided). It is taken on crates.io, npm and PyPI, so the public registries need a scope or another name later.
- [x] **Published to the public registries** (not the GitLab Package Registry, which was the first plan): PyPI, npm and
  NuGet 0.2.1 (uploaded by hand from a laptop), Maven Central 0.2.0 (the manual `publish-maven-central` job). CI jobs
  for the three hand uploads, with protected variables, are a later idea; the existing `publish-npm`, `publish-pypi`
  and `publish-nuget` jobs push to the GitLab Package Registry. `publish-pypi-org`, `publish-npm-org` and `publish-nuget-org`
  upload to the public registries by Trusted Publishing (no stored token; the publisher is set up on each registry; the NuGet job reads the
  non-secret CI variable `NUGET_USER`).
- [ ] A release page for the prebuilt binaries. The tag pipeline now builds Linux x86_64 and aarch64 (static) and pushes the `dibs` image to the registry (`container-image`, kaniko; written, first run on the next tag). The image is now one tag for amd64 and arm64 (a kaniko run per platform, then `manifest-tool`; the Dockerfile has no RUN step so arm64 needs no emulation), and a tag also builds the Windows binaries into a zip and runs the service smoke test on GitLab's Windows runner (`release-windows`), plus a manual `rust-arm64` test job. All written, none run yet: the first tag is the test.
- [x] Pipeline schedule in GitLab for the `bench`, `audit`, `soak` and `fuzz` jobs (created). Still to do: look at the
  first scheduled run, job by job (they are allowed to fail, so the pipeline colour alone says nothing).
- [ ] **Security audit, two passes.** (1) Done 2026-12-04, source `bdd6e77`: an AI-assisted pass (not an external review) found four issues, fixed with tests in `f515924`, `d9afb76` and `81249ab` (`set_policy` not bound to the caller's prefixes, a `release` overwriting another client's idempotency outcome, no caps on key size and record, viewer and outcome counts, silent connections filling every slot), and left two CI questions that only the GitLab project settings can answer (separate caches for protected refs; protected variables and a protected `v*` tag). The planned pass was: An AI-assisted pass with the Cloudflare `security-audit` skill
  (github.com/cloudflare/security-audit-skill, MIT; read on 2026-12-01: no network code, source-first, needs a no-network
  sandbox for any execution, so Docker with the network off on this machine). Run it after the 24-hour chaos run, scoped to
  the `dibsd` request path, auth and TLS, Raft and snapshots, the CLI and the CI and publish jobs. Every confirmed finding gets
  a fix and a test or a written accepted risk in [security.md](security.md); call it an AI-assisted audit, never an external
  review. (2) The external human review: you ask for it.
- [x] Maven Central: the namespace `io.gitlab.mstransky` is verified (2026-12-01) and 0.2.0 is published (all seven
  modules). The masked, protected CI variables `CENTRAL_USERNAME`, `CENTRAL_PASSWORD`, `GPG_PRIVATE_KEY` (base64) and
  `GPG_PASSPHRASE` are set. Central has 0.2.0 only (Sonatype's monthly release limit; the portal says releases over it are blocked after 2027-01-03). Still yours: check that the public GPG key is on a
  key server. Uploads wait in the portal until you press Publish.

**Decisions**
- [x] **Conformance runs in the SDKs: decided not to (2026-11-28, option a).** The Rust runner checks the server against the fixtures and each SDK has its own tests against a real `dibsd`; a second runner per language would repeat the server check. Revisit when someone outside the project writes an SDK and wants a conformance kit. The options were: The fixtures (`conformance/*.ndjson`) are ops and expected events, but the SDKs
  expose `hold`/`status`/`observe`. Options: (a) leave it: the Rust runner already checks the server and each SDK has its
  own tests against a real `dibsd` (recommended); (b) each SDK gets a small raw-socket runner, which tests the fixtures
  and not the SDK; (c) expose a raw `send(op)` in each SDK for tests only. Say which.
- [x] **Hot-key fan-out: decided 2026-11-28.** Cut the queue list, and push position changes only to waiters inside the cut
  (default 20). A waiter outside it is told once when it enters the cut and otherwise asks `status`; it shows "20+ ahead".
  Priority needs no special case: the cut is on the *effective* order (urgency, aging, cut-in), so a waiter that jumps
  forward into the cut gets its event, and one pushed out of it gets one "you left the top 20". **Done** in `dibsd`
  ([ADR 0010](decisions/0010-queue-event-cut.md), `docs/protocol.md`, test `crates/dibsd/tests/fanout.rs`): hot key with 200
  clients 79 to about 1,395 cycles/s. SDKs need no change (they wait on `granted`); a "20+ ahead" display is app code over `status`.
- [x] Licence: Apache-2.0 (`LICENSE`, the package manifests, `CONTRIBUTING.md`, `CODE_OF_CONDUCT.md`, drafted 2026-11-28; edit as you like).
- [ ] An external security review before a public release.

**Done in the SDKs**
- The optional exposed HTTP API (`expose = off | read | all`, same routes, errors and server-sent events) in Java/Spring,
  ASP.NET, Python (ASGI/WSGI) and TypeScript (Express-style), each tested over real HTTP against a real `dibsd`.
- A coverage table (every protocol op has one call in every SDK) in `docs/sdk-spec.md`.

**What is left in the SDKs (approved; agents do these)**
- All four: published to PyPI, npm, NuGet and Maven Central (see above). The `dibsd` binary now ships inside the test-server packages (`scripts/bundle-dibsd.sh`); the `bundle-dibsd` CI job runs it for linux-x64 on tags (other platforms and the packing jobs come with publishing). The manual `publish-npm`, `publish-pypi`, `publish-maven` and `publish-nuget` jobs (tags only, job token, GitLab Package Registry) are written but have never run; `publish-maven` deploys the client and then jpa, spring, junit, testcontainers, starter and starter-test, in that order (each its own project; the client is installed locally first because the rest depend on it).
- Java: (`dibs-testcontainers` is done too; `@Held`, the Boot starters `dibs-spring-boot-starter` and `-test`, the Spring Data JPA
  sample `examples/notes-api-spring` and the WebFlux filter `DibsWebFilter` are done.)
- Readable docs: `docs/sdks.md` (one task-by-task page for all four languages) is written; still to do is a short
  "how it works inside" page per SDK, (the compiled snippets are done: 29, see `docs/testing.md`; the TLS, HTTP-API, Spring and Testcontainers blocks are not compiled).
- Sidecar examples: Java does not drop a caller that hangs up (the JDK HTTP server cannot tell). The `advanced` routes are
  in the Python and Java servers, and the React screen runs in a real browser against all three (`e2e/`, CI job `e2e-browser`).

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
   *Compaction* ✅: every `--snapshot-every N` log entries (default 5000, or twice the number of records if that is more, since 2026-11-29) the
   node writes `snapshot.json` (temp file, fsync, rename) and Raft purges the
   log behind it; a purge rewrites `raft.log` with only the live entries. A
   restart loads the snapshot and replays what follows. Tests:
   `snapshot_and_purge_bound_the_journal` (`dibs-raft`) and
   `compacted_cluster_restarts_with_its_claims` (three `dibsd` processes).
   Before this, a node that had purged its log lost state on restart.
   *Cluster snapshot position done (`raft_snapshot_index`, `raft_entries_since_snapshot`). Still open:* a follower that is far behind gets the snapshot over the peer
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
   The CLI and the Python SDK follow the hint (the .NET, Java and TypeScript SDKs do not yet, M4); "a granted token is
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
   Snapshots are on (installs are counted). Not covered: partitions between separate `dibsd` processes (the in-process
   router stands in) and disk faults (the soak covers those).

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
- ~~Stream snapshots in chunks instead of one JSON message.~~ Done: 256 KiB chunks (hex, since a JSON number array was
  3-4x the size and would have hit the old 256 MiB cap at about 70 MB of state), peer messages capped at 4 MiB, one
  gathering buffer per connection (`a_snapshot_many_times_the_size_of_a_message_arrives_in_chunks`). The receiver still
  holds the whole snapshot in memory; writing chunks straight to disk is not done.
- ~~Jepsen with snapshots on.~~ Done: the hook gets the log index, the checker merges histories by index, nodes keep
  snapshots on disk (`LogsSinceLast(25)`, 5 entries of tail), and the run reports `snapshot installs` (1-4 per seed).
  Linearizable reads in the history, a stricter owner check (no owner appears or vanishes without a grant or an end) and
  the no-op-write check (an error reply changes nothing) are done too; a reader that skips the ReadIndex barrier makes
  the run fail.
- ~~The 20-way load test does not check for simultaneous owners.~~ Done: each worker marks the key it holds (2 ms hold)
  and the test fails if a grant finds it marked.

## M4 — SDKs (.NET and Java first, then TypeScript, Python)

Status: **✅ .NET client done** (`sdk/dotnet`, package `dibs-lock`: `hold`,
`observe`, reconnect and resume, `status`/`status_many`/`outcome`; tests start a
private `dibsd`; `examples/hello-dibs-dotnet` uses it). **Java, Python and TypeScript clients
exist** (`sdk/java`, `sdk/python`, `sdk/typescript`: hold with auto-renew, FIFO wait, busy/timeout,
status, lazy reconnect, one-line guards, `observe` with replay after a reconnect; each has tests
against a real `dibsd`; no conformance runs, not published). The EF Core interceptor, `DibsTestServer` packages and the web
middleware are done; SDK conformance runs were decided against (see "To do for you").

Spec: [sdk-spec.md](sdk-spec.md). Tests: [testing.md](testing.md). Each SDK
ships with a testing package (`DibsTestServer`) and a sample CRUD app
(EF Core / Spring Data JPA) whose tests run on Linux and Windows CI.

**SDK gaps (todo).** Checked against [sdk-spec.md](sdk-spec.md) and the protocol ops by
searching each SDK's source, so a "?" means the search found nothing and I did not read further.

- [x] **Urgency, `reprioritize`, promotion-order `queue()`**: now in TypeScript, Python and Java
  (each tested against a real `dibsd`); .NET now has `QueueAsync` and `ReprioritizeAsync` on the client too.
- [x] **`statusMany` and `principal`**: now in all four SDKs (Java added both).
- [x] **`delegate(toToken)`**: now in all four SDKs (tested: the waiter goes first and the key
  comes back to the delegator).
- [x] **`retryConflicts(fn, attempts, baseMs, capMs)`**: now in all four SDKs, with `DibsConflict`
  for your failed version check. It does not retry a lost ack by itself; see `docs/sdk-spec.md`.
- [x] **`set_policy`** (per-prefix cut-in cap and aging time, ADR 0006): now in all four SDKs. A waiter that
  has already aged stays aged when the policy is removed.
- [x] **Web middleware** for the other stacks: Python ASGI and WSGI are done (`dibs_lock.web`, one rule per
  route, 423/503/400 like the others, tested against a real `dibsd`); TypeScript has `guard`. Java too now: `DibsFilter` in `sdk/java/spring` (Servlet filter plus Spring Boot auto-configuration from `dibs.*`
  properties, tested against a real `dibsd`). WebFlux has `DibsWebFilter` too (the exposed HTTP API is servlet only).
- [x] **`poll(keys, last)`** in all four SDKs: records that changed since the last look (owner, queue, viewers,
  version), for a page that polls and takes the lock when the person starts typing; tested against a real `dibsd`.
  Server-side filtering by a per-record revision would save bandwidth; not needed yet.
- [x] **Browser presence helper** (TypeScript): `serveLive` (backend, relays one observer per page as SSE) and
  `watchLive` (page) in `@mstransky/dibs-lock/presence`, tested against a real `dibsd`; the advanced example uses it. Not driven
  in a real browser. Taking a free key sends observers no event, so `serveLive` reads the owner from `status`.
- [x] **Fail-closed SDK test** in all four SDKs: the test starts its own `dibsd`, kills it, then expects
  `DibsUnavailable` from a new `hold` and from `status`, and the held lease to report lost after one window.
- [x] **Conformance runs** in all four SDKs: not needed (see "To do for you"). It was open because:
  the SDKs only offer `hold`/`status`/`observe`, not raw ops and events, so a runner would need a raw socket
  layer of its own and would test the fixtures, not the SDK (the Rust runner already does that).
- [x] **Test server helper**: `DibsTestServer` in all four SDKs (.NET `Dibs.Testing`, Java, Python
  `dibs_lock.testing`, TypeScript `@mstransky/dibs-lock/testing`); each starts a private in-memory `dibsd`, tested, and the
  SDK suites use it. `AdvanceClock` is in all four (start the server with `--manual-clock`; `advanceClock` / `AdvanceClockAsync` /
  `advance_clock` ends a lease at once, tested). Java also has a JUnit 5 extension (`sdk/java/junit`, `DibsExtension`: a server per test class, `Dibs` and
  `DibsTestServer` as test parameters). Left: Testcontainers, and shipping the binary with the package.
- [x] **Java**: `dibs-jpa` (`sdk/java/jpa`: `@DibsScope`, `@DibsRoot`, `@DibsExempt`, `DibsKeys.keyOf`, and a Hibernate
  flush listener that applies `OPTIMISTIC_FORCE_INCREMENT` to the root when a child is added, changed or removed, once
  per transaction); tested on H2 (child-only edit, two edits, removal, stale writer refused, exempt field, root and
  child together). `mvn package` works: the client, `spring`, `junit` and `jpa` are four separate poms (Java 11). A
  child added on its own (sequence or `IDENTITY` ids) raises the root too. The Spring Data JPA sample is
  `examples/notes-api-spring`; `@Held` and the Boot starters are in `sdk/java/spring`, `starter` and `starter-test`.
- [x] **Publishing**: 0.6.0 is on PyPI, npm and NuGet and in the GitLab Package Registry for Java (0.5.0 went out by Trusted Publishing from CI; for 0.6.0 the shared runners were out of compute minutes, so the two npm packages were published by hand, without provenance); see the Registries item above.
- [x] **Examples**: the sidecar example (`examples/notes-sidecar-react-ts`) now has Python
  (`examples/notes-sidecar-python`, standard library) and Java (`examples/notes-sidecar-java`, JDK HTTP server)
  servers with the same API, each with a test that runs it against a real `dibsd` (and in the CI SDK jobs). The
  `advanced` parts (live view, urgency, promotion, queue) are in both too. The React screen is driven in a real browser
  against all three (`examples/notes-sidecar-react-ts/e2e`).

- **Java** — client (Java 11+, `AutoCloseable` `hold`), `dibs-jpa`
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

- **TypeScript** — ✅ Node client (`sdk/typescript`: hold, observe, status, guards, `retryConflicts`, `delegate`, testing helper, tests against a real `dibsd`). The browser-side presence helper (`src/presence.ts`, via the app
  backend's WebSocket; browsers never talk to dibsd directly) exists.
- **.NET** — ✅ client, ASP.NET middleware, analyzer, `Dibs.Testing` and the EF Core `SaveChangesInterceptor`
  (`DibsRootVersionInterceptor`, in `Dibs.EntityFrameworkCore`) that bumps the aggregate root version when any child entity changes.
- **Java** — ✅ client (`sdk/java`: hold, observe, status, guards, retry, `delegate`, tests against a real `dibsd`).
- **Python** — ✅ client (`sdk/python`, same surface, tests against a real `dibsd`). Agent access is via UTCP (see
  M2 #5), not an MCP server.

- **SDK conformance runners** (moved from M2): the .NET and Java runners play
  `conformance/*.ndjson` against `dibsd --dev --manual-clock`.
- **Fail closed (rule 10)** (moved from M2): an SDK-level test stops the server
  and expects `DibsUnavailable` on new `hold`s while reads keep working. It is
  client behaviour, so it can't be a server fixture.

*Done when:* each SDK has tests against a live `dibsd` for rules 1–9 and fail-closed behaviour. (The shared conformance
runner per SDK was decided against, see "To do for you".)

## M4.5 — Easy adoption: simpler than a soft lock

Goal: a team that would otherwise add `locked_by` / `locked_until` columns picks
Dibs instead, because it is no harder. A soft lock is two columns and an `if`;
Dibs must cost about the same to adopt and give more back (queue, presence,
agents, reasons). Items are in priority order. Items 1 and 2 are the core; 3
needs an ADR; 2 changes the protocol, so `docs/protocol.md` and the
conformance fixtures change in the same commit.

**Design rule for this milestone: it must be easier for an AI coding agent to
add Dibs than to add any other kind of lock.** Agents do most integration
work, so every item is judged by whether an agent gets it right on the first
try: one obvious way to do each thing, defaults that need no config, errors that
say what to do next, and a check that fails loudly when a step is missing.
Items 9-12 are the agent-specific work; 1-8 also count towards it.

1. **Web middleware is the product** ✅ (.NET: `sdk/dotnet/Dibs.AspNetCore`, sample `examples/notes-api-dotnet`, `integrate.md` section A; the M4 item, pulled forward and built
   before the other SDKs). One `AddDibs(...)` at startup and one
   `.WithDibs(key: "note/{id}")` per governed endpoint, nothing else.
   *Done when:* a sample API gains locking, `423` responses and `dibs` read
   blocks with at most one changed line per endpoint plus one startup line,
   and a reader can do it from `integrate.md` in under 15 minutes.
2. **Non-queueing "try" mode** ✅ (server, CLI, fixture `r13-try-mode-busy`;
   the middleware default is item 1) — `acquire {wait:false}` replies `owner` if the
   key is free, otherwise `busy{owner, expires_in_ms, queue_depth}` and does
   *not* enqueue (no claim, no token). The middleware uses it by default for UI
   saves and returns it as the `423` body; queueing is opt-in
   (`wait: true` or `.WithDibs(queue: true)`). CLI: `dibs acquire --no-wait`.
   *Done when:* a conformance fixture shows `busy` without a queue entry and
   no change to a later FIFO order; an agent given `busy` can pick another job;
   `status` after a `busy` shows no new waiter.
3. **Fail-open is an explicit, per-actor override** ✅ ([ADR 0009](decisions/0009-fail-open-per-actor.md); .NET `o.AllowWhenUnavailable(...)`, default refuse; the original per-route wording below was changed to per-actor on the user's call) — new ADR amending rule 10.
   Because the version check still guards every write (ADR 0003), a human edit
   screen may continue without Dibs, with a banner. Middleware option
   `onUnavailable: refuse | allow`; default `refuse` for agents and jobs,
   `allow` for UI routes. `allow` writes still carry the version check and are
   counted (`dibs_unavailable_allowed_total`).
   *Done when:* with `dibsd` stopped, a UI route saves (a stale write still
   gets `409`) and an agent route returns `503`; the choice is one setting per
   route and is tested in the sample API.
4. **Progressive disclosure in the SDKs and docs** ✅ (.NET README and `integrate.md` sections A, 3 and 3b). The default surface is
   `hold(key)` and `status(key)`. Token, ack, renew, window, class, urgency,
   delegate and observe are an "advanced" layer. Sensible defaults need no
   config: window 30 s, class `long`, urgency `normal`.
   *Done when:* the .NET README's first example uses only `hold`; a new reader
   can lock an endpoint without meeting the words *token*, *ack* or *urgency*;
   `integrate.md` introduces the queue only after the first working hold.
5. **Shadow mode** ✅ (.NET: `DibsMode.Shadow`, `DibsStats.WouldBlock`/`WouldQueue`, meter `Dibs.AspNetCore`) — the middleware runs acquire and release but never blocks;
   it logs and counts "would have been refused (owner alice)" and "would have
   queued behind 2". `AddDibs(o => o.Mode = Shadow)`.
   *Done when:* in the sample API, two concurrent edits to one record both
   succeed under shadow mode and the log and metrics show one would-have-blocked
   event; switching to enforcing mode needs no other code change.
6. **Make the version-check prerequisite smaller.**
   - Ship the EF Core `SaveChangesInterceptor` ✅ (`sdk/dotnet/Dibs.EntityFrameworkCore`, `integrate.md` 3c) and the JPA listener ✅ (`sdk/java/jpa`, `DibsRootVersionListener`; `RootVersionTest` edits only a child row and the root version still rises) early,
     since a child-row change that does not bump the root version is the usual
     trap. *Done when:* a test edits only a child row and still gets a `409` on
     a stale write.
   - **Advisory level** ✅ *decided against* ([ADR 0011](decisions/0011-no-advisory-level.md)): a hold without a version
     check would be a soft lock with a queue, and it would put correctness on Dibs. Shadow mode covers trying Dibs
     without risk. Not built.
   - **Offline reservations** ✅ (0.3, [ADR 0012](decisions/0012-offline-reservations.md)): a check-out for work done
     offline, with a server cap, a per-prefix total limit and the time left shown to waiters. In the core, `dibsd`, the CLI
     and all four SDKs (and their optional exposed API).
   - **Request for turn** ✅ (0.4, [ADR 0013](decisions/0013-request-for-turn.md)): a waiter asks the owner to go first
     (`request_turn`); the owner accepts with `delegate`, declines with `decline_turn` or stays silent and it lapses;
     administrators list open requests and `break` any hold, naming who is next. In the core, `dibsd`, the CLI, all four
     SDKs and the exposed API (`request-turn`, `decline`). Dibs never breaks on its own.
7. **One-command server** (🟡 the `Dockerfile` is built and checked: 3.6 MB image, `docker exec dibs dibs ping` and a host client work, state survives a restart through the `/data` volume. A first build takes about 6 minutes, so the under-a-minute *Done when* needs a published image and prebuilt binaries, which wait for M5 CI). `dibsd` with no flags runs single-node with sane
   defaults; a container image and prebuilt binaries (M5) put it one command
   away; cluster mode is an upgrade step, not the entry point.
   *Done when:* `docker run` of the image plus `dibs ping` works from a clean
   machine in under a minute, and `integrate.md` starts with that.
8. **"Dibs or a lock column?" page** ✅ — `docs/vs-soft-lock.md`: when a
   `locked_by` column is enough (one user per record, rare contention) and when
   Dibs earns its keep (agents, long edits, queues, presence, visible reasons),
   with a migration path from one to the other.
   *Done when:* it is linked from the README and `integrate.md`, and a fresh
   reader can decide in five minutes.
9. **Agent integration kit** (✅ `dibs scan` and `dibs init` work and are tested; the fresh-clone agent check passed on 2026-11-28 (`run.sh kit`, no Dibs docs, 2 of 2 valid runs); compiled snippets run in CI: 29 of them). `dibs init` and `dibs scan` for a repo an agent
   has just opened.
   - `dibs scan` lists write paths (HTTP handlers, ORM saves, job entry points)
     that look like governed records and proposes the key map from
     `integrate.md` as a file (`dibs-keys.md`), marking paths with no version
     check.
   - `dibs init` writes a short `AGENTS.md` / `CLAUDE.md` snippet and the
     `skills/dibs-integrate` skill into the user's repo, so every later agent
     session already knows the rules (key = aggregate root, keep the version
     check, use `hold`).
   - Copy-paste snippets for each supported framework are compiled and tested
     in CI, so an agent never copies code that does not build.
   *Done when:* in a fresh clone of the sample app, an agent that runs only
   `dibs init` and `dibs scan` and reads their output can add locking correctly
   without opening any other Dibs doc.
10. **Feedback inside the agent's own loop** (✅ Roslyn analyzer `DIBS001`-`003` shipped inside `dibs-lock-aspnetcore`, 9 tests, and the sample API fails `dotnet build` without `WithDibs` or its version check; the ESLint plugin `eslint-plugin-dibs-lock` shipped too, with the same three rules and a test on the sample servers; `dibs lint` shipped too: the same checks for any language and editor, one `file:line: warning` per route, and the tests lint every app under `examples/`). A Roslyn analyzer (and, later, an
    ESLint rule and an IDE-neutral `dibs lint`) that fails the build when a
    governed write endpoint has no `hold` or `WithDibs`, or writes without a
    version check, or ignores `lease.Lost`. Messages name the fix and link the
    doc line.
    *Done when:* removing the `WithDibs` line or the version check from the
    sample API fails `dotnet build` with a message an agent can act on, and
    restoring it passes.
11. **Errors an agent can act on** ✅ (every server error reply has `code`, `hint`, `doc`; the CLI prints the hint, .NET `DibsProtocolException.Hint`, middleware 423/503 bodies; the protocol and integrate error tables are generated from `crates/dibs-core/src/errors.rs` and a test fails on drift. The .NET middleware's two own codes are written in the C# source, not generated.). Every `error` reply and every SDK exception
    carries a stable `code`, a one-line `hint` ("another actor owns it; retry
    after `retry_after_ms` or use `wait:true`"), and the doc anchor. `423`/`409`
    bodies from the middleware include the same fields. CLI messages use the
    same text.
    *Done when:* each code in `conformance/errors*.ndjson` has a `hint`, a test
    fails if a new code is added without one, and the `integrate.md` error table
    is generated from the same source.
12. 🟡 **Agent adoption eval** — a repeatable benchmark: give a fresh agent the
    same small CRUD app and the same task ("make concurrent edits safe") three
    times, once each with Dibs, an advisory lock column and a database
    `SELECT ... FOR UPDATE` approach. It records success rate, steps, tokens and
    whether the result passes a hidden concurrency test. Run against each
    release; a drop is a regression.
    *Status:* the harness, hidden test and reference solutions are in
    `eval/agent-adoption/` (`docs/agent-eval.md`); the baseline fails and both
    references pass. The app runs as two instances on one SQLite file. A second scenario (`--scenario mixed`) plays a human, an agent and a job on one ticket. A third check covers appends that must wait (no client retry) and reports how well arrival order is kept. One trial per arm has run (all pass; Dibs took 15 turns and $0.31 against 8 and $0.16 for a version check), so the pass-rate check is open.
    *Done when:* the Dibs path is at least as likely to pass first try as the
    other two and uses no more steps; results are checked in under
    `docs/agent-eval.md` with the prompt and app so anyone can rerun it.

## M5 — operate

- **Monitoring interface.** *Started ✅:* `--admin-listen` with `/healthz`,
  `/readyz`, `/metrics` (queue depth, grants, ends by reason, connections,
  Raft role/term/lag) and `/debug/keys`, see protocol.md "Admin listener";
  tests in `crates/dibsd/tests/admin.rs` (queue depth rises and falls;
  `/readyz` is 503 on a node with no leader). Tick lag and snapshot
  age/duration (single node) are done. JSON audit log: `--audit-log`, see
  protocol.md "Audit log" (tests in `admin.rs` and `cluster.rs`). Cut-in time per key, snapshot age and duration on a
  cluster node, and fail-closed time (`no_leader_seconds_total`, with an alert) are done (2026-11-29, tests in
  `catchup.rs`). *Dropped:* the version-conflict rate reported by SDKs (it would need a new protocol op and puts the
  caller's own correctness data on Dibs; ADR 0003; an app counts its own conflicts). Done (2026-11-28): the Grafana dashboard and alert rules in `deploy/`, a systemd unit and a single-node Helm chart. Original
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
- Windows Service mode (`dibsd-service install`, `windows-service` crate). *Written (2026-11-29):* a wrapper binary
  (`crates/dibsd/src/bin/dibsd-service.rs`, since `dibsd` forbids unsafe) runs `dibsd.exe` as a child, logs to a file
  (no Event Log), restarts it on failure; `scripts/windows-service-smoke.ps1` is the check. *Smoke test ✅ (2026-11-29, Windows 11, as
  Administrator):* install, start, state kept across stop and start, `dibsd` killed and started again, uninstall. *Still
  open:* a reboot brings it back on Windows Server (not run yet).
- Container image (`FROM scratch`), systemd unit, Helm chart.

## M6 — hardening: performance, stress, security

Goal: find the limits and the breakage before users do. Each item has a
"Done when" and, where it makes sense, runs in CI (short form) and nightly
(long form). Results go in `docs/perf.md` and `docs/security.md`.

**Carried over from M3:** snapshot streaming, Jepsen with snapshots on and
linearizable reads, simultaneous-owner check in the 20-way test (see M3).

**Performance**
- **Measure on Hetzner Cloud (production-like).** Every number so far is from one Windows laptop over loopback
  (i7-1185G7, 32 GB, NVMe). Run the same `dibs-bench` on real servers: three `dibsd` nodes in one location, a fourth
  server as the load generator on the private network, so there are real network round trips and the cloud disk's real
  flush time. Cases: one node; three nodes durable and `--no-flush`; 1/20/200 clients; hot key and many keys; a
  leader kill under load for the failover time. Record the server type, CPU, RAM, disk and region next to each table
  in `docs/performance.md`, and update the numbers in `docs/how-dibs-works.html`. Needs an API token for a project the
  user creates for this (revoked afterwards), and the servers are deleted when the run ends (a few euros).
  *Done when:* `docs/performance.md` has a Hetzner table beside the laptop one, with the machine named.
  *Measured (2026-11-29):* three cpx22 nodes plus a cpx32 load generator in fsn1, durable, 1/20/200 clients, with CPU,
  RSS and disk per node and up to about 820,000 held claims (table in `docs/performance.md`); servers deleted after.
  `--no-flush` and a second durable run measured too, numbers in `docs/how-dibs-works.html` updated. *arm64 round
  (2026-11-29):* three cax11 nodes plus a cax21 load generator, the full test suite on arm64, durable and `--no-flush`, CPU,
  RSS and disk per node, and the leader kill under load (longest write gap 1.31, 1.54 and 2.34 s); servers deleted after.
  *Still open:* one node, 2000 clients on real servers, an open-loop run, a leader kill with a client that follows the hint. cpx21 was retired in the EU, so the sizes differ from the first plan.
- **Leader stalls under a large state (found on Hetzner)** ✅. `build_snapshot` held the state-machine lock while it
  serialized, copied and fsynced (814 ms stall, `not_leader`, at 500k claims). Now only the engine clone is under the
  lock; at 1.3M claims the worst stall is 172 ms and there was no leader change (`docs/performance.md`). *Snapshot interval ✅
  (2026-11-29):* it used to be every 5,000 entries however big the state was (about 125 MB/s of disk writes at 16k
  claims/s on a 100 MB state). A node now snapshots after the larger of `--snapshot-every` and twice its record count
  (`snapshot_by_size`, Raft's own count is off), so the disk cost per entry stays about constant
  (`a_larger_state_is_snapshotted_less_often_than_the_count_alone_says`). *Snapshot clone ✅ (2026-11-29):* the records
  are 256 shards that a snapshot shares whole, so the clone under the lock is 0.5 ms at 100,000 claims and 13.5 ms at
  1,000,000 (it was 17.8 and 190). *Still open:* the receiver of a snapshot buffers all of it in memory.
- Latency and throughput baselines: p50/p99/p999 per op, 1/20/200/2000
  clients, hot key vs many keys, single node and 3 nodes (flush and
  `--no-flush`), loopback and real network. Compare against the 2 s failover
  target and the cut-in budget. *Done when:* a repeatable `cargo run` bench
  prints a table and a regression of more than 20% fails CI.
  *Started:* `crates/dibs-bench` (single node, loopback, 1/20/200 clients, hot key and many keys) and the
  baseline in [performance.md](performance.md), 3 nodes with and without `--no-flush`, and `--check` (a run fails on a
  regression of more than 20%). *CI:* `.gitlab-ci.yml` has a scheduled bench job that records its numbers (no gate until a baseline from a fixed runner exists; it has not run yet). *Still open:* a real network, 2000 clients, snapshot pauses,
  tick cost with many keys (the tick is fixed: it was 20 ms of every 50 at 100k claims, now 0; the snapshot
  `clone` of 18 ms at 100k claims (35 ms before records were shared with the snapshot) and the once-a-second sweep of 17 ms remain, see performance.md).
- **Hot key fan-out (decision needed).** Each hand-off sends `ended`, `granted` and `queue_changed` to every
  waiter and `queue_changed` carries the whole queue, so the cost per hand-off grows with the square of the line:
  79 cycles/s with 200 waiters against 6,360 with one client. Capping `queue` in the event at 20 entries
  (`depth` stays the full count) gave about 3x at 200 waiters; see performance.md. It changes the protocol.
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
  *Started ✅:* a Raft journal cut at every byte opens cleanly and keeps only whole records (`a_journal_cut_at_every_byte_opens_cleanly`). *Fixed (fail closed):* an existing snapshot that cannot be read stops `dibsd` with exit 2 (it used to start empty with the fencing tokens back at 1); removing the file is the operator's explicit way out (`a_damaged_snapshot_stops_the_server_until_removed`). *Soak ✅ (single node):* `dibs-soak` (`crates/dibs-bench/src/soak.rs`) runs 16 workers over 50 keys plus a hot key against `dibsd --data`, kills it hard on a schedule and restarts it; it fails on two owners of a key, a token going down within a life, the first token after a restart not above every token issued before the kill (it fails when `TOKEN_SKIP_ON_RESTORE` is 0), anything still owned or queued once the load stops, or memory growth (last third over 1.5x + 20 MB of the middle third). A 40 s run with 8 kills: about 78,000 cycles, 11 MB flat, snapshot 5-7 KB, 0 violations. The scheduled `soak` job has not run on GitLab. It also shows what a restart does: the snapshot can bring back an older owner of a key with its older token (the documented loss of the tail), so tokens are compared per key only within one life. *Cluster soak ✅:* `dibs-soak --cluster 3` kills the nodes in turn (the leader too), keeps each down for `--down-secs` while the load goes on and starts it again; workers follow the leader. Beyond the single-node checks, tokens must only rise for the whole run (nothing acknowledged is lost), every node must be idle at the end (a node that was down catches up), and the largest data directory must stay flat (last third within 1.25x + 0.5 MB of the middle third, so the journal stays inside the snapshot bound; with `--snapshot-every 10000000` it fails, 7 MB growing to 10 MB). A 45 s run with 3 kills: 23,000 cycles, data 220-300 KB, 0 violations. The scheduled `soak` job runs both modes for 10 minutes each. *Snapshot install ✅:* `dibs_raft_snapshots_installed_total` counts snapshots a node received from the leader; `a_follower_that_fell_behind_the_purged_log_installs_a_snapshot` (`crates/dibsd/tests/catchup.rs`) stops a follower, writes past the purged log and sees it install one and hold the latest claim, and `dibs-soak --cluster` prints the count per node (a 40 s run with 3 kills: `[3, 2, 1]`). Speed unchanged (one increment per install, nothing on the request path). *Disk faults ✅:* `LogStore::inject` (`Fault::DiskFull` writes part of a record then fails, `Fault::SyncFails`) drives three tests in `durability.rs`: a write that hits a failing disk is never acknowledged, the node takes no further writes, and after a restart every acknowledged claim is there and the journal takes writes again. Found and fixed: nothing stopped a node whose Raft core had stopped on a storage error, so it stayed up answering `ping` and `/healthz`; `dibsd` now exits with code 2 (`stop_when_raft_stops`). `tests/disk_fault.rs` (built with `--features fault-injection`, which CI uses; a `fault` file in the data directory fails the disk) checks that a leader with a full disk and a follower with a failing fsync exit, the others keep the acknowledged claims and a leader, and the node catches up after a restart (without the exit the tests fail). A failed single-node snapshot write is counted, keeps the old snapshot, does not stop the server and is retried (`a_failed_snapshot_write_is_counted_and_keeps_the_old_snapshot`). *Not shown:* a days-long run; a real full disk (the faults are injected). *Slow and half-open peers ✅:* `crates/dibs-raft/tests/peers.rs`. A third member that accepts and never answers, or resets every connection, does not slow the other two (30 writes, each under 1 s; this held before and stays as a guard). Found and fixed: the peer listener waited for ever on a connection that went quiet and for ever on a peer that stopped reading its answers, so a peer that vanished without a FIN left a task and a socket behind on every reconnect. It now closes a connection idle for 60 s (a live peer just reconnects) and gives up on an answer it cannot write in 2 s; both tests fail without it. Speed unchanged (three nodes, `--no-flush`: 9,988 cycles/s at 20 clients, p50 838 µs, against 10,708 and 804 in `docs/performance.md`). *Partitions over real TCP ✅:* `crates/dibs-raft/tests/partitions.rs` runs three nodes on localhost sockets with `LinkFaults` (`TcpNetwork::with_faults`, for tests only), which makes a directed link drop what crosses it so the caller waits out its 2 s timeout, as on a real network. A leader alone in a minority acknowledges nothing and the other two elect one and go on; after healing all three agree and the write that was never acknowledged is gone. A node that cannot hear does not unseat the leader or push the term up, a node that cannot answer does not stop the others, and a leader that cannot be heard gives way. Three seeds of random one-way and two-way cuts under four writers (about 4,000 acknowledged writes each): every acknowledged write is on all three nodes and the nodes agree on every key. With the cut ignored the two split tests fail. No change to the request path. *Peer line cap ✅:* a peer message is read with a bound (256 MiB, since a snapshot is one line; the shared-secret line 4 KiB) and a longer line closes the connection, on the listener and on the reply a node reads back (`peers.rs`: an endless line is cut off, a 512 KiB message is still answered; both cap tests fail without the cap). *Cluster soak with link cuts ✅:* `dibs-soak --cluster 3 --partition-every N --cut-secs M` (needs a `dibsd` built with `--features fault-injection`; it refuses a normal build, found through the `dibs_fault_injection` gauge) cuts one node off in turn (both directions, only its sends, only what it hears), never together with a kill, and after each cut the cluster must take writes again within 15 s; the existing checks (no two owners, tokens only rise, idle end state, flat data) run through it. A 40 s run with 5 cuts and a kill: 12,000 cycles, 0 violations. *Clock steps ✅:* server time is the wall clock read once and advanced by the monotonic clock (`now_ms` in `dibsd`; a single node and a cluster leader used the raw wall clock, so a backward NTP step stretched every lease and froze a cluster's time until it caught up); a step of the system clock now changes nothing (ADR 0002). *Slow disks ✅:* `Fault::Slow` (150 ms on every journal write, `fault` file `slow` in a `fault-injection` build) and `dibs-soak --cluster 3 --partition-every N --slow-disks` add it to the rotation; a 75 s run with 14 cuts (3 of them slow disks) and a kill: 24,000 cycles, 0 violations. *Still open:* a days-long run. *Partitions between real `dibsd` processes ✅:* with `--features fault-injection` a `cut` file in a node's data directory lists node ids whose messages from this node are dropped (`cut_watch`, over `LinkFaults`); `crates/dibsd/tests/partition.rs` cuts the leader off from the other two in both directions: the two elect a leader and take claims, the isolated leader acknowledges nothing, and after the files are emptied there is one leader, all three hold the same claims, the unacknowledged one is on none, and the cluster takes writes again. With the cut disabled the test fails. Not in a normal build, so no change to the request path or the binary.
- Client abuse: slow readers (backpressure on event queues), connection
  floods, reconnect storms after a failover (done: `crates/dibsd/tests/storm.rs`, 1,500 clients drop and return
  together; closing a connection now costs what it holds, not a scan of every key: 4,000 dropped connections forgotten in
  0.19 s instead of 0.46 s and growing with the square), oversized lines, malformed JSON,
  fuzzing the protocol parser and `Command` decoding.
- Property tests on `dibs-core` (random command sequences keep the rules:
  one owner, FIFO, no token reuse), with model-based comparison.
  *Started ✅:* `crates/dibs-core/src/random.rs`, seeded and dependency-free (a failure prints the seed and step):
  200 sequences of 600 commands over 3 keys and 5 actors, with an invariant check after every command (unique live
  tokens, no token live after it ended, no waiters without an owner, `seq` rising, queue within `max_queue`, nothing
  past its lease after a tick) and grants in arrival order when cut-in, aging, delegation and reprioritizing are off.
  A twin engine that is reloaded from JSON before every tick must give identical replies, events and final state, which
  checks the `next_due` bound against a full scan (a planted bug in it fails both tests). *Model ✅:* in the plain-FIFO runs a
  second, much simpler implementation (`Model` in `random.rs`: one owner and one line per key, expiry at a tick) predicts every
  reply and the owner and line of every key after every command (a planted bug that stops a retried acquire from
  extending the lease fails at seed 0). *Urgency and cut-in ✅:* the model also covers high-urgency acquires (ahead of normal waiters, in arrival order) and
  short work cutting in while the key's budget lasts (spent by the cut-in owner's time held, reset when the first waiter is
  served or the line empties), including the position in every `queued` reply (two more test runs; a model with cut-in
  switched off, or one that never spends the budget, fails at seed 0). *Aging and policies ✅:* waiters that age to high urgency (live, and the flag a tick or a
  policy change sets, which stays if the limit is raised) and a `k/` policy for the cut-in cap and the age limit coming
  and going (a model without live aging, with policies ignored, or without the kept flag each fail). *Delegation and viewers ✅:* the model also
  covers delegating to a waiter (the delegator is suspended, does not expire, and gets the key back), and observers
  (a lease, renew, leave, expiry at a tick, never counted in the line); a model that drops the delegator, or counts
  viewers in the line, is caught by some seed.

**Security**
- Auth on connect (the v1 item in protocol.md): token or mTLS, per-actor
  identity bound to the connection so `actor` cannot be spoofed; TLS for
  clients and between Raft peers; authorization per key prefix.
  *Secrets ✅:* `--auth-file` (secret, name, key prefixes), `actor.id` bound to the name, `forbidden` outside the
  prefixes, `--peer-secret-file` for the peer port (tests: `crates/dibsd/tests/auth.rs`,
  `crates/dibs-raft/tests/tcp.rs`). *TLS ✅:* `--tls-cert`/`--tls-key` (and `--tls-client-ca` for client certificates) on the
  client port, `--peer-tls-*` for mutual TLS between nodes (`crates/dibsd/tests/tls.rs`: encrypted, plain client refused,
  wrong CA refused, a 3-node cluster over TLS, a node from another CA kept out, bad files stop startup). *Clients ✅:* the CLI and all four SDKs send the secret first on every
  connection and speak TLS (tests in each: right secret, wrong or no secret, `forbidden` outside the prefix, trusted
  CA, untrusted CA, plain client against TLS). *Tokens ✅:* `renew`, `release`, `leave` and `delegate` need a token issued to the caller's name (`forbidden` otherwise). *Reload ✅:* `--tls-reload-secs` (default 30) and SIGHUP
  load a replaced certificate, key or CA without a restart for the client port and the peer port (`crates/dibsd/tests/tls.rs`). *Checked 2026-11-23:* the `Dockerfile` (musl, `ring`) builds with TLS and reload in it (6.5 MB image, `dibs ping` works, a bad `--tls-cert` exits 2), and the Windows build is what this is developed on. *Still open:* the same checks in GitLab CI.
- Threat model in `docs/security.md` ✅ (written; each row is tested or an accepted risk). Peer port authenticated
  (shared secret or mTLS), never exposed.
- Limits and resource guards: max line size, max keys per `status_many`,
  max queue, per-connection rate and subscription limits, idle timeouts.
  *Started ✅:* `--max-line-bytes`, `--max-status-keys`, `--max-subscriptions`, `--max-window-ms` and
  `--idle-timeout-ms` (see protocol.md "Limits"; tests in `crates/dibsd/tests/limits.rs`). A seeded mutation test
  sends 3,000 garbage, truncated and type-mutated requests and checks that every one gets a JSON answer and the server
  lives; it found a panic (`window_ms` of `u64::MAX` overflowed `now + window_ms`, which in a cluster would have
  stopped every node on one command), fixed by the window cap and saturating arithmetic. *Slow readers ✅:* `--max-outbound-bytes` (default 16 MiB per connection) closes a client that stopped
  reading; the test shows the server holding 8.7 MB for a stalled client without it. *Connection cap and rate ✅:* `--max-connections` (default 10000), `--max-connections-per-ip`,
  `--max-requests-per-sec` with `--request-burst` (a refused request is not run, `retry_after_ms` says when to resend). *SDK backoff ✅:* all four SDKs wait
  `retry_after_ms` and resend a `rate_limited` request (within 10 s), and after a `too_many_connections` close they do not dial
  again for 0.1 s doubling to 5 s (jittered); the CLI waits and resends on `rate_limited` too. *Fuzzing ✅:* `fuzz/` has three `cargo fuzz` targets (`commands`, `snapshot`, `auth_file`; see `fuzz/README.md`), run on the schedule; each ran clean for 1–2 minutes on first use.
- Dependency and supply-chain checks in CI (`cargo audit` ✅, `cargo deny` ✅: `deny.toml` allows permissive licences
  and crates.io only, passes for the workspace and `fuzz/`; the scheduled `deny` job has not run on GitLab),
  fuzz targets (done), no `unsafe` ✅ (`#![forbid(unsafe_code)]` in every crate, so a new one fails the build); an external
  review before the first public release.
  *Done when:* an unauthenticated client can do nothing but fail; the fuzz
  targets run clean for a fixed budget; the threat model has a test or an
  explicit accepted risk for each item.

## Candidates for 0.6 (engine changes, need a decision)

All of these change what the replicated state machine does, so each needs the Raft-compatibility question answered first
(an old follower cannot apply a new log entry, and a rolling upgrade or a downgrade must stay safe). None is started.

- **Server-side `acquire_many`** is built (0.6, ADR 0014) and the four SDKs use it in `holdAll`, with the one-by-one path
  as the fallback. Measured on three fsync nodes it makes a set of 8 about 1.8 times faster, not as fast as one hold, because
  the N acks and N releases are still one write each (see [performance.md](performance.md)). Open: a batched ack and a
  batched release (`renew_many`, `release_many`), which would need the same capability check.
- **Renew with `reacquire`.** If the claim is gone but the key is free, grant it again to the same actor in one step and say
  so; otherwise answer lost. Today a client does it in two calls and can lose the race between them.
- **A reason when a claim is gone.** `unknown_token` with `reason` (`expired`, `released`, `broken`, `not_acked`) and `by`,
  from a small bounded memory of recently ended claims. The memory must be in the snapshot and deterministic.
- **`break` with `actor` and `reason`.** Recorded as `by_actor` next to the authenticated client and sent in `ended`, so an
  audit names the person when one backend holds the credential. Changes the log entry.
- **One event stream for several keys.** `watch` on a list of keys on one connection, `ended` with `actor`, `reason` and
  `by`, and an event for taking a free key. Changes the event shape.
- **Grace after a restart.** `--restart-grace-ms` (default 0) extends plain leases by the outage length up to a cap after a
  restart with `--data` or a leader change. Time must stay leader-driven (ADR 0002).
- **A secret apart from the fencing number.** `claim_id` in `status`, the secret `token` only in the reply to the owner.
  Today readers must be trusted or `--auth-file` used (see [security.md](security.md)).

## Before going public

1. Done for 0.4.0, 0.5.0 and 0.6.0: the tag pipelines and the publish jobs ran, and the `release-assets` and `release` jobs made the 0.6.0 release page.
2. Ask for the external security review and the days-long chaos run; record the result or the accepted risks.
3. Review the docs against what really works: every command in the quick start and README, on a clean machine.
4. Final registry names: done, `dibs-lock` ([ADR 0005](decisions/0005-naming-and-registry-ids.md)); register them.
5. Set the GitLab project description and topics, enable Pages, add the pipeline schedules (text ready in
   [going-public.md](going-public.md)).
6. Say plainly what is not proven (no production use, no external review, one maintainer) on the first screen. Done:
   the README "Status" section.
7. Then go public: mirror, registries, launch posts (drafts in [going-public.md](going-public.md)). Claims stay as in [performance.md](performance.md): numbers with
   hardware and spread, never "production-ready", "faster than Redis" or MCP support.
8. Release version: **0.2.0** for every package (decided 2026-12-01), tagged `v0.2.0` on the final commit. The `v0.1.1` tag
   predates the Central profile and the new group id, so it is not used for publishing. `v*` must be a protected tag, or the
   publish jobs cannot read the protected CI variables.
