# Changelog

Versions are git tags. Until 1.0 the wire protocol (`docs/protocol.md`) and the SDK APIs may still change; every change
to the protocol is listed here.

## 0.6.1 (2026-12-17)

- Helm chart: the default image tag is `v` plus the chart's `appVersion`. The published image tags carry the `v`
  (`v0.6.0`), so with 0.6.0 a plain `helm install` asked for `0.6.0` and failed with `ImagePullBackOff`; with 0.6.0 pass
  `--set image.tag=v0.6.0`. The container registry is now public (anonymous pull). No change to the server, the protocol or
  the SDK code; the packages are rebuilt with the new version number only.

## 0.6.0 (2026-12-17)

- Protocol: new op `acquire_many` takes up to 32 keys in one replicated step, all or nothing, never queueing (ADR 0014).
  Reply `owners` or `busy_many` (every blocker). In a cluster the leader proposes it only while every other member has
  said it can apply it (a new peer request, `Caps`), so during a rolling upgrade it answers `bad_request` ("not available
  yet") until the last node is upgraded; there is no flag to set. `--disable-acquire-many` turns it off on a node. All four SDKs
  use it in `holdAll` / `guardAll` and fall back to one `acquire` per key on `bad_request`. **Going back to 0.5 or older** after the op was used needs
  the log purged first; see "Upgrading a cluster" in `docs/deploy.md`.
- SDKs: `holdAll` known limit: which keys count as "borrowed" (held by the same actor through another client) is read
  just before the call, so a change in that gap can make an undo release or keep the wrong hold. The reply does not say
  which tokens are new; a flag for it would be a protocol change (`docs/sdk-spec.md`).
- Protocol: a new op `break_owner` (`key`, `token`, `then?`) ends the hold only if `token` is the owner's. A different owner
  (or none) answers `unknown_token` and nothing is ended, so a retry of a break whose reply was lost cannot end the next
  owner's hold (ADR 0015, item 1). `break` is unchanged. It is a separate op, not a field on `break`, so a node that
  does not know it answers an unknown op instead of ignoring the guard. In a cluster the leader accepts it only while
  every member reports the new `break_guard` feature, else `bad_request` ("not available yet"); the check is repeated
  just before the entry is proposed. `dibs break KEY --token T`. The audit `broken` line shows the token.
- Fixed (engine): a lease taken by `acquire_many` did not lower the engine's next-due time, so after an idle spell the
  tick could skip it and the lease outlived its `expires_at` (on a restored node too). It now ends on time.
- Performance: no change against 0.5.0 within the noise of the laptop runs (many-keys, 1 and 20 clients: +1.3% and
  +12.8% ops/s; hot-key: +8.2% and +2.5%; snapshot 32.2 MB at 100,000 keys on both; `dibsd` binary +1.8%). See
  `docs/performance.md`, "0.5.0 against 0.6".
- Cluster: nodes compare a fingerprint of their engine settings and their clocks every 2 s (the same peer request that
  carries `Caps`). New gauges `dibs_peer_config_mismatches` and `dibs_peer_clock_skew_ms`, and a log line when a node
  differs or the clocks pass 1 s apart. Report only: nothing is refused (ADR 0015, items 2 and 3). `docs/deploy.md`
  says to run NTP and to start every node with the same flags.
- Fixed (server): the schedule of the cleanup that drops idle per-key event streams was not saved in a snapshot, so a
  restored node cleaned up at other moments than one that kept running, and a key's event `seq` could differ between
  nodes (a watcher resuming after a failover could then get a spurious `gap`). The schedule is now part of the snapshot
  (ADR 0015, item 4). A snapshot from an older build loads as before.
- Fixed (server): the Raft log loader treated any last line it could not parse as a crash tear and cut it off, even a
  complete line (one that ends in a newline). Such a line may be an acknowledged entry from a newer version, so the node
  now refuses to start with an error that names the problem when the line is JSON or valid records follow it. A last
  line without a newline, or a whole last line that is not JSON (zeroed blocks after a power cut), is cut off as a tear.

## 0.5.0 (2026-12-11)

- SDKs: `holdAll` / `guardAll` (Java), `hold_all` / `guard_all` (Python), `holdAll` (TypeScript) and `HoldAllAsync` (.NET) take
  up to 32 keys in sorted order without queueing, and give them all back if one is busy; the error names every blocker
  (`BusyAll`). Client code only: no protocol or server change, not atomic (see `docs/sdk-spec.md`). The call never releases
  a key it did not take itself (one the caller, or the same actor on another connection, already held); the `queue` option is
  ignored; a claim still waiting in line does not count as held.
- SDKs: `lease.detach()` stops a lease's heartbeat and returns its token, and `renew(key, token)` is the heartbeat from a stored
  key and token (Java, Python, TypeScript, .NET). With it a restarted or load-balanced backend keeps a plain lease without
  `--data` or a reservation. Client code only. Docs: how readers, shared credentials and requests without a queue behave.
- Fixed (engine): a request for turn now lapses at its own time even when the last tick looked far ahead (`next_due` is
  lowered to the request's expiry); and a caller that passes an older time can no longer move a lease's end back, because
  `apply` uses the clamped clock for the command (ADR 0002). Two regression tests; no protocol change.
- Fixed (server): a client turned away at `--max-connections` that had already sent a request could get a reset instead of
  the `too_many_connections` line (the close came with its bytes unread). The server now reads for up to 200 ms, or until
  the client closes, before it drops the socket. Java SDK: a request that loses that race reports the connection limit,
  not "connection lost", and a request added as the reader ends fails at once instead of waiting 10 s. Tests in
  `limits.rs` and `DibsTest`. No protocol change.
- SDKs: `hold` with the queue off (`queue: false`) now throws busy when the same actor already waits in line for that key
  (rule 1 answers `queued`); before, it went on to wait. This is what lets `holdAll` stay non-waiting. All four SDKs.

## 0.4.0 (2026-12-05)

Request for turn ([ADR 0013](docs/decisions/0013-request-for-turn.md)). A waiter can ask the owner to go first; the owner
accepts, declines or stays silent; an administrator can see open requests and break any hold. Dibs never breaks on its own.

- Protocol additions (see `docs/protocol.md`): the ops `request_turn`, `decline_turn` and `requests` (needs `+break`);
  `break` now also ends a plain lease and takes `then` to name who goes next; the events `turn_requested` and
  `turn_declined`; `granted.request` (the request an accepted `delegate` answered) and `why: admin`; the options
  `--request-ttl-ms`, `--request-gap-ms` and `--max-reason-bytes`; audit, metrics and event routing for all of it.
- Exposed HTTP API (mode `all`): `POST /request-turn` and `POST /leases/{id}/decline`, in all four adapters.
  `break` and `requests` are not exposed.
- SDKs: `requestTurn`, `declineTurn`, `requests` and `break(key, then)` in TypeScript, Python, Java and .NET.
- CLI: `dibs request`, `decline`, `requests` and `break --then`.
- Fixed: after an outage longer than `resume_gap_ms`, `resume` moved the end of plain leases on a record that had an open
  request; it now moves only reservations and open requests.
- `request_turn` also refuses an actor id longer than `--max-key-bytes` (`limit_exceeded`).
- Docs: how Dibs works (section 8b), the "Request for turn" tab in A day with Dibs, integrate, quickstart, security, deploy.
- Published 2026-12-08, by Trusted Publishing from CI (no stored tokens): PyPI `dibs-lock`; npm `@mstransky/dibs-lock` and
  `eslint-plugin-dibs-lock` (with provenance); NuGet `dibs-lock`, `-testing`, `-aspnetcore`, `-efcore`, `-analyzers`. The seven
  Java modules (`dibs-client`, `-jpa`, `-spring`, `-junit`, `-testcontainers`, `-spring-boot-starter`, `-spring-boot-starter-test`)
  are in the GitLab Package Registry, readable without a login (repository URL in `sdk/java/README.md`); Maven Central has 0.2.0 only.
  Each was installed from its registry into an empty project and ran a hold, a waiter and a release.

## 0.3.0 (2026-12-05)

Offline reservations ([ADR 0012](docs/decisions/0012-offline-reservations.md)). Opt-in: nothing changes for a caller that
never reserves, and the one-line guards are untouched.

- Protocol additions (see `docs/protocol.md`): the ops `reserve`, `extend` and `break`; the `reserved` event; the end
  reason `broken`; the error codes `not_reserved` and `reserved`; `reserve_max_total_ms` in `set_policy`; reservation and
  time left in `status`, `queue` and `observe`. Nothing was removed.
- `dibsd`: auth-file capabilities `+reserve` and `+break`; limits `reserve_max_ms` (12 h per grant) and
  `reserve_max_total_ms` (7 days from the first grant). Reservations are replicated and saved; `reserve` and `extend`
  are refused without `--data`, `--dev` or a cluster. Time stops while nobody serves.
- CLI: `dibs reserve`, `dibs extend`, `dibs break`.
- All four SDKs: `lease.reserve`, `extend`, `release` from a stored token, `break`, `reservation`, and `setPolicy`
  with a total limit. The optional exposed HTTP API serves them too (`break` is not exposed).
- A reservation cannot be delegated.
- Docs and examples: a section on reservations in `how-dibs-works.html` (with the `broken` end reason and the CLI rows), a
  step in the quick start, notes in `README.md`, `design.md` (rule 6) and `for-agents.md`, and the new runnable example
  `examples/offline-reservation-python`.

## 0.2.1 (2026-12-04)

Packaging only: no change to the server, the protocol or any SDK behaviour.

- The pages on PyPI, npm and NuGet now link to the documentation, the source, the issue tracker and the changelog (project
  URLs in `pyproject.toml`, `repository`/`homepage`/`bugs` in both `package.json` files, project and repository URLs in the
  .NET packages). They also carry keywords and an author.
- The SDK READMEs use absolute links, so "How this SDK works inside" and the `docs/` references work on the registry pages,
  and each README starts with a line of links.
- The .NET packages carry a readme and a description each.
- All SDK packages are 0.2.1. `dibsd` and the Rust crates stay 0.2.0.

## 0.2.0 (2026-12-04)

- Protocol additions (see `docs/protocol.md`): the error codes `limit_exceeded` and `intent_refused`; `intent` on
  `queue_changed` entries; a `refuse_behind` field in `set_policy` policies. All are new, nothing was removed.
- Optional refusal behind a declared intent: `--refuse-behind delete` (or a per-prefix policy) answers a new `acquire`
  with `intent_refused` while a claim ahead declared that intent. Off by default.
- Security audit fixes (an AI-assisted audit, not an external review):
  - `set_policy` is limited to the caller's own key prefixes when `--auth-file` is used.
  - The first outcome for an idempotency key stands; another client's `release` can no longer replace it.
  - Caps on key, actor and list sizes and on record, viewer and outcome counts (`--max-key-bytes`, `--max-list-entries`,
    `--max-viewers`, `--max-records`, `--max-outcomes`). A `release` is never refused.
  - A connection that sends no request (or does not authenticate) is closed after `--first-request-timeout-ms`
    (default 15000). The accept loop pauses after an accept error. Secret comparison is length-safe.
- Docs: a Configuration section in `docs/deploy.md`; sections on IDs, deleted objects and limits in the "How Dibs works"
  page.
- All packages are 0.2.0 (`dibs-cli` keeps its own number, 0.2.1).

## 0.1.1 (2026-11-29)

- Container image for linux/amd64 and linux/arm64 (`FROM scratch`, about 9 MB, runs as an unprivileged user), published
  as one multi-platform tag on tags.
- Windows build and a Windows service (`dibsd-service`) that restarts `dibsd`; a smoke test runs on tags.
- Helm chart fixed: it passed `--listen=ADDR`, which `dibsd` rejects, so the pod crash-looped. Tried on k3s.
- `dibsd` listens with a queue of 4,096 connections, so 2,000 clients connecting at once are no longer dropped.
- Tests: the random-sequence model now covers delegation and viewers; an arm64 test job.
- Maven: every Java module deploys, in dependency order.
- Docs: the animated overview and an "Add it to your code" section in the README, ADR 0011 (no advisory level), and the
  second round of measurements on real servers (`docs/performance.md`: leader stall, leader kill, 2,000 clients, a
  one-hour soak).

## 0.1.0 (2026-11-28)

First tagged version: the in-memory engine with FIFO queues, delegation, viewers and urgency, `dibsd` as a single node
or a three-node Raft cluster, TLS and auth, metrics, the `dibs` command line, SDKs for .NET, Java, Python and
TypeScript, and the documentation.
