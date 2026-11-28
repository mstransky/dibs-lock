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
  // eslint-disable-next-line dibs-lock/version-check -- dibs-lint-ignore: takes the edit session only; the PUT below does the write and checks the version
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
