# Dibs for Node / TypeScript

Part of [Dibs](https://gitlab.com/mstransky/dibs-lock) · [Documentation](https://mstransky.gitlab.io/dibs-lock/) · [Changelog](https://gitlab.com/mstransky/dibs-lock/-/blob/main/CHANGELOG.md) · [Report an issue](https://gitlab.com/mstransky/dibs-lock/-/issues)

Node 16+, no runtime dependencies.

```ts
import { connect } from "@mstransky/dibs-lock";
const dibs = await connect("127.0.0.1:7878");        // or set DIBS_ENDPOINT and call connect()
```

## Install

`npm install @mstransky/dibs-lock`. Durations are seconds (`window`, `waitTimeout`).

## Guard a route: one line (Express / Connect)

```ts
app.put("/notes/:id", dibs.guard("note/:id"), handler);
```

The key is filled from `req.params`. The hold lasts until the response is sent. If another actor
holds the note the caller gets `423` with the owner (pass `{ queue: true }` to wait in line instead);
if Dibs is down, `503` (fail closed). The actor is `req.user.name`, else the `X-Dibs-Actor` header,
with the kind from `X-Dibs-Actor-Kind` (`human`, `assisted`, `autonomous`, `code`; anything else is a `400`
that names them).

## Guard a block

```ts
await dibs.hold(`order/${id}`, async (lease) => {
  const version = await save(order, expectedVersion);   // your write, with your own version check
  lease.report(version);                                // lease.token is a fencing token, lease.lost an AbortSignal source
});
```

Options: `{ queue: false }` (reject with `DibsBusy` and the owner instead of waiting), `waitTimeout`
(seconds, rejects with `DibsWaitTimeout`), `window` (seconds a silent hold lasts, renewed for you), `short`, `onQueued`,
`signal` (an `AbortSignal`: abort to leave the line at once, rejects with `DibsAborted`; `guard` with `queue: true` wires it to `res.on("close")`).
`urgency: "high"` goes ahead of normal waiters. Without a callback `hold` returns the lease and you call `lease.release()`.

## Watch a record (read presence)

<!-- docs:observe-ts -->
```ts
const ob = await dibs.observe(`note/${id}`, {
  fields: ["title"],                       // optional: only changes that touch these fields
  onEvent: (e) => console.log(e.event, e.change),   // changed, granted, ended, queue_changed, viewer_joined, viewer_left
  onGap: () => reloadFromDatabase(),       // changes were missed and cannot be replayed
});
await ob.close();                          // leaves
```

A viewer never queues or blocks anyone. The claim is renewed for you; after a dropped connection it is
re-taken and the missed `changed` events are replayed (each event once, by `seq`).

## Show it in the browser (live presence)

Browsers never talk to Dibs. The backend relays one observer per open page as Server-Sent Events, and the page
follows that stream:

```ts
import { serveLive, watchLive } from "@mstransky/dibs-lock/presence";

app.get("/api/notes/:id/events", (req, res) => void serveLive(dibs, `note/${req.params.id}`, req, res, { actor }));

// in the page: state has connected, owner, viewers, queue, version
const stop = watchLive(`/api/notes/${id}/events`, { onState: render, onReload: refetchNote });
```

The stream says who is looking, who owns it (sent when it changes), the line, and when to re-read (`changed`,
`reload`). Closing the tab drops the viewer. Dibs unreachable: the stream ends and the page can poll.

## Who is next, and promoting a waiter

<!-- docs:queue-ts -->
```ts
await dibs.queue("note/1");            // [{ token, actor, urgency, effective, why: "urgent" | "aged" | "cut_in" | "fifo" }, ...] in promotion order
await dibs.reprioritize("note/1", token, "high");   // anyone may; only queued claims
```

## Let a waiter go first, and retry a failed version check

<!-- docs:delegate-ts -->
```ts
await lease.delegate(token);     // hand the key to that waiter (token from queue()); it comes back to you when it releases

await retryConflicts(async () => {                    // full-jitter backoff, 5 tries by default
  await dibs.hold(key, async () => {
    const note = await load(id);                      // read afresh on every try
    if (!(await saveIfVersion(note.version))) throw new DibsConflict("stale");   // your version check failed
  });
});
```

## Tune the order for a group of keys

<!-- docs:policy-ts -->
```ts
await dibs.setPolicy("title/", { ageToHighMs: 60_000, cutinCapMs: 5_000 });   // longest matching prefix wins
await dibs.setPolicy("title/", null);                                          // remove it
```

Per-prefix ordering policy (an operator action; check who may call it in your app). An aging time of 0 switches aging off.

## A server with a secret or TLS

```ts
const dibs = await connect({ endpoints: ["db.internal:7878"], token: "...", tls: { ca: readFileSync("ca.pem") } });
```

`tls: true` trusts the system CAs; add `cert` and `key` for a client certificate. Without options the secret comes
from `$DIBS_SECRET` and TLS from `$DIBS_TLS_CA` (a CA file). A wrong secret rejects with `DibsProtocolError`
(`unauthorized`). See [docs/security.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/security.md).

## Poll for changes

A page that checks every second or two does not need a stream. `poll` asks for the records of a set of keys and
returns only those whose owner, queue, viewers or version differ from the last look; keep `state` and pass it back.
Lock the record yourself when the person starts typing (a `hold` with no queue; see the sidecar examples).

<!-- docs:poll-ts -->
```ts
let last = {};
async function check() {
  const r = await dibs.poll(["note/1", "note/2"], last);
  last = r.state;
  for (const [key, rec] of Object.entries(r.changed)) show(key, rec);   // rec is null when it went idle
}
setInterval(check, 2000);
```

A record that went idle comes back as null/None. The first call, with no `last`, returns every record that is not idle. A lease renewal is not a change.

## Let a page, an agent or a script use all of it over HTTP

Off by default. Mount one middleware and the client is a small HTTP API under `/dibs`:

```ts
import { dibsApi } from "@mstransky/dibs-lock/api";

app.use(dibsApi(dibs, { expose: "read" }));   // status, queue, poll, live observe (server-sent events)
app.use(dibsApi(dibs, { expose: "all" }));    // adds hold + heartbeat + release, reprioritize, request-turn, decline, policy
```

A lease taken over HTTP is renewed by your server and released when the caller stops sending heartbeats
(`leaseTtl`, 30 s) or the lease is lost. Only the actor that took it may use it. Put your own authentication in
front: Dibs does not check who may call these routes. Routes, bodies and events: `docs/sdk-spec.md`, "Exposed API".

## Several nodes (a cluster)

Pass every node: `connect({ endpoints: ["n1:7878", "n2:7878", "n3:7878"] })`. Holds, queues and tokens live on the cluster and survive the loss of one node; after a
reconnect the client renews what it holds, and a dropped connection shorter than the lease window is invisible to your code. A leader change is not always invisible here: see "Not yet" below.
**Not yet:** this client tries the endpoints in turn when a connection fails, but it does not follow a follower's `not_leader` hint (the Python SDK and the `dibs` CLI do; client routing for the other SDKs is planned in [docs/roadmap.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/roadmap.md)). A request that reaches a follower fails with the server's `not_leader` error. Until it follows the hint, treat a cluster as: list all nodes, expect `not_leader` after a leader change, and retry or reconnect in your own code.

If a write gets `unavailable`, Dibs may or may not have applied it: ask `outcome(idempotency_key)` before you retry.
A new leader is normally ready in about 1.5 s. See [docs/deploy.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/deploy.md) (HA).

## Who is calling

`connect({ actor: { id: "nightly-sync", kind: "code" } })`, or `connect(endpoint, actor)`. Kinds: `human`, `assisted` (an AI drafting for a present person), `autonomous` (an AI on its own), `code` (jobs and integrations). Without an actor the name comes from `$DIBS_ACTOR` (kind `$DIBS_ACTOR_KIND`, default `code`), else `<process>-<pid>`.

## Hold several keys

```ts
await client.holdAll(["order/7", "customer/3", "stock/9"], async (leases) => {   // sorted, never waits, at most 32 keys
  // all held; the ones this call took are released after
});
```

If one key is busy, the call gives back what it took and rejects with `DibsBusyAll` (`e.blocked` lists every blocked key with its owner). On a server with `acquire_many` the set is taken in one step; otherwise one key at a time (not atomic), and the `queue` option is ignored. A key you already hold, or the same actor holds on another connection, is never released by the call. `client.holdAll(keys)` without a body returns the leases for you to release.

**Keep a lease across a restart.** `const token = lease.detach()` stops the heartbeat and returns the token; from any process of the same actor, `client.renew(key, token)` is the heartbeat (it returns the new end, in ms) and `client.release(key, token)` ends it. Without a renew the lease ends with its window.

## Keep a key for offline work

```ts
const res = await lease.reserve(8 * 3_600_000);      // ms; the heartbeat stops, others queue behind it
// store res.key and res.token with the draft; later, from any device of the same actor:
await client.extend(res.key, res.token, 4 * 3_600_000);
await client.release(res.key, res.token, { version: saved });
```

`client.reservation(key)` tells a waiter who is ahead of them (`remainingMs`). `client.break(key, then?)` is for administrators (`+break`; it ends a plain lease too, and `then` names who goes next); `reserve` and `extend` need `+reserve` when the server uses an auth file. Your save still checks the version. See [ADR 0012](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/decisions/0012-offline-reservations.md).

**Request for turn.** A waiter who needs the record sooner calls `client.requestTurn(key, token, { reason, needMs })` (its own token, from `queue`). The owner hears `turn_requested` and accepts with `lease.delegate(token)` or declines with `client.declineTurn(key, ownerToken, waiterToken, note)`; silence lets it lapse. `client.requests(prefix?)` lists open ones for administrators (`+break`). See [ADR 0013](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/decisions/0013-request-for-turn.md).


## See who has it

<!-- docs:status-ts -->
```ts
await dibs.status("order/42");    // { owner: { actor: { id, kind }, ... }, queue: [...] } or null
```

If Dibs cannot be reached, `hold` rejects with `DibsUnavailable`: refuse the write and keep reads working.
Dibs orders writers; it does not make a write correct, so keep your version check.

## Test your own code

```ts
import { DibsTestServer } from "@mstransky/dibs-lock/testing";
const server = await DibsTestServer.start();                 // a private in-memory dibsd on a free port
const dibs = await server.connect({ id: "alice", kind: "human" });
await server.stop();
```

The binary comes from `$DIBSD`, else `target/debug/dibsd` of a Dibs checkout above the package, else the PATH. Extra
flags go in `{ args: [...] }`; `stop()` then `restart()` forgets state.

## Test

`cargo build -p dibsd`, then `npm install && npm test`.

How this SDK works inside: [INSIDE.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/sdk/typescript/INSIDE.md).
