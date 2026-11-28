# Example: the advanced notes app (live view, urgency, promotion)

The [basic sidecar example](example-react-sidecar.md) makes writers take turns. This one adds what you need when
people, AI agents and jobs all edit the same note at once and the **order** starts to matter:

| Need | Dibs feature | Where |
|---|---|---|
| Show who has the note open, who waits and every committed change, live | `observe` (read presence) | `GET /api/notes/:id/events` (Server-Sent Events) |
| A job must not sit behind agents that can wait | `urgency: "high"` on the hold | `PUT` with `X-Urgency: high` |
| A person decides an agent should go first | `reprioritize`, audited by Dibs | `POST /api/notes/:id/promote` |
| Explain the order to the user | `queue()`: promotion order with a reason | `GET /api/notes/:id/queue` |
| A one-field patch should not wait behind a long rewrite | `short: true`, may cut in under a cap | `PUT` with `X-Work: short` |
| A caller that hangs up must not hold a place in line | `signal` tied to `res.on("close")` | every `PUT` |
| A read shows the lock state, and keeps working if Dibs is away | `status` + `queue` in a `dibs` block | `GET /api/notes/:id` |
| The caller is told how long the line is | `queue_depth` on the 423 | `POST /claim` |

Everything else (edit sessions for people, the version check, fail closed) is unchanged from the
[backend](example-react-sidecar-backend.md).

The files are in [examples/notes-sidecar-react-ts](../examples/notes-sidecar-react-ts/): `server/src/advanced.ts`,
`server/src/scenario.ts` and `web/src/advanced/`. The server and the scripted run were run against a real `dibsd`
(output below). The web part type-checks and builds with Vite; `examples/notes-sidecar-react-ts/e2e` drives it in a real browser against the TypeScript, Python and Java backends.

## How the order is decided

Dibs keeps one line per note. A waiter's place comes from four rules, in this order:

1. **Urgent first.** A waiter with `urgency: "high"` goes ahead of every `normal` waiter.
2. **Aged.** A `normal` waiter that has waited `age_to_high_ms` (default 5 minutes) counts as high, so a stream of
   urgent work cannot starve it.
3. **Short work cuts in.** Inside one urgency level, a waiter that said `short: true` may go ahead of others, up to
   a cap, so a one-field patch does not wait behind ten rewrites.
4. **Arrival order** for everything else.

`queue()` returns the line in that order, and each entry says which rule put it there (`why`: `urgent`, `aged`,
`cut_in`, `fifo`). `status().queue` is something else: the raw arrival list. Show users `queue()`.

A person (or anything with the right to call it) can move a *queued* waiter up with `reprioritize`. It is
refused for a claim that already holds the note, and Dibs audits it as `reprioritized`, so "who pushed whom" is
recoverable. The grant never changes the rule that the **owner keeps the note until it lets go**: promotion
changes who is next, not who has it now.

## The server: what changes

This is the diff of `advanced.ts` against the basic `index.ts`:

```diff
@@ -1,2 +1,9 @@
+// The notes API from index.ts, plus what you add when humans, agents and jobs all edit at once:
+//   - a live view per open page (Server-Sent Events fed by a Dibs observer): who is looking, who is
+//     waiting and in which order, every committed change;
+//   - urgency: a job can say "this one is urgent" and goes ahead of waiting agents;
+//   - promotion: anyone (here: any request) can move a waiting caller up, and the page sees it at once;
+//   - a queue endpoint that shows the promotion order and why each waiter sits where it does.
+// Everything else (edit sessions for people, the version check, fail closed) is unchanged.
 import express, { NextFunction, Request, Response } from "express";
 import { connect, Actor, ActorKind, DibsAborted, DibsBusy, DibsUnavailable, DibsWaitTimeout, Lease } from "@mstransky/dibs-lock";
@@ -16,24 +23,15 @@ app.use((req: Request, _res: Response, next: NextFunction) => {
 });
 const actorOf = (req: Request) => (req as any).actor as Actor;
-
-app.get("/api/notes/:id", (req, res) => {
-  const note = notes.get(req.params.id) ?? { text: "", version: 0 };
-  res.json({ id: req.params.id, ...note });
-});
+const keyOf = (id: string) => `note/${id}`;
 
 async function main() {
   const dibs = await connect(); // $DIBS_ENDPOINT, else 127.0.0.1:7878; fails at startup if Dibs is not there
 
-  // ---- edit sessions: one Dibs hold per (person, note), kept alive by the tab's pings ----
+  // ---- edit sessions for people (as in index.ts) ----
   const sessions = new Map<string, { lease: Lease; lastSeen: number }>();
   const sk = (a: Actor, id: string) => `${a.id}|${id}`;
-  const SESSION_IDLE_MS = 30_000;
-
   setInterval(() => {
     for (const [k, s] of sessions) {
-      if (s.lease.isLost || Date.now() - s.lastSeen > SESSION_IDLE_MS) {
-        sessions.delete(k);
-        void s.lease.release();
-      }
+      if (s.lease.isLost || Date.now() - s.lastSeen > 30_000) { sessions.delete(k); void s.lease.release(); }
     }
   }, 5_000).unref();
@@ -43,5 +41,5 @@ async function main() {
     if (e instanceof DibsBusy) {
       res.set("Retry-After", String(Math.max(1, Math.ceil(e.expiresInMs / 1000))));
-      return res.status(423).json({ error: "locked", owner: e.owner && { id: e.owner.id, kind: e.owner.kind } });
+      return res.status(423).json({ error: "locked", owner: e.owner && { id: e.owner.id, kind: e.owner.kind }, queue_depth: e.queueDepth });
     }
     if (e instanceof DibsWaitTimeout) return res.status(423).json({ error: "locked" });                 // still held after the whole wait;
@@ -50,13 +48,24 @@ async function main() {
   };
 
-  // ---- who is editing right now. Separate from the note, so reading a note never needs Dibs. ----
+  // ---- NEW: a read carries a `dibs` block (owner, viewers, queue). Reads keep working if Dibs is away. ----
+  app.get("/api/notes/:id", async (req, res) => {
+    const note = notes.get(req.params.id) ?? { text: "", version: 0 };
+    try {
+      const rec = await dibs.status(keyOf(req.params.id));
+      const queue = await dibs.queue(keyOf(req.params.id));
+      res.json({ id: req.params.id, ...note, dibs: { owner: rec?.owner?.actor ?? null, viewers: rec?.viewers ?? [], queue } });
+    } catch (e) {
+      if (e instanceof DibsUnavailable) return res.json({ id: req.params.id, ...note, dibs: null });
+      throw e;
+    }
+  });
+
   app.get("/api/notes/:id/claim", async (req, res) => {
     try {
-      const rec = await dibs.status(`note/${req.params.id}`);
+      const rec = await dibs.status(keyOf(req.params.id));
       res.json({ claim: rec?.owner ? { by: rec.owner.actor.id, kind: rec.owner.actor.kind } : null });
     } catch (e) { refuse(res, e); }
   });
 
-  // ---- start (or keep alive) an edit session ----
   app.post("/api/notes/:id/claim", async (req, res) => {
     const actor = actorOf(req);
@@ -65,6 +74,5 @@ async function main() {
     if (s && !s.lease.isLost) { s.lastSeen = Date.now(); return res.json({ claim: { by: actor.id, kind: actor.kind } }); }
     try {
-      // queue: false, so the person is told at once who has it. The hold lasts 15 s without the backend and is renewed for you.
-      const lease = await dibs.hold(`note/${req.params.id}`, { queue: false, window: 15, actor });
+      const lease = await dibs.hold(keyOf(req.params.id), { queue: false, window: 15, actor });
       sessions.set(k, { lease, lastSeen: Date.now() });
       res.json({ claim: { by: actor.id, kind: actor.kind } });
@@ -80,5 +88,45 @@ async function main() {
   });
 
-  // ---- write. Your version check stays: Dibs orders writers, it does not make a write correct. ----
+  // ---- NEW: who is next, and why ----
+  app.get("/api/notes/:id/queue", async (req, res) => {
+    try { res.json({ queue: await dibs.queue(keyOf(req.params.id)) }); } catch (e) { refuse(res, e); }
+  });
+
+  // ---- NEW: promotion. A person moves a waiting agent or job up. Only queued claims can be promoted. ----
+  app.post("/api/notes/:id/promote", async (req, res) => {
+    const key = keyOf(req.params.id);
+    try {
+      const who = String(req.body?.actor ?? "");
+      const waiter = (await dibs.queue(key)).find((w) => w.actor === who);
+      if (!waiter) return res.status(404).json({ error: "not waiting" });
+      await dibs.reprioritize(key, waiter.token, "high", actorOf(req));   // audited by Dibs as `reprioritized`
+      res.json({ ok: true, queue: await dibs.queue(key) });
+    } catch (e) { refuse(res, e); }
+  });
+
+  // ---- NEW: live view. One stream per open page, fed by a Dibs observer (read presence). ----
+  app.get("/api/notes/:id/events", async (req, res) => {
+    const key = keyOf(req.params.id);
+    const emit = (name: string, data: unknown) => { if (!res.writableEnded) res.write(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`); };
+    res.set({ "content-type": "text/event-stream", "cache-control": "no-cache", connection: "keep-alive" });
+    res.flushHeaders();                            // before observing: the observer's first events arrive during the call
+    try {
+      const ob = await dibs.observe(key, {
+        actor: actorOf(req),                       // the viewer shows up in `status().viewers`, and as `viewer_joined`
+        window: 15,
+        onEvent: (e) => {
+          if (e.event === "queue_changed") emit("queue", { depth: e.depth, queue: e.queue, bypassed_by: e.bypassed_by });
+          else if (e.event === "changed") emit("changed", { by: e.token, ...e.change });
+          else if (e.event === "viewer_joined" || e.event === "viewer_left") emit("presence", e);
+          else if (e.event === "granted" || e.event === "ended") emit("owner", e);
+        },
+        onGap: async () => emit("reload", await dibs.status(key)),   // changes were missed: tell the page to re-read
+      });
+      emit("hello", { queue: await dibs.queue(key), record: await dibs.status(key) });
+      req.on("close", () => void ob.close());      // the tab closed: leave
+    } catch { res.end(); }                         // Dibs is away: the page falls back to polling
+  });
+
+  // ---- write. The version check stays yours. ----
   app.put("/api/notes/:id", async (req, res) => {
     const actor = actorOf(req);
@@ -97,15 +145,23 @@ async function main() {
     try {
       const s = sessions.get(sk(actor, id));
-      if (s) {                                   // the person is in an edit session: they already hold the note
+      if (s) {
         if (s.lease.isLost) return res.status(409).json({ error: "your edit session ended; reload" });
         s.lastSeen = Date.now();
         write();
-      } else {                                   // an agent or a job: hold it for this one write, wait up to 10 s in line
-        const gone = new AbortController();      // the caller hangs up while queued: leave the line, write nothing
+        if (res.statusCode === 200) s.lease.report(notes.get(id)!.version, ["text"]);   // observers see `changed` when the session ends
+      } else {
+        // an agent or a job: wait in line (up to 30 s). `X-Urgency: high` goes ahead of normal waiters; `short`
+        // work (a one-field patch) may cut in under a cap. Leaves the line at once if the caller hangs up.
+        const gone = new AbortController();
         res.on("close", () => gone.abort());
-        await dibs.hold(`note/${id}`, { actor, window: 10, waitTimeout: 10, signal: gone.signal }, async (lease) => {
+        await dibs.hold(keyOf(id), {
+          actor, window: 10, waitTimeout: 30, signal: gone.signal,
+          urgency: req.header("x-urgency") === "high" ? "high" : "normal",
+          short: req.header("x-work") === "short",
+          intent: ["text"],
+        }, async (lease) => {
           if (lease.isLost) { res.status(409).json({ error: "hold ended; retry" }); return; }
           write();
-          lease.report(notes.get(id)!.version, ["text"]);
+          if (res.statusCode === 200) lease.report(notes.get(id)!.version, ["text"]);   // sent with the release: observers see `changed`
         });
       }
@@ -113,5 +169,5 @@ async function main() {
   });
 
-  app.listen(3000, "127.0.0.1", () => console.log("notes api on 127.0.0.1:3000"));
+  app.listen(3000, "127.0.0.1", () => console.log("notes api (advanced) on 127.0.0.1:3000"));
 }
 main();
```

### The live stream, in detail

`GET /api/notes/:id/events` opens one observer per open page.

- **Headers first.** The observer's first events arrive *during* the `observe` call, so the response headers are
  flushed before it starts (writing after the headers are sent is an error in Express).
- **The actor is the viewer.** The page shows up in `status().viewers` and as `viewer_joined` on every other
  page. Two tabs of the same person share one viewer claim, so a person does not count twice.
- **Events become SSE names**: `queue_changed` → `queue`, `changed` → `changed`, `viewer_joined`/`viewer_left` →
  `presence`, `granted`/`ended` → `owner`. A `hello` event carries the queue and the record so the page can draw
  immediately.
- **A dropped connection is repaired by the SDK**: it takes the viewer claim again and replays the `changed`
  events it missed, each once. If the missed events cannot be replayed (the server's log no longer has them),
  `onGap` fires and the server sends `reload`: the page re-reads the note from your database. Dibs carries
  *that something changed*, never the data, so your database stays the truth.
- **The tab closes** → `req.on("close")` closes the observer, which sends `leave`.
- **Dibs is away** → the handler ends the response; the browser's `EventSource` retries by itself, and the page
  can fall back to polling `GET /api/notes/:id`.

Viewers never queue and never block anyone: they are presence, not locks.

### Writes from agents and jobs

```ts
await dibs.hold(keyOf(id), {
  actor, window: 10, waitTimeout: 30, signal: gone.signal,
  urgency: req.header("x-urgency") === "high" ? "high" : "normal",
  short: req.header("x-work") === "short",
  intent: ["text"],
}, async (lease) => { ... lease.report(version, ["text"]) });
```

- `waitTimeout: 30` is how long this caller will wait. Past it, the caller gets `423`.
- `intent: ["text"]` says which fields the caller means to change. It is recorded with the claim, so an operator
  looking at the key can see what each waiter is about to do.
- `lease.report(version, ["text"])` is sent **with the release**, so observers see `changed` at the moment the
  hold ends, after your commit, not before.
- The report is sent only after a **successful** write. A write refused by the version check (409) reports
  nothing: the scripted run caught this bug in the first version of the example, where refused writes still
  announced a change.

## The web part

Open `http://localhost:5173/#advanced` while the server and `dibs` run (`npm run dev` in `web/`).

| File | What it does |
|---|---|
| `useLive.ts` | One `EventSource` per page. Keeps `queue`, `viewers`, `owner` and the last version; calls `onChanged` when someone else saved, or when events were missed |
| `QueuePanel.tsx` | Draws who is editing, who waits and why in that order; a **Go first** button calls `/promote` |
| `AppAdvanced.tsx` | The basic screen from the sidecar example (with its edit gate) next to the panel. A committed change by someone else remounts the screen so it re-reads |

## Run it

```sh
cargo build -p dibsd                                  # from the repository root
target/debug/dibsd --dev --listen 127.0.0.1:7878 &
cd examples/notes-sidecar-react-ts/server
npm install && npm run build
npm run start:advanced &                              # the API on 127.0.0.1:3000
npm run scenario                                      # the scripted run below
cd ../web && npm install && npm run dev               # the screen, then open /#advanced
```

## The scripted run

`npm run scenario` plays this out with real HTTP calls (times in ms, trimmed). `bob` is a person editing, `carol`
only watches the stream, the others are an agent (`summarizer`, `linter`) and a job (`nightly`).

```
   28 ms  carol sees  viewer_joined carol
   62 ms  bob         starts editing
   71 ms  carol sees  queue: summarizer(fifo)
  392 ms  carol sees  queue: summarizer(fifo) > linter(fifo)
  689 ms  carol sees  queue: nightly(urgent) > summarizer(fifo) > linter(fifo)     <- the job arrived last, went first
 1202 ms  bob         promotes linter
 1207 ms  carol sees  queue: linter(urgent) > nightly(urgent) > summarizer(fifo)   <- a person moved an agent up
 1521 ms  bob         stops editing
 1596 ms  linter      write answered 200 version 1
 1598 ms  carol sees  note changed: version 1 (fields text)
 1600 ms  nightly     write answered 409 (stale)
 1601 ms  summarizer  write answered 409 (stale)
```

Read the end of it twice. **Dibs decided the order**: the linter went first because a person promoted it. **The
version check decided what was correct**: all three writers had read version 0, so only the first could win and
the other two were refused with `409`. Dibs never makes a write correct; it makes sure writers take turns, and
tells you who they are.

## What this does not do

- **No authentication.** The actor comes from `X-User` headers. Take it from your session, and keep port 7878
  private to the server (a sidecar is reachable only from the backend).
- **Promotion is open to any caller here.** In your app, check that the caller may promote (a role, an owner
  of the note) before calling `reprioritize`; Dibs records who did it but does not decide who may.
- **A single `dibsd`.** A sidecar gives no high availability for Dibs; see [deploy.md](deploy.md).
- **Sessions live in one backend process** (see the [backend notes](example-react-sidecar-backend.md)).
- **The page does not show a spinner or retry for a lost event stream beyond what `EventSource` does by itself.**
