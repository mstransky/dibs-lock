# Example backend: edit sessions, plain writes and the version check

The full backend of [the sidecar example](example-react-sidecar.md): Express in TypeScript, Dibs next to it.
The file is [examples/notes-sidecar-react-ts/server/src/index.ts](../examples/notes-sidecar-react-ts/server/src/index.ts)
and the code below is that file. It was type-checked and run against a real `dibsd` (claim, who-has-it,
423 for another actor, write, stale version 409, release, write by an agent, a caller that hangs up while
queued).

For live view, urgency and promotion see [the advanced example](example-react-sidecar-advanced.md).

## Set up

```sh
mkdir server && cd server
npm init -y
npm i express ./path/to/dibs/sdk/typescript   # the client (package @mstransky/dibs-lock; run `npm run build` there first; not on npm yet)
npm i -D typescript @types/express @types/node tsx
```

## The design in one paragraph

The note's key is `note/<id>`. An **edit session** is a Dibs hold that the backend keeps for the person while
their tab pings `/claim` every 10 seconds. If the pings stop for 30 seconds the backend lets the hold go. A
**plain write** (an agent or a job that never claimed) takes the hold just for the one request. Either way the
write goes through your version check.

## Two kinds of writer

| | Person | Agent or job |
|---|---|---|
| How it gets the note | `POST /claim` when the editor opens | the `PUT` itself |
| Wait in line | no (`queue: false`): told at once who has it (423) | yes, up to 10 s (`waitTimeout`) |
| How long it holds | until `/release`, or 30 s without a ping | for the one request |
| Who frees it if the caller dies | the idle sweep (30 s) and Dibs (window 15 s) | the `finally` in `hold`, and Dibs (window 10 s) |
| Reports the change | not here (see the advanced example) | `lease.report(version, ["text"])` |

## The code

```ts
import express, { NextFunction, Request, Response } from "express";
import { connect, Actor, ActorKind, DibsAborted, DibsBusy, DibsUnavailable, DibsWaitTimeout, Lease } from "@mstransky/dibs-lock";

type Note = { text: string; version: number };
const notes = new Map<string, Note>();            // stand-in for your database

const app = express();
app.use(express.json());

// Stand-in for your real authentication. Take the actor from the session, never from a header you do not trust.
app.use((req: Request, _res: Response, next: NextFunction) => {
  const id = String(req.header("x-user") ?? "anonymous");
  const kind = String(req.header("x-user-kind") ?? "human") as ActorKind;
  (req as any).actor = { id, kind } as Actor;
  next();
});
const actorOf = (req: Request) => (req as any).actor as Actor;

app.get("/api/notes/:id", (req, res) => {
  const note = notes.get(req.params.id) ?? { text: "", version: 0 };
  res.json({ id: req.params.id, ...note });
});

async function main() {
  const dibs = await connect(); // $DIBS_ENDPOINT, else 127.0.0.1:7878; fails at startup if Dibs is not there

  // ---- edit sessions: one Dibs hold per (person, note), kept alive by the tab's pings ----
  const sessions = new Map<string, { lease: Lease; lastSeen: number }>();
  const sk = (a: Actor, id: string) => `${a.id}|${id}`;
  const SESSION_IDLE_MS = 30_000;

  setInterval(() => {
    for (const [k, s] of sessions) {
      if (s.lease.isLost || Date.now() - s.lastSeen > SESSION_IDLE_MS) {
        sessions.delete(k);
        void s.lease.release();
      }
    }
  }, 5_000).unref();

  const refuse = (res: Response, e: unknown) => {
    if (e instanceof DibsAborted) return;                                 // the caller is gone: nobody to answer
    if (e instanceof DibsBusy) {
      res.set("Retry-After", String(Math.max(1, Math.ceil(e.expiresInMs / 1000))));
      return res.status(423).json({ error: "locked", owner: e.owner && { id: e.owner.id, kind: e.owner.kind } });
    }
    if (e instanceof DibsWaitTimeout) return res.status(423).json({ error: "locked" });                 // still held after the whole wait;
    if (e instanceof DibsUnavailable) return res.status(503).json({ error: "dibs_unavailable" }); // fail closed
    throw e;
  };

  // ---- who is editing right now. Separate from the note, so reading a note never needs Dibs. ----
  app.get("/api/notes/:id/claim", async (req, res) => {
    try {
      const rec = await dibs.status(`note/${req.params.id}`);
      res.json({ claim: rec?.owner ? { by: rec.owner.actor.id, kind: rec.owner.actor.kind } : null });
    } catch (e) { refuse(res, e); }
  });

  // ---- start (or keep alive) an edit session ----
  app.post("/api/notes/:id/claim", async (req, res) => {
    const actor = actorOf(req);
    const k = sk(actor, req.params.id);
    const s = sessions.get(k);
    if (s && !s.lease.isLost) { s.lastSeen = Date.now(); return res.json({ claim: { by: actor.id, kind: actor.kind } }); }
    try {
      // queue: false, so the person is told at once who has it. The hold lasts 15 s without the backend and is renewed for you.
      const lease = await dibs.hold(`note/${req.params.id}`, { queue: false, window: 15, actor });
      sessions.set(k, { lease, lastSeen: Date.now() });
      res.json({ claim: { by: actor.id, kind: actor.kind } });
    } catch (e) { refuse(res, e); }
  });

  app.post("/api/notes/:id/release", async (req, res) => {
    const k = sk(actorOf(req), req.params.id);
    const s = sessions.get(k);
    sessions.delete(k);
    await s?.lease.release();
    res.json({ ok: true });
  });

  // ---- write. Your version check stays: Dibs orders writers, it does not make a write correct. ----
  app.put("/api/notes/:id", async (req, res) => {
    const actor = actorOf(req);
    const id = req.params.id;
    const sent = Number(String(req.header("if-match") ?? "").replace(/"/g, ""));
    if (!Number.isInteger(sent)) return res.status(428).json({ error: "send If-Match with the version you read" });

    const write = (): Response => {
      const cur = notes.get(id) ?? { text: "", version: 0 };
      if (cur.version !== sent) return res.status(409).json({ error: "stale", version: cur.version });
      const next = { text: String(req.body.text ?? ""), version: cur.version + 1 };
      notes.set(id, next);
      return res.json(next);
    };

    try {
      const s = sessions.get(sk(actor, id));
      if (s) {                                   // the person is in an edit session: they already hold the note
        if (s.lease.isLost) return res.status(409).json({ error: "your edit session ended; reload" });
        s.lastSeen = Date.now();
        write();
      } else {                                   // an agent or a job: hold it for this one write, wait up to 10 s in line
        const gone = new AbortController();      // the caller hangs up while queued: leave the line, write nothing
        res.on("close", () => gone.abort());
        await dibs.hold(`note/${id}`, { actor, window: 10, waitTimeout: 10, signal: gone.signal }, async (lease) => {
          if (lease.isLost) { res.status(409).json({ error: "hold ended; retry" }); return; }
          write();
          lease.report(notes.get(id)!.version, ["text"]);
        });
      }
    } catch (e) { refuse(res, e); }
  });

  app.listen(3000, "127.0.0.1", () => console.log("notes api on 127.0.0.1:3000"));
}
main();
```

## Walkthrough

### The actor

The middleware at the top turns a header into `{id, kind}`. It stands in for your real authentication: take the
actor from the session, never from a header you do not trust. The **kind** matters to Dibs (`human`, `assisted`,
`autonomous`, `code`): it drives the rules for who may wait, who may take over and what is audited. Callers that
all look like `anonymous` are one actor, so Dibs never makes them wait for each other. Give agents and jobs their
own ids.

### Reading a note never needs Dibs

`GET /api/notes/:id` does not call Dibs. Who is editing is a separate call, `GET /claim`, so the note stays
readable while Dibs is down (rule 10: governed *writes* fail closed, reads keep working).

### The edit session (`POST /claim`, `POST /release`)

- `dibs.hold(key, {queue: false, window: 15, actor})` returns a `Lease` once the person has the note, or throws
  `DibsBusy` at once (`queue: false`), which `refuse` turns into `423` with the owner and `Retry-After`.
- The lease renews itself every window/3 while the backend is alive, so a person who thinks for ten minutes keeps
  the note. If the **backend** dies, the renewals stop and Dibs frees the note after the window (15 s).
- If the **tab** dies, the pings stop. The sweep every 5 s releases sessions idle for 30 s.
- Calling `/claim` again as the same person is a ping: it only updates `lastSeen`. (Asking Dibs again as the same
  actor would hand back the same hold.)
- `lease.isLost` becomes true if Dibs ended the hold (it expired, or an operator took it): the next `PUT` is
  refused with 409 and the page tells the person to reload.

### The write (`PUT`)

1. `If-Match` is required (428 without it). It carries the version the caller read.
2. `write()` is **your** check: the stored version must equal the one sent, otherwise 409 with the current
   version. Dibs orders writers; it never decides whether a write is correct (ADR 0003).
3. A person in a session writes straight away: the session already is the hold. Calling `dibs.guard(...)` here
   would hand back the same hold and end it at the end of the request.
4. An agent or a job holds the note for this one write. It waits in line up to 10 s, then gets `423`. The
   `gone` controller aborts the wait when the caller hangs up (a browser timeout, an nginx `proxy_read_timeout`),
   so a caller that left never gets the note and never writes for nobody.
5. `lease.report(version, ["text"])` tells Dibs what the write changed. It is sent with the release and is what
   observers see as `changed`.

### Failures

| Failure | Answer |
|---|---|
| Another actor has the note and the caller does not queue | `423 {error: "locked", owner}` with `Retry-After` |
| The caller waited the whole 10 s and the note was still held | `423 {error: "locked"}` (`DibsWaitTimeout`): retry later |
| The caller sent a stale version | `409 {error: "stale", version}` |
| The hold or session ended during the request | `409 {error: "your edit session ended; reload"}` |
| Dibs is unreachable | `503 {error: "dibs_unavailable"}` (fail closed) |
| The caller hung up while queued | nothing is sent; the wait ends within 200 ms |

## Notes on the choices

- A person's save does **not** use `dibs.guard(...)`: the claim already is the hold, and asking again as the same
  person would hand back the same hold and end it at the end of the request. Agents and jobs have no session, so
  for them `dibs.hold(key, opts, body)` (or `dibs.guard` on a route) is exactly right.
- `If-Match` is the version check from [integrate.md](integrate.md). A person who claimed, thought for a minute
  and saved with the version they read gets `200`, because nobody else could write in between.
- Sessions live in the memory of one backend process. With several backend instances, route a person's
  `/claim`, `PUT` and `/release` to the same instance (sticky by user), or keep the lease on the instance that
  made it and store only the claim in your database.

## Run it

```sh
cd examples/notes-sidecar-react-ts/server
npm install && npm run build && npm start     # dibsd must be running on 127.0.0.1:7878
```
