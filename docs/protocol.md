# Wire protocol (v0)

Newline-delimited JSON over TCP (`TCP_NODELAY`). One request per line; each
carries an `id` the reply echoes. Events have no `id` and an `event` field.
Every event carries `seq`, strictly increasing per key (it can skip values and
never goes backwards, including across idle periods).
A reply is always written before the events it caused.

## Requests

| `op` | Fields | Reply `result` |
|---|---|---|
| `acquire` | `key`, `actor{id,kind,principal?}`, `window_ms`, `class?` (`short`/`long`, default `long`), `urgency?` (`normal`/`high`, default `normal`), `intent?` (string[]), `wait?` (default `true`) | `owner{token,expires_at}` · `queued{token,position}` · `busy{owner,expires_in_ms,queue_depth}` (only with `wait:false`) · `error` |
| `acquire_many` | `keys` (1 to 32), `actor{id,kind,principal?}`, `window_ms`, `class?`, `urgency?`, `intent?` | `owners{owners:[{key,token,expires_at}]}` (sorted by key) · `busy_many{blockers:[{key,owner,expires_in_ms,queue_depth}]}` · `error` |
| `renew` | `key`, `token` | `owner{token,expires_at}` · `queued{token,position}` · `viewer{token,expires_at}` · `ok` (suspended delegator) · `error` |
| `reprioritize` | `key`, `token` (a waiter), `urgency`, `actor{id,kind,principal?}` (who asks) | `ok` · `error` (`not_queued`) |
| `set_policy` | `prefix`, `policy?` (`{cutin_cap_ms?, age_to_high_ms?, refuse_behind?, reserve_max_total_ms?}`; absent/`null` removes) | `ok` |
| `release` | `key`, `token`, `change?{version,fields[]}`, `idempotency_key?` | `ok` |
| `leave` | `key`, `token` | `ok` · `error` (also ends a viewer) |
| `delegate` | `key`, `token` (owner), `to` (waiter token) | `ok` · `error` |
| `reserve` | `key`, `token` (owner), `duration_ms` | `owner{token,expires_at}` · `error` (`invalid_window`, `limit_exceeded`, `not_owner`, `unknown_token`, or `bad_request` on a server without `--data`). Needs `+reserve` with `--auth-file`. See *Offline reservations* |
| `extend` | `key`, `token` (owner), `duration_ms` | `owner{token,expires_at}` · `error` (`not_reserved`, and the `reserve` ones). Never moves the end earlier. Needs `+reserve` |
| `break` | `key`, `then?` (a queued token) | `ok` · `error` (`unknown_token` when nobody holds the key; `not_queued` when `then` is not waiting). Ends a lease or a reservation whoever holds it (reason `broken`) and promotes `then`, else the next waiter. The grant carries `why: admin` when `then` is named. A retried break whose reply was lost ends whoever holds the key now: use `break_owner` for that. Needs `+break`; the audit names the authenticated client |
| `break_owner` | `key`, `token` (the owner to end), `then?` | As `break`, but only if `token` is the owner's: another owner (or none) answers `unknown_token` and nothing is ended, so a retry cannot end the next owner's hold (ADR 0015). A separate op, so a node that does not know it answers `bad_request` (unknown op) instead of ignoring a guard. In a cluster the leader takes it only while every member reports `break_guard` (else `bad_request`, "not available yet"). Needs `+break`; the audit `broken` line shows the token |
| `request_turn` | `key`, `token` (a waiter), `actor{id,kind,principal?}` (who asks), `reason?`, `need_ms?` | `ok` · `error` (`not_queued`, `limit_exceeded`). One open request per claim; a new one replaces it after `--request-gap-ms`. See *Request for turn* |
| `decline_turn` | `key`, `token` (owner), `to` (the asking waiter's token), `note?` | `ok` · `error` (`not_owner`, `not_queued`, `limit_exceeded`) |
| `requests` | `prefix?` | `requests{requests[]}`: open requests oldest first, each `{key, token, waiter, request, owner?, reserved_ms_left?}`. Needs `+break`, and a prefix inside the credential's key prefixes |
| `observe` | `key`, `actor{id,kind,principal?}`, `window_ms`, `fields?` (string[]) | `viewer{token,expires_at}` · `error` |
| `status` | `key` | `status{record, queue}` (`record` is `null` if idle) |
| `status_many` | `keys` (string[]) | `status_many{records}` (map key → record; idle keys omitted) |
| `outcome` | `idempotency_key` | `outcome{outcome}` (`null` if unknown/expired). The first release recorded under a key answers until it expires; a later release with the same key does not replace it |
| `watch` | `key`, `since?` (last event `seq` seen) | `ok` · `gap{seq}` |
| `unwatch` | `key` | `ok` |
| `auth` | `token` | `ok{identity}` or `error{unauthorized}`. Only needed when the server runs with `--auth-file` (see [security.md](security.md)) |
| `ping` | – | `ok{now}`; on a cluster node also `role` (`leader` only while it leads and a quorum acknowledged it within the last 1.5 s, else `follower`) and `leader` (client address or `null`) |
| `advance` | `to` (ms) | `ok{now}` · `error` (`bad_request`); test-only, see below |

**`renew` is the heartbeat.** There is no separate heartbeat op: a client keeps a lease by sending `renew{key, token}`
before `expires_at` (the SDKs' heartbeat timers and `POST /dibs/leases/{id}/heartbeat` both send it). Each `renew` moves
the end to now plus the window. Send it about every third of the window; an `error` (`not_owner`, `unknown_token`) or a
`queued` reply means the claim is lost, so stop editing.

`watch` subscribes the connection. With `since`, the server then writes every
retained `changed` event of `key` with `seq > since`, oldest first, before any
live event. If the log cannot prove it holds all of them (`since` older than
the oldest retained entry, or newer than the key's head, e.g. after a purge)
the reply is `gap{seq}` instead and nothing is replayed; the connection is
still subscribed. The client re-reads its own data and resumes with
`since = seq`. Only `changed` is replayed; the log keeps at most
`change_log_len` entries per key for `change_log_ttl_ms`, even after the key
goes idle. `viewer_joined`/`viewer_left` get a `seq` but are never replayed.

`observe` declares read presence: a viewer claim with its own token (same
global counter) and lease, renewed with `renew`, ended with `leave`, expired by
the server like an owner (`viewer_left` reason `expired`). Viewers never queue,
block or get promoted, and do not count toward `max_queue`. Observing again as
the same actor id returns the same token and refreshes the lease and `fields`.
`status` lists viewers in `record.viewers` (`token`, `actor`, `window_ms`,
`since`, `expires_at`, `fields`). A key with only viewers has no owner, so
`acquire` succeeds at once.

`observe` also subscribes the connection to the key. **Field filtering** is
applied per connection: if the connection's only subscription to the key is as
viewer(s), it receives a `changed` event only when the change's `fields`
overlap the union of its observed `fields`; an empty list on either side means
deliver. A connection that also holds or waits on the key, or used `watch`,
receives everything. Only `changed` is filtered; replay via `watch since` is
unfiltered.

## Take a set of keys (`acquire_many`)

`acquire_many` tries to take every key in `keys` in one replicated step, all or nothing (ADR 0014). It never queues.
Every key must be free, or already owned by this actor (then its own token comes back, as a retried `acquire` does).
If any key is in the way, nothing changes: no token is issued, no record is created, and `busy_many` lists every
blocker. Otherwise `owners` lists one token per key, sorted by key. Auth checks every key; one forbidden key refuses the
whole call. Limits as for `acquire`; a set that would pass `--max-records` is `limit_exceeded` with nothing taken. An
empty set, more than 32 keys or a repeated key is `bad_request`.

Fields and replies (`acquire` is the same call for one key):

| | `acquire` (one key) | `acquire_many` (several keys) |
|---|---|---|
| Key field | `key` | `keys`: 1 to 32 distinct strings, any order (the reply is sorted) |
| Shared fields | `actor`, `window_ms`, `class?`, `urgency?`, `intent?` | the same, applied to every key |
| Waits in line? | yes, unless `wait:false` | never |
| Granted | `owner{token,expires_at}` | `owners{owners:[{key,token,expires_at}]}`: one token and one end per key |
| In the way | `queued{token,position}` or, with `wait:false`, `busy{owner,expires_in_ms,queue_depth}` | `busy_many{blockers:[{key,owner,expires_in_ms,queue_depth}]}`: every blocked key, in key order; nothing taken |
| Each token | renewed, released and fenced on its own | the same: after the grant they are ordinary single-key claims |

```
→ {"id":1,"op":"acquire","key":"title/42","actor":{"id":"alice","kind":"human"},"window_ms":30000}
← {"id":1,"result":"owner","token":7,"expires_at":1763720400000}

→ {"id":2,"op":"acquire_many","keys":["title/42","price/42"],"actor":{"id":"bob","kind":"human"},"window_ms":30000}
← {"id":2,"result":"busy_many","blockers":[{"key":"title/42","owner":{"id":"alice","kind":"human"},"expires_in_ms":24100,"queue_depth":0}]}

→ {"id":3,"op":"release","key":"title/42","token":7}
→ {"id":4,"op":"acquire_many","keys":["title/42","price/42"],"actor":{"id":"bob","kind":"human"},"window_ms":30000}
← {"id":4,"result":"owners","owners":[{"key":"price/42","token":8,"expires_at":1763720460000},{"key":"title/42","token":9,"expires_at":1763720460000}]}
```

In a cluster the leader proposes it only while every other member has said, in the last 10 s, that it can apply it.
If one has not (during a rolling upgrade, or while it is down), the answer is `bad_request` ("not available yet") and
nothing is written to the log, so an older node never has to read the new entry. A follower redirects with `not_leader`
as for any write. `--disable-acquire-many` turns the op off on a node. The SDK `holdAll` uses it when the server has it and
falls back to one `acquire` per key on `bad_request`.

## Try mode (`wait:false`)

`acquire` with `wait:false` never enqueues. If the key is free the actor
becomes owner as usual. If it is not, the reply is `busy`: `owner` is the actor
in the way (the delegate while a delegation is open), `expires_in_ms` is the
rest of that lease, and `queue_depth` is how many already wait. A `busy` reply
creates no claim and no token, emits no events, does not subscribe the
connection to the key and does not change anyone's queue position. An actor
that already owns the key or waits for it gets its existing `owner` / `queued`
reply, as for any retry. A full queue is `busy`, not `queue_full`, since nothing
was going to be queued. Meant for UI saves ("somebody else is editing") and for
agents that would rather pick another job than wait. The CLI is
`dibs acquire KEY --no-wait`, exit code `4` on `busy`.

## Urgency and aging

Promotion order on release: highest *effective* urgency first; within a level,
the first `short` waiter cuts in under the cap; then arrival order
([ADR 0006](decisions/0006-urgency-and-aging.md)). A `normal` waiter becomes
`high` after `age_to_high_ms` of waiting (`0` disables; clock starts at
enqueue). Re-`acquire` by a waiting actor is a pure retry and ignores `urgency`.
`reprioritize` accepts any caller, applies to queued claims only, and is a
no-op (`ok`, no events) when the urgency is unchanged.

`status.queue[]` is the projected order: `{token, actor, class, urgency,
effective, why, intent?, request?}` (`request` is the waiter's open request for a turn, see below) with `why` ∈ `urgent` · `aged` · `cut_in` · `fifo` · `admin` (an administrator named it with `break … then`). The same
shape is in `queue_changed.queue`, which is cut to the first `--event-queue-max` entries (default 20, 0 = no cap) while `depth` stays the full count; `status` always returns the whole line.
When `depth` is more than the cut, `queue_changed` is sent only to the holder, watchers and viewers, the waiters inside the cut, and the waiters that were inside at the previous event and are not now (one last event). A waiter further back hears nothing about the queue until it is inside the cut; it asks `status` for its rank ([ADR 0010](decisions/0010-queue-event-cut.md)). `queued.position` is the rank in that order, 1-based (1 = next in line).
A `queue_changed` is also sent when a waiter ages (`bypassed_by.why = aged`)
and, without `bypassed_by`, to every waiting key under a prefix whose policy
changed.

`set_policy` maps a key prefix to overrides of the global `cutin_cap_ms` and
`age_to_high_ms`; the longest matching prefix wins and unset fields use the
global value. `dibsd --policy FILE` (a JSON object `{prefix: policy}`) makes the
table equal to the file at boot. New server flag: `--age-to-high-ms` (default
300000).

**Refusing to queue behind a delete (optional, off by default).** `acquire.intent` is a list of words the caller
chooses, such as `["delete"]` or `["title","price"]`. Dibs reports them: they are in `status` (owner and queue) and
in each `queue_changed.queue` entry (`intent`), so a screen can say "Ben is deleting this". With
`--refuse-behind delete,purge`, or a policy `{refuse_behind: ["delete"]}` on a prefix (a list on a prefix replaces the
global one; `[]` switches it off there), a new `acquire` on a key whose owner or queue holds a claim with one of those
words is answered `error{intent_refused}`: nothing is queued, no token is issued, and `wait:false` is refused too. An
actor that already owns or waits for the key still gets its own answer. Claims already in the line keep their place.
It is a hint to save people a pointless wait, not a guarantee: the version check at the data store stays mandatory,
and a deleter whose lease expires stops blocking at once. In a cluster, give every node the same flag.

Error codes: `invalid_window`, `queue_full`, `unknown_token`, `not_owner`,
`not_queued`, `nested_delegation`, `limit_exceeded`, `intent_refused`, `not_reserved`, `reserved`, `unauthorized`, `forbidden`, `bad_request`, the limit codes in
"Limits" below; on a cluster also `not_leader` and `unavailable` (next section).

## Offline reservations

A lease needs a heartbeat. A reservation is a hold on the same key and the same queue for work done away from the
service (a laptop on a train): it has **no heartbeat** and ends at a time the server fixed when it was granted.
Design and reasons: [ADR 0012](decisions/0012-offline-reservations.md).

- `reserve{key, token, duration_ms}` turns the owner's lease into a reservation. The end is `now + min(duration_ms,
  reserve_max_ms)`, never past `first grant + reserve_max_total_ms`. Asking again, or `extend`, can only move the end
  later; `renew` and a retried `acquire` never shorten it. When the total is used up the reply is `limit_exceeded`.
- The reservation shows in `status` as `record.owner.reservation{first_at}`, with `expires_at` as its end. Waiters
  queue behind it as behind any owner; the queue is not refused (`423` does not apply).
- The holder `release`s as usual. `break` is for an administrator and ends it with the reason `broken`.
- It is a replicated write and is saved with the other state, so it survives a restart. `dibsd` without `--data`
  refuses `reserve` and `extend` (`bad_request`), except under `--dev` (a throwaway server for tests); a cluster
  needs a quorum to grant one. `delegate` on a reservation answers `reserved`.
- Its time runs only while the service does. If no command reaches the engine for more than 30 s (a restart, a full
  outage), the end of every reservation moves later by that gap, so a long outage does not eat a reservation, and so does the
  expiry of an open request for a turn. Plain leases are not moved.
- The version check on save stays mandatory (ADR 0003): a reservation lets the holder come back, it does not make
  their copy current.
- CLI: `dibs reserve KEY TOKEN --duration-ms N`, `dibs extend KEY TOKEN --duration-ms N`, `dibs break KEY`; `dibs status`
  shows "reserved for offline editing (no heartbeat), ends in N ms"; `dibs set-policy PREFIX --reserve-max-total-ms N`.

## Request for turn

A waiter asks the owner for the key ([ADR 0013](decisions/0013-request-for-turn.md)); nothing is taken from anyone.

- `request_turn{key, token, actor, reason?, need_ms?}` records one open request on a queued claim. The queue shows it in
  `status.queue[].request` and in `queue_changed`, and a `turn_requested` event is sent. `actor` is who asks (a human
  may ask for an agent). A new request replaces the old one once `--request-gap-ms` has passed (default 30 s, else
  `limit_exceeded`); `reason` is at most `--max-reason-bytes` (default 280). It lapses after `--request-ttl-ms` (default
  10 minutes) of silence. The order of the queue never changes.
- A request needs a claim in the queue: there is no way to ask without queueing. A caller that only wants to say "please
  release" queues (`wait` true), calls `request_turn` with its token, and leaves (`leave`) if the owner declines or it
  changes its mind; the owner answers with `delegate` or `release`. Queued claims are granted in order, so a caller that
  does not want the key must leave before the owner releases.
- The owner accepts with `delegate` (the grant carries the request it answered) or declines with `decline_turn`, which
  sends `turn_declined`. A reservation owner cannot delegate, so only an administrator sees its request.
- An administrator lists requests with `requests` and may `break` the hold, naming who goes next with `then`.
  Dibs never breaks a hold itself.
- CLI: `dibs request KEY TOKEN --reason TEXT --need-ms N`, `dibs decline KEY TOKEN --to TOKEN --note TEXT`,
  `dibs requests [--prefix P]`, `dibs break KEY [--token OWNER] [--then TOKEN]` (with `--token` it sends `break_owner`); `dibs status` shows the request under the waiter.
- Metrics: `dibs_turn_requests_total`, `dibs_turn_declines_total`, `dibs_turn_requests_answered_total`,
  `dibs_grants_admin_total`. The audit log has `turn_requested`, `turn_declined`, `broken` (with `by`) and
  `answered_request` on `granted`.

## Cluster

`dibsd --node-id N --peers 1=PEER@CLIENT,2=PEER@CLIENT,3=PEER@CLIENT --data DIR`
runs one node of a Raft cluster ([ADR 0008](decisions/0008-ha-approach.md)).
`PEER` is the address nodes use among themselves, `CLIENT` the one clients
connect to. `--no-flush` skips the fsync on the Raft log: a write is then
acknowledged once a majority holds it in memory. `--snapshot-every N` (default
5000) sets the fewest log entries between snapshots, and a node waits for twice the number of records in its state if that is
more (a snapshot costs about as much as the state is big, so a large state is written less often); the log behind a
snapshot is dropped, so `DIR` holds `raft.log` and `snapshot.json`, both bounded. Clients speak the same
protocol to every node; the differences:

- **Writes** (`acquire`, `renew`, `release`, `leave`, `delegate`, `observe`,
  `reprioritize`, `set_policy`, `reserve`, `extend`, `break`, `request_turn`, `decline_turn`) are accepted only by the leader. A follower
  replies `error{code:"not_leader", leader}` where `leader` is the leader's
  client address, or `null` while no leader is known. Reconnect to `leader` and
  resend.
- `error{code:"unavailable"}` means the log did not confirm the command (the
  leader changed mid-write). It may or may not have been applied: read `status`
  or `outcome` before retrying, and treat it as unavailable to the governed
  write (fail closed). A write the log has not confirmed within 3 s is answered
  `unavailable` too; a leader cut off from its quorum answers it at once and
  reports `role: follower`, `leader: null` in `ping`.
- **Reads** (`status`, `status_many`, `outcome`, `watch`, `requests`) are answered by the
  node you ask from its own state; a follower may lag the leader slightly
  (stale, the default).
- **Linearizable reads:** add `"consistent": true` to `status`, `status_many`
  or `outcome`. The leader confirms with a quorum that it still leads and has
  applied everything committed, so the answer reflects every write that was
  acknowledged before the read began. A follower replies `not_leader`; with no
  quorum the reply is `unavailable`. Costs one quorum round trip. Ignored on a
  single node. Use it before acting on a read (e.g. after `unavailable` to
  learn whether a write took effect); use the default for dashboards.
- **No quorum (fail closed):** a node that cannot reach a majority refuses
  writes and consistent reads with `not_leader` (`leader: null`) or
  `unavailable`, and never hangs. Plain reads and `watch` keep answering from
  the node's own state, so a client can still show who owns what. When a quorum
  returns, writes resume without re-acquiring.
- Claims and tokens are server state: they survive a leader change, and tokens
  only increase across it. A renew or release made to the new leader with the
  old token works.
- `advance` (manual clock) is refused; `--dev` and `--node-id` do not combine.
  `--policy FILE` works on a cluster: the first node serving as leader proposes
  the differences as `set_policy` entries, so the table is replicated. Give every
  node the same file and the same config flags (`--age-to-high-ms` and the like);
  they are per node, not replicated, and a snapshot never overrides them.

## Admin listener

`dibsd --admin-listen ADDR` (off by default) opens a second, plain-HTTP port
for monitoring. It is read-only (anything but `GET`/`HEAD` is `405`), never
shows record data (versions, intents), and should be bound to a private
interface. Prometheus and Kubernetes probes need HTTP, which is why it is HTTP.
With `--dev --admin-listen 127.0.0.1:0` the second stdout line is
`dibsd: admin listening on 127.0.0.1:PORT`.

| Path | Answers |
|---|---|
| `/healthz` | `200 ok` while the process runs |
| `/readyz` | `200`; on a cluster node `503 no leader` while it knows no leader |
| `/metrics` | Prometheus text (below) |
| `/debug/keys` | `{"keys":[{key, owner{actor,token,acked,expires_in_ms}, waiting[{actor,token,waited_ms}], viewers}]}` |

Metrics, all prefixed `dibs_`: gauges `active_keys`, `owned_keys`,
`unacknowledged_owners`, `queue_depth`, `queue_depth_max`, `viewers`,
`cutin_spent_ms_max` (the most any key has spent on cut-in grants since its budget last reset) and
`cutin_budget_spent_keys` (keys whose cut-in budget is used up; both are computed when scraped),
`connections`, `uptime_seconds`, `tick_lag_ms` (how late the last expiry tick ran),
`tick_lag_max_ms`, in a cluster `peer_clock_skew_ms` (the largest clock difference to another node at the last
probe) and `peer_config_mismatches` (nodes that report other engine settings), and with `--data` `snapshot_age_seconds` and
`snapshot_duration_ms` (after the first successful snapshot); counters `requests_total`, `slow_readers_closed_total`, `connections_refused_total`, `rate_limited_total`, `tls_reloads_total`, `tls_reload_failures_total`, `grants_total`,
`cut_in_grants_total`, `reverts_total`, `claims_ended_total{reason}`
(`released`/`left`/`expired`/`not_acked`/`broken`), `changes_total`, `reservations_total`, `auth_failures_total`, `turn_requests_total`, `turn_declines_total`, `turn_requests_answered_total` (grants to a waiter with a request open, by any route), `grants_admin_total`,
`queue_changes_total`, `reprioritizations_total`, `viewers_joined_total`,
`snapshot_failures_total`. On a cluster node the snapshot metrics describe the snapshots Raft takes on that node (age,
duration, failures), and `no_leader_seconds_total` counts the seconds the node spent with no leader known, which is
how long its writes failed closed (sampled at the tick, so it is accurate to about 200 ms per outage).
On a cluster node also `raft_snapshots_installed_total` (snapshots received from the leader: the node had fallen behind the purged log), `raft_is_leader` (leads with a recent quorum),
`raft_has_leader`, `raft_term`, `raft_last_log_index`,
`raft_last_applied_index`, `raft_apply_lag`, `raft_snapshot_index`, `raft_entries_since_snapshot`. Counters count events published on
this node since it started (a follower counts what it applies, too).

## Audit log

`dibsd --audit-log FILE` (or `-` for stderr) appends one JSON object per line
for every grant, revert, end and reprioritization. Every line has `ts` (the
time the command was applied; on a cluster the leader's), `event`, `key`,
`token` and `actor` (the id; `null` for a claim this process has not seen
since it started). On a cluster each line also has `node`, and every node
writes its own log.

| `event` | Extra fields |
|---|---|
| `granted` | `why` (`immediate` for a free key, else `urgent`/`aged`/`cut_in`/`fifo`/`admin`, or `null`), `delegated` (true when `why` is null), `cut_in`, `expires_at`, `answered_request`, `seq` |
| `reverted` | `seq` |
| `ended` | `reason` (`released`/`left`/`expired`/`not_acked`/`broken`), `seq` |
| `reprioritized` | `from`, `to`, `by`, `seq` |
| `turn_requested` | `by`, `reason`, `need_ms`, `seq` |
| `turn_declined` | `by`, `note`, `seq` |
| `broken` | `by` (the administrator), `then`; it has `key` but no `token`, `actor` or `seq` |

A node that restarts replays entries after its last snapshot, so lines can
repeat; `(key, seq)` identifies one (an `immediate` grant has no `seq`).

## Limits

What one client can make the server hold or read, all set by flags:

| Flag | Default | When it is exceeded |
|---|---|---|
| `--max-line-bytes` | 1048576 | `error{line_too_long}`, then the connection is closed (the rest of the line is unread, so the stream cannot continue). The server never buffers more than the limit. |
| `--max-status-keys` | 1000 | `error{too_many_keys}` for a `status_many` with more keys. |
| `--max-subscriptions` | 10000 | `error{too_many_subscriptions}` for a `watch`, `acquire` or `observe` on a key the connection does not already follow. Unwatching or ending a claim frees a place; a key already followed is free. |
| `--reserve-max-ms`, `--reserve-max-total-ms` | 43200000 (12 h), 604800000 (7 days) | Longest single `reserve`/`extend` (a longer request is cut to it) and longest total of one reservation from its first grant. `set_policy` can change the total per prefix. |
| `--max-window-ms` | 86400000 | `error{invalid_window}` for an `acquire` or `observe` window above it (a lease that long would keep a key from everyone else). |
| `--max-outbound-bytes` | 16777216 | A client that stops reading is closed once the server holds this many bytes of events and replies for it (no error line is sent, it cannot be read anyway). The client reconnects and resumes with `watch since`. Counted in `dibs_slow_readers_closed_total`. 0 = no limit. |
| `--max-connections` | 10000 | A new connection gets `error{too_many_connections}` and is closed (a TLS client only sees the close: it has not begun a handshake). The server keeps reading for up to 200 ms after the line, or until the client closes, so a request sent at once does not turn the close into a reset that loses the line. Connections already open are not touched. Counted in `dibs_connections_refused_total`. 0 = no limit. |
| `--max-connections-per-ip` | 0 (off) | The same, for one remote address. Off by default: behind a proxy or NAT every client shares an address. |
| `--max-requests-per-sec` | 0 (off) | One connection may send this many requests a second, with `--request-burst` (default: one second's worth) at once. A request over it is not run: it gets `error{rate_limited}` with `retry_after_ms`, and the connection stays open. Counted in `dibs_rate_limited_total`. Every request counts, `ping` and a failed `auth` too, so it also slows down guessing a secret on one connection. |
| `--max-queue` | 1024 | `queue_full` (or `busy` with `wait:false`). |
| `--first-request-timeout-ms` | 15000 | A connection that has sent no request in this long (with `--auth-file`: has not authenticated) is closed without a reply. It frees slots held by clients that connect and say nothing; once a connection has shown itself the deadline no longer applies, so a quiet `watch` is safe. Without `--auth-file` any request, `ping` included, counts, so use `--idle-timeout-ms` too if you need more. 0 = no deadline. |
| `--max-key-bytes` | 1024 | `error{limit_exceeded}` for an `acquire`, `observe`, `release` or `request_turn` whose `key`, `actor.id`, `actor.principal` or `idempotency_key` is longer, or whose `intent` entry or `observe` field is longer. Nothing is created. |
| `--request-ttl-ms`, `--request-gap-ms`, `--max-reason-bytes` | 600000 (10 min), 30000 (30 s), 280 | How long a request for a turn stays open without an answer; the least time before the same claim may ask again; the longest `reason` or `note` in bytes. A request that breaks the gap or the size gets `limit_exceeded`. |
| `--max-list-entries` | 64 | `limit_exceeded` for an `intent` or `observe` field list with more entries. |
| `--max-viewers` | 1024 | `limit_exceeded` for a new viewer on a key that already has that many. |
| `--max-records` | 10000000 | `limit_exceeded` for an `acquire` or `observe` that would create a record past it; keys that exist are unaffected. A `release` is never refused for it. About 1 KB of memory per record, so lower it to fit your RAM. 0 = no cap. |
| `--disable-acquire-many` | on | Refuse `acquire_many` on this node. In a cluster the leader also needs every member to report it can apply the entry. |
| `--refuse-behind` | none | Comma-separated intents (for example `delete`). A new `acquire` on a key whose owner or queue declared one gets `intent_refused`. Per-prefix override with `set_policy`. |
| `--max-outcomes` | 10000000 | A `release` past it still applies, but its idempotency outcome is not recorded (`outcome` answers `null`). 0 = no cap. |
| `--idle-timeout-ms` | 0 (off) | The connection is closed after this long without a request. Set it above your longest `watch` silence, or have watchers send `ping`. |

## Authentication

Without `--auth-file` the port is open. With it, a connection must send `{"id":1,"op":"auth","token":SECRET}` first.
Until it succeeds every op except `ping` (so load balancers can probe) gets `error{unauthorized}`; a wrong token gets the
same, is counted in `dibs_auth_failures_total`, and the connection stays open. The credential names who the connection
is:

- `actor.id` in a request must be the name or start with `NAME/` (`alice`, `alice/agent-3`), else `error{forbidden}`.
- A credential with key prefixes may only name keys that start with one of them (`key` and every entry of `keys`), else
  `error{forbidden}`. Without prefixes any key is allowed.
- Words that start with `+` after the name are capabilities, not prefixes: `SECRET NAME [PREFIX ...] [+reserve] [+break]`.
  Without `+reserve` the ops `reserve` and `extend` get `error{forbidden}`; `break` and `requests` need `+break`. Key prefixes still
  apply, and a token can only be extended by the client it was issued to.

Authentication belongs to the connection: a new connection, or one reconnected after a leader change, authenticates
again. `--peer-secret-file` does the same for the Raft peer port: a peer sends the secret as its first line or is
disconnected. Neither encrypts anything; for that use TLS:

- `--tls-cert FILE --tls-key FILE` (PEM) makes the client port speak TLS (1.2 and 1.3). The same NDJSON runs inside
  it; a plain client gets nothing. `--tls-client-ca FILE` also requires a client certificate signed by that CA.
- `--peer-tls-cert`, `--peer-tls-key` and `--peer-tls-ca` (all three, with `--node-id`) make the peer port mutual
  TLS: every node presents a certificate signed by the CA and checks the others'. A node's certificate must be valid
  as server and client and name the host or IP written for it in `--peers`.

A bad certificate, key or CA stops `dibsd` at startup with exit code 2. While it runs, `dibsd` checks the certificate, key
and CA files every `--tls-reload-secs` (default 30, 0 = never) and on SIGHUP (Unix) and loads them again when one
changed: new connections use the new certificate, open ones are not touched. A file that does not load keeps the old
certificate and is logged and counted in `dibs_tls_reload_failures_total`. See [security.md](security.md).

## Dev and test mode

`dibsd --dev` is for app test suites: it listens on `127.0.0.1:0` (an
ephemeral port; `--listen` overrides), keeps no data dir and writes no
snapshots. The first line on stdout is `dibsd: listening on 127.0.0.1:PORT`
with the real port. `--data` together with `--dev` is refused.

`dibsd --manual-clock` (only allowed with `--dev`, else exit code 2) replaces
the wall clock: server time starts at 0, the ticker does not run, and time
moves only through `{"id":1,"op":"advance","to":N}`. It sets the time to `N`
(`N` equal to the current time is fine; smaller is `bad_request`, time never
goes backwards), runs a `Tick` at `N`, writes `{"id":1,"result":"ok","now":N}`
and then the events the tick caused. Without `--manual-clock` the op is
refused with `bad_request`. `ping` returns the manual time. Shared scenario
files that use this: [testing.md](testing.md), `conformance/`.

## Errors

Every `error` reply has a stable `code`, a one-line `hint` saying what to do,
and `doc` (this section). Branch on `code`; the `message`, when present, is
for people. A new code cannot be added without a hint: the table below is
generated from `crates/dibs-core/src/errors.rs`.

<!-- errors:begin -->
| Code | What to do |
|---|---|
| `invalid_window` | window_ms must be between 1 and --max-window-ms (default 86400000); send a lease length such as 30000. |
| `queue_full` | the line for this key is at --max-queue; you got no token. Retry later or use wait:false to see the owner. |
| `unknown_token` | no live claim has this token: it expired, was released or never existed. Acquire again; your version check protects the data. |
| `not_owner` | only the current owner can do this; check status for who owns the key now. |
| `not_queued` | this token is not waiting in the line (it may already own the key), or it has no open request to decline; check status. |
| `nested_delegation` | a delegate cannot delegate again; release or wait until the key returns to the delegator. |
| `limit_exceeded` | a size, count or rate cap was hit (--max-key-bytes, --max-list-entries, --max-viewers, --max-records, --max-reason-bytes, or a second request for a turn inside --request-gap-ms); nothing was changed. Shorten the key, actor id, reason or list, wait a little, or free some keys. |
| `intent_refused` | someone ahead of you declared an intent this server will not queue behind (for example delete), so the record is about to change or vanish; nothing was queued. Reload the record and ask again later. |
| `unauthorized` | this server needs credentials: send an auth request with your token as the first request on the connection. |
| `forbidden` | your credentials do not allow this actor id, this key or this token (it was issued to another client); see the message for what they allow. |
| `not_reserved` | the key is not held as an offline reservation: reserve it first, or there is nothing to extend. |
| `reserved` | the key is held as an offline reservation, which cannot be delegated: the holder releases it, or an administrator breaks it. |
| `bad_request` | the request is malformed or the op is unknown; see the message and the op table in docs/protocol.md. |
| `too_many_keys` | status_many takes at most --max-status-keys keys per request; split the list and ask again. |
| `too_many_subscriptions` | this connection already follows --max-subscriptions keys; leave or unwatch some, or use another connection. |
| `line_too_long` | a request line was longer than --max-line-bytes; the server closed the connection. Send smaller requests. |
| `too_many_connections` | the server is at --max-connections (or --max-connections-per-ip for your address) and closed this connection; retry later with backoff, and share one connection per process. |
| `rate_limited` | this connection sent more than --max-requests-per-sec; the request was not run. Wait `retry_after_ms` and send it again. |
| `not_leader` | this node is a follower; reconnect to the address in `leader` (or try the next node) and resend. |
| `unavailable` | the cluster did not confirm the command, so it may or may not have applied; ask `outcome` with your idempotency key, and fail closed meanwhile. |
<!-- errors:end -->

## Events

**Who hears what.** `granted`, `reverted` and `ended` go to the connection that holds or waits with that
`token` and to every connection that `watch`es or `observe`s the key. A connection that only holds or waits does
not hear them for other tokens: a hand-off costs one message to the new owner, not one to each waiter (with 200
waiters on one key that was the main cost). Everything else (`changed`, `queue_changed`, `reprioritized`,
`viewer_joined`, `viewer_left`, `reserved`, `turn_requested`, `turn_declined`) goes to every subscriber of the key. A client that needs to see other actors'
grants, such as a UI, uses `watch`. Taking a free key sends no `granted` event (the `acquire` reply is the
answer), so a UI that shows the owner reads `status` after each event as well; `@mstransky/dibs-lock/presence` does this.

| `event` | Fields | Meaning |
|---|---|---|
| `granted` | `seq`, `key`, `token`, `expires_at`, `cut_in`, `why?`, `request?` | `token` owns `key`; must `renew` before `expires_at`. `why` = `urgent`/`aged`/`cut_in`/`fifo`/`admin` (absent for a delegation); `request` is the waiter's open request for a turn, cleared by this grant (by `delegate`, `break … then` or the normal order) |
| `reverted` | `seq`, `key`, `token`, `expires_at` | delegator owns `key` again |
| `ended` | `seq`, `key`, `token`, `reason` (`released`/`left`/`expired`/`not_acked`/`broken`) | claim is gone |
| `reserved` | `seq`, `key`, `token`, `expires_at`, `first_at` | `token` holds `key` as an offline reservation until `expires_at` (sent on `reserve` and on every `extend`) |
| `changed` | `seq`, `key`, `token`, `change{version,fields}` | a writer committed a new version |
| `queue_changed` | `seq`, `key`, `depth`, `queue[]`, `bypassed_by?` | waiters changed (UI: "2 actors waiting"). `queue` is the projected promotion order; `bypassed_by{token,why,over[]}` says who was moved ahead of whom |
| `reprioritized` | `seq`, `key`, `token`, `from`, `to`, `actor` | a waiter's urgency was changed by `actor` (audit) |
| `turn_requested` | `seq`, `key`, `token`, `request{actor,reason?,need_ms?,at,expires_at}` | waiter `token` asks the owner for a turn |
| `turn_declined` | `seq`, `key`, `token`, `actor`, `note?` | the owner declined the request of `token` |
| `viewer_joined` | `seq`, `key`, `token`, `actor` | someone started observing `key` |
| `viewer_left` | `seq`, `key`, `token`, `reason` (`left`/`expired`) | viewer is gone |

Times are Unix epoch milliseconds from the server clock.

## Planned (v1)

Length-prefixed binary framing option for SDKs that want it.
