// The notes API from index.ts, plus what you add when humans, agents and jobs all edit at once:
//   - a live view per open page (Server-Sent Events fed by a Dibs observer): who is looking, who is
//     waiting and in which order, every committed change;
//   - urgency: a job can say "this one is urgent" and goes ahead of waiting agents;
//   - promotion: anyone (here: any request) can move a waiting caller up, and the page sees it at once;
//   - a queue endpoint that shows the promotion order and why each waiter sits where it does.
// Everything else (edit sessions for people, the version check, fail closed) is unchanged.
import express, { NextFunction, Request, Response } from "express";
import { connect, Actor, ActorKind, DibsAborted, DibsBusy, DibsUnavailable, DibsWaitTimeout, Lease } from "dibs-lock";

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
const keyOf = (id: string) => `note/${id}`;

async function main() {
  const dibs = await connect(); // $DIBS_ENDPOINT, else 127.0.0.1:7878; fails at startup if Dibs is not there

  // ---- edit sessions for people (as in index.ts) ----
  const sessions = new Map<string, { lease: Lease; lastSeen: number }>();
  const sk = (a: Actor, id: string) => `${a.id}|${id}`;
  setInterval(() => {
    for (const [k, s] of sessions) {
      if (s.lease.isLost || Date.now() - s.lastSeen > 30_000) { sessions.delete(k); void s.lease.release(); }
    }
  }, 5_000).unref();

  const refuse = (res: Response, e: unknown) => {
    if (e instanceof DibsAborted) return;                                 // the caller is gone: nobody to answer
    if (e instanceof DibsBusy) {
      res.set("Retry-After", String(Math.max(1, Math.ceil(e.expiresInMs / 1000))));
      return res.status(423).json({ error: "locked", owner: e.owner && { id: e.owner.id, kind: e.owner.kind }, queue_depth: e.queueDepth });
    }
    if (e instanceof DibsWaitTimeout) return res.status(423).json({ error: "locked" });                 // still held after the whole wait;
    if (e instanceof DibsUnavailable) return res.status(503).json({ error: "dibs_unavailable" }); // fail closed
    throw e;
  };

  // ---- NEW: a read carries a `dibs` block (owner, viewers, queue). Reads keep working if Dibs is away. ----
  app.get("/api/notes/:id", async (req, res) => {
    const note = notes.get(req.params.id) ?? { text: "", version: 0 };
    try {
      const rec = await dibs.status(keyOf(req.params.id));
      const queue = await dibs.queue(keyOf(req.params.id));
      res.json({ id: req.params.id, ...note, dibs: { owner: rec?.owner?.actor ?? null, viewers: rec?.viewers ?? [], queue } });
    } catch (e) {
      if (e instanceof DibsUnavailable) return res.json({ id: req.params.id, ...note, dibs: null });
      throw e;
    }
  });

  app.get("/api/notes/:id/claim", async (req, res) => {
    try {
      const rec = await dibs.status(keyOf(req.params.id));
      res.json({ claim: rec?.owner ? { by: rec.owner.actor.id, kind: rec.owner.actor.kind } : null });
    } catch (e) { refuse(res, e); }
  });

  app.post("/api/notes/:id/claim", async (req, res) => {
    const actor = actorOf(req);
    const k = sk(actor, req.params.id);
    const s = sessions.get(k);
    if (s && !s.lease.isLost) { s.lastSeen = Date.now(); return res.json({ claim: { by: actor.id, kind: actor.kind } }); }
    try {
      const lease = await dibs.hold(keyOf(req.params.id), { queue: false, window: 15, actor });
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

  // ---- NEW: who is next, and why ----
  app.get("/api/notes/:id/queue", async (req, res) => {
    try { res.json({ queue: await dibs.queue(keyOf(req.params.id)) }); } catch (e) { refuse(res, e); }
  });

  // ---- NEW: promotion. A person moves a waiting agent or job up. Only queued claims can be promoted. ----
  app.post("/api/notes/:id/promote", async (req, res) => {
    const key = keyOf(req.params.id);
    try {
      const who = String(req.body?.actor ?? "");
      const waiter = (await dibs.queue(key)).find((w) => w.actor === who);
      if (!waiter) return res.status(404).json({ error: "not waiting" });
      await dibs.reprioritize(key, waiter.token, "high", actorOf(req));   // audited by Dibs as `reprioritized`
      res.json({ ok: true, queue: await dibs.queue(key) });
    } catch (e) { refuse(res, e); }
  });

  // ---- NEW: live view. One stream per open page, fed by a Dibs observer (read presence). ----
  app.get("/api/notes/:id/events", async (req, res) => {
    const key = keyOf(req.params.id);
    const emit = (name: string, data: unknown) => { if (!res.writableEnded) res.write(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`); };
    res.set({ "content-type": "text/event-stream", "cache-control": "no-cache", connection: "keep-alive" });
    res.flushHeaders();                            // before observing: the observer's first events arrive during the call
    try {
      const ob = await dibs.observe(key, {
        actor: actorOf(req),                       // the viewer shows up in `status().viewers`, and as `viewer_joined`
        window: 15,
        onEvent: (e) => {
          if (e.event === "queue_changed") emit("queue", { depth: e.depth, queue: e.queue, bypassed_by: e.bypassed_by });
          else if (e.event === "changed") emit("changed", { by: e.token, ...e.change });
          else if (e.event === "viewer_joined" || e.event === "viewer_left") emit("presence", e);
          else if (e.event === "granted" || e.event === "ended") emit("owner", e);
        },
        onGap: async () => emit("reload", await dibs.status(key)),   // changes were missed: tell the page to re-read
      });
      emit("hello", { queue: await dibs.queue(key), record: await dibs.status(key) });
      req.on("close", () => void ob.close());      // the tab closed: leave
    } catch { res.end(); }                         // Dibs is away: the page falls back to polling
  });

  // ---- write. The version check stays yours. ----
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
      if (s) {
        if (s.lease.isLost) return res.status(409).json({ error: "your edit session ended; reload" });
        s.lastSeen = Date.now();
        write();
        if (res.statusCode === 200) s.lease.report(notes.get(id)!.version, ["text"]);   // observers see `changed` when the session ends
      } else {
        // an agent or a job: wait in line (up to 30 s). `X-Urgency: high` goes ahead of normal waiters; `short`
        // work (a one-field patch) may cut in under a cap. Leaves the line at once if the caller hangs up.
        const gone = new AbortController();
        res.on("close", () => gone.abort());
        await dibs.hold(keyOf(id), {
          actor, window: 10, waitTimeout: 30, signal: gone.signal,
          urgency: req.header("x-urgency") === "high" ? "high" : "normal",
          short: req.header("x-work") === "short",
          intent: ["text"],
        }, async (lease) => {
          if (lease.isLost) { res.status(409).json({ error: "hold ended; retry" }); return; }
          write();
          if (res.statusCode === 200) lease.report(notes.get(id)!.version, ["text"]);   // sent with the release: observers see `changed`
        });
      }
    } catch (e) { refuse(res, e); }
  });

  app.listen(3000, "127.0.0.1", () => console.log("notes api (advanced) on 127.0.0.1:3000"));
}
main();
