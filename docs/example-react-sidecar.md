# Example: Node/TypeScript backend, React frontend, Dibs as a sidecar

A small notes app where people, AI agents and jobs edit the same note. The
backend is Express in TypeScript, the frontend is React, and `dibsd` runs on the
same server as the backend (a sidecar, not a separate Dibs cluster). The backend
code below was type-checked and run against a real `dibsd` (claim, who-has-it,
423 for another actor, write, stale version 409, release, write by an agent). The
React code was type-checked only, and the deploy files were not run.

The same files are in [examples/notes-sidecar-react-ts](../examples/notes-sidecar-react-ts/), together with an
**advanced** server (live view of who is looking and waiting, urgency, promoting a
waiting agent) and a scripted run of a person, two agents and a job.

What you get:

- A person who opens a note for editing **claims** it. Agents and jobs that
  try to write meanwhile get `423` with the name of who is editing, or wait in line.
- The claim stays alive while the browser tab is open and **frees itself** when
  it is closed or the backend dies.
- The person's save is never refused because someone else got in first, and a
  stale version is still refused by your own version check (Dibs does not
  replace it).
- The page shows "Bob (autonomous) is editing" with a coloured frame, without any
  extra service, and all of it comes from one React wrapper (`withDibs`).

## How the pieces sit

![Browser, nginx, Express and dibsd on one server; dibsd listens on loopback only](img/sidecar-architecture.svg)

Only the backend talks to `dibsd`. Port 7878 is bound to loopback, so there is
nothing to firewall and no auth to add (Dibs has none yet). The browser never
connects to Dibs.

The trade-off of a sidecar: it is one server. If the server is down, the app is
down anyway, and a restart loses nothing that matters, because a lease is only
as long as the editing session (with `--data` the token counter survives too).
You do not get Dibs HA from this layout. When the app itself runs on several
servers, move to the cluster in [deploy.md](deploy.md#ha-milestone-3) and point
`DIBS_ENDPOINT` at it; the code below does not change.

## What changes when you add Dibs

The app starts as a plain notes app with the version check (`If-Match`), where
two writers can only find out about each other by getting a `409` after the
fact. Dibs adds one thing: **who is working on the note right now, and a line
for the next one**. This is what the screen looks like after the change:

![The note screen in three states: free, you are editing, an agent is editing](img/ui-states.svg)

### Step 1: the smallest change (backend only, about a dozen lines)

Guard the write. Nothing else in the app moves: same routes, same version
check, same frontend. An agent or a job that hits a busy note now waits up to
10 seconds in line instead of racing, and gets `423` if it is still held.

```diff
 import express, { NextFunction, Request, Response } from "express";
+import { connect, Actor, ActorKind, DibsAborted, DibsUnavailable, DibsWaitTimeout } from "dibs-lock";
 ...
+let dibs: Awaited<ReturnType<typeof connect>>;
 const app = express();
 ...
-  const kind = String(req.header("x-user-kind") ?? "human");
+  const kind = String(req.header("x-user-kind") ?? "human") as ActorKind;   // must be human | assisted | autonomous | code
 ...
-app.put("/api/notes/:id", (req, res) => {
+app.put("/api/notes/:id", async (req, res) => {
   const id = req.params.id;
   const sent = Number(String(req.header("if-match") ?? "").replace(/"/g, ""));
   if (!Number.isInteger(sent)) return res.status(428).json({ error: "send If-Match with the version you read" });

+  const gone = new AbortController();                                  // the caller hangs up while queued: leave the line
+  res.on("close", () => gone.abort());
+  try {
+    await dibs.hold(`note/${id}`, { actor: (req as any).actor as Actor, waitTimeout: 10, signal: gone.signal }, () => {
       const cur = notes.get(id) ?? { text: "", version: 0 };
       if (cur.version !== sent) return res.status(409).json({ error: "stale", version: cur.version });   // unchanged
       const next = { text: String(req.body.text ?? ""), version: cur.version + 1 };
       notes.set(id, next);
       res.json(next);
+    });
+  } catch (e) {
+    if (e instanceof DibsAborted) return;                                 // the caller is gone: nobody to answer
+    if (e instanceof DibsWaitTimeout) return res.status(423).json({ error: "locked" });                 // still held after 10 s
+    if (e instanceof DibsUnavailable) return res.status(503).json({ error: "dibs_unavailable" });       // fail closed
+    throw e;
+  }
 });

-app.listen(3000, "127.0.0.1", () => console.log("notes api on 127.0.0.1:3000"));
+connect().then((c) => { dibs = c; app.listen(3000, "127.0.0.1", () => console.log("notes api on 127.0.0.1:3000")); });
```

(Re-indentation of the body is left out of the diff. This exact variant was
run against a real `dibsd`: a free note answers `200`, a stale version `409`,
and a note held by someone else `423` after waiting the 10 seconds.)

What each added piece is for:

| Added | Why |
|---|---|
| `connect()` at startup | One TCP connection to `dibsd`, shared by every request. Startup fails if Dibs is not there. |
| `dibs.hold(key, opts, body)` | Waits in line (FIFO), runs `body`, renews the hold while it runs, releases it when `body` returns or throws. |
| `key = note/<id>` | The thing people fight over. Use the aggregate root, as in [integrate.md](integrate.md). |
| `actor` with a kind | Dibs tells a person from an agent from a job. Callers with the same actor id are the same actor and never queue behind each other. |
| `DibsWaitTimeout` → `423` | The caller learns it was held for the whole wait and can retry. |
| `DibsUnavailable` → `503` | Fail closed: no coordination, no write. Reads still work. |
| *Unchanged:* the `409` check | Dibs orders writers; it never decides whether a write is correct (ADR 0003). |

That is the whole change for agents and jobs. For a person with a form open
for a minute, the hold has to outlive one request, which is step 2.

### How long can a caller wait in the queue?

In this example an agent's or job's request **stays open** while it waits: the
Express handler is suspended inside `dibs.hold(...)`, and behind it the SDK has
a queued claim at Dibs that it renews for you (every window/3) so Dibs does not
drop it. A queued caller therefore costs one open HTTP request and one queue
slot, not a thread. What ends the wait:

| Ends the wait | What the caller sees |
|---|---|
| It reaches the front of the line | The write runs (a normal `200`, or your `409`). |
| `waitTimeout` (10 s here) | `DibsWaitTimeout`, which the example turns into `423`. The SDK tells Dibs to `leave`, so no ghost stays in the line. |
| The line is full (`--max-queue`) | An immediate `queue_full` error. |
| The app server dies or loses its connection to Dibs | The renewals stop and Dibs drops the queued claim (it never grants to someone who is gone). |
| The browser, nginx or a load balancer gives up (nginx `proxy_read_timeout` is 60 s by default) | The `close` event aborts the wait: the SDK leaves the line within 200 ms and throws `DibsAborted`, and the handler sends nothing. Without the `signal` the handler keeps waiting and writes for a caller who left (tested: the "ghost" write happens). |

Dibs itself puts no limit on the wait. The SDK waits forever if you pass no
`waitTimeout`, so always set one that is shorter than your proxy timeout. For a
person who may need to wait for minutes, do not hold an HTTP request open at
all: use `queue: false` (as the claim route does), show who has it, and let
them retry or be notified.

### Step 2: edit sessions (a person claims the note while the form is open)

The rest of this page is that version. Compared with step 1:

- the backend gets `POST /claim` (it starts the claim and doubles as the
  keep-alive), `POST /release`, and `GET /claim` (who has the note), plus a small
  `sessions` map that keeps one Dibs hold per (person, note) and a 5-second
  sweep that releases sessions whose tab went quiet. `GET /notes/:id` is
  untouched, so reading a note never depends on Dibs;
- `PUT` from someone in a session reuses their hold; everyone else does what
  step 1 does.

```mermaid
sequenceDiagram
    participant A as Alice's tab
    participant B as Backend
    participant D as dibsd
    participant G as Agent (bob)
    A->>B: POST /claim
    B->>D: acquire note/1 (alice, human)
    D-->>B: owner (token 7)
    B-->>A: 200 claim
    G->>B: PUT /notes/1 (bob, autonomous)
    B->>D: acquire note/1 (bob), waits in line
    A->>B: POST /claim (every 10 s, keep-alive)
    A->>B: PUT /notes/1, If-Match "0"
    B->>B: version check passes, write
    B-->>A: 200
    A->>B: POST /release
    B->>D: release note/1
    D-->>B: granted to bob (FIFO)
    B->>B: bob's write runs, version check
    B-->>G: 200 or 409
```


(In step 1 as written, Bob gives up with `423` after 10 seconds if Alice is still
editing; raise `waitTimeout` for jobs that can wait longer.)

If Alice closes the tab instead of saving, the pings stop, the backend's
sweep releases the hold after 30 seconds, and Bob goes next. If the backend
itself dies, the connection to `dibsd` drops and the hold ends within its
15-second window.

On the React side everything Dibs-related lives in **one wrapper**, so a screen
stays a plain screen. The screen only gains three optional props (`canEdit`,
`onStartEdit`, `onEndEdit`; type `EditGate`), and `withDibs` fills them in:

```tsx
const NoteWithDibs = withDibs(Note);          // App.tsx: the only line that mentions Dibs
<NoteWithDibs id="1" />                       // instead of <Note id="1" />
```

`withDibs` (in `withDibs.tsx`) owns the claim, the 3-second "who has it" check,
the 10-second keep-alive, the release on close, and the banner and border
styling (`dibs.css`). Delete the one line and the app is the plain app again.

What the plain `useNote.ts` and `Note.tsx` gain to be wrappable (nothing else
in them changes):

```diff
@@ -1,10 +1,10 @@
 // web/src/useNote.ts
 import { useCallback, useEffect, useRef, useState } from "react";
-import { call } from "./api";
+import { call, EditGate } from "./api";
 
 type Loaded = { text: string; version: number };
 
-export function useNote(id: string) {
+export function useNote(id: string, gate: EditGate = {}) {
   const [note, setNote] = useState<Loaded | null>(null);
   const [editing, setEditing] = useState(false);
   const [message, setMessage] = useState("");
@@ -19,6 +19,7 @@
   useEffect(() => { void load(); }, [load]);
 
   const startEditing = async () => {
+    if (gate.onStartEdit && !(await gate.onStartEdit())) return;
     const fresh = await load();
     seen.current = fresh?.version ?? 0;
     setMessage("");
@@ -27,11 +28,11 @@
 
   const save = async (text: string) => {
     const r = await call("PUT", `/api/notes/${id}`, { text }, { "if-match": `"${seen.current}"` });
-    if (r.status === 200) { setNote(r.body); setEditing(false); setMessage("Saved."); }
+    if (r.status === 200) { setNote(r.body); setEditing(false); setMessage("Saved."); gate.onEndEdit?.(); }
     else if (r.status === 409) setMessage("The note changed under you. Reload it and redo your edit.");
     else setMessage("Could not save. Nothing was lost on screen; try again.");
   };
 
-  const cancel = () => setEditing(false);
+  const cancel = () => { setEditing(false); gate.onEndEdit?.(); };
   return { note, editing, message, startEditing, save, cancel };
 }
```

```diff
@@ -1,9 +1,10 @@
 // web/src/Note.tsx
 import { useState } from "react";
+import { EditGate } from "./api";
 import { useNote } from "./useNote";
 
-export function Note({ id }: { id: string }) {
-  const { note, editing, message, startEditing, save, cancel } = useNote(id);
+export function Note({ id, canEdit = true, onStartEdit, onEndEdit }: { id: string } & EditGate) {
+  const { note, editing, message, startEditing, save, cancel } = useNote(id, { onStartEdit, onEndEdit });
   const [draft, setDraft] = useState("");
   if (!note) return <p>Loading…</p>;
 
@@ -18,7 +19,7 @@
       ) : (
         <>
           <pre>{note.text || "(empty)"}</pre>
-          <button onClick={async () => { setDraft(note.text); await startEditing(); }}>Edit</button>
+          <button disabled={!canEdit} onClick={async () => { setDraft(note.text); await startEditing(); }}>Edit</button>
         </>
       )}
     </section>
```

Without the wrapper those props are simply not passed: `canEdit` defaults to
`true` and the two callbacks do not exist, so the screen works as before.

The full files follow.

## 1. Backend (full version, with edit sessions)

```sh
mkdir server && cd server
npm init -y
npm i express ./path/to/dibs/sdk/typescript   # the client (package dibs-lock; run `npm run build` there first; not on npm yet)
npm i -D typescript @types/express @types/node tsx
```

The design in one paragraph: the note's key is `note/<id>`. An **edit session**
is a Dibs hold that the backend keeps for the person while their tab pings
`/claim` every 10 seconds. If the pings stop for 30 seconds the backend lets the
hold go. A **plain write** (an agent or a job that never claimed) takes the hold
just for the one request. Either way the write goes through your version check.

```ts
// FILE: server/src/index.ts
import express, { NextFunction, Request, Response } from "express";
import { connect, Actor, ActorKind, DibsAborted, DibsBusy, DibsUnavailable, Lease } from "dibs-lock";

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

Notes on the choices:

- A person's save does **not** use `dibs.guard(...)`: the claim already is the
  hold, and asking again as the same person would hand back the same hold and
  end it at the end of the request. Agents and jobs have no session, so for them
  `dibs.hold(key, opts, body)` (or `dibs.guard` on a route) is exactly right.
- `If-Match` is the version check from [integrate.md](integrate.md). A person
  who claimed, thought for a minute and saved with the version they read gets
  `200`, because nobody else could write in between.
- Give agents and jobs their own actor names and kinds (`autonomous`, `code`):
  callers that all look like `anonymous` are one actor, so Dibs never makes
  them wait for each other.

## 2. Frontend (React, full version)

```sh
npm create vite@latest web -- --template react-ts
```

Five files in `web/src`. The first two are the plain app (with the optional
`EditGate` props from step 2), `withDibs.tsx` and `dibs.css` are everything
Dibs, and `App.tsx` joins them.

**`api.ts`**: fetch helper and the `EditGate` type (shared by both worlds).

```ts
// web/src/api.ts
const who = { "x-user": "alice", "x-user-kind": "human" }; // replace with your real session; the backend must not trust these

export async function call(method: string, path: string, body?: unknown, headers: Record<string, string> = {}) {
  const r = await fetch(path, {
    method,
    headers: { "content-type": "application/json", ...who, ...headers },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  return { status: r.status, body: await r.json().catch(() => null) };
}

/** What a screen offers so withDibs can wrap it. All optional: without the wrapper the screen behaves as before. */
export type EditGate = {
  canEdit?: boolean;                        // false while someone else is editing
  onStartEdit?: () => Promise<boolean>;     // false: the claim was refused, do not open the editor
  onEndEdit?: () => void;                   // after save or cancel
};
```

**`useNote.ts`**: load, edit, save with the version check.

```ts
// web/src/useNote.ts
import { useCallback, useEffect, useRef, useState } from "react";
import { call, EditGate } from "./api";

type Loaded = { text: string; version: number };

export function useNote(id: string, gate: EditGate = {}) {
  const [note, setNote] = useState<Loaded | null>(null);
  const [editing, setEditing] = useState(false);
  const [message, setMessage] = useState("");
  const seen = useRef(0); // the version the person started from

  const load = useCallback(async () => {
    const r = await call("GET", `/api/notes/${id}`);
    if (r.status === 200) setNote(r.body);
    return r.status === 200 ? (r.body as Loaded) : null;
  }, [id]);

  useEffect(() => { void load(); }, [load]);

  const startEditing = async () => {
    if (gate.onStartEdit && !(await gate.onStartEdit())) return;
    const fresh = await load();
    seen.current = fresh?.version ?? 0;
    setMessage("");
    setEditing(true);
  };

  const save = async (text: string) => {
    const r = await call("PUT", `/api/notes/${id}`, { text }, { "if-match": `"${seen.current}"` });
    if (r.status === 200) { setNote(r.body); setEditing(false); setMessage("Saved."); gate.onEndEdit?.(); }
    else if (r.status === 409) setMessage("The note changed under you. Reload it and redo your edit.");
    else setMessage("Could not save. Nothing was lost on screen; try again.");
  };

  const cancel = () => { setEditing(false); gate.onEndEdit?.(); };
  return { note, editing, message, startEditing, save, cancel };
}
```

**`Note.tsx`**: the screen. It does not import anything from Dibs.

```tsx
// web/src/Note.tsx
import { useState } from "react";
import { EditGate } from "./api";
import { useNote } from "./useNote";

export function Note({ id, canEdit = true, onStartEdit, onEndEdit }: { id: string } & EditGate) {
  const { note, editing, message, startEditing, save, cancel } = useNote(id, { onStartEdit, onEndEdit });
  const [draft, setDraft] = useState("");
  if (!note) return <p>Loading…</p>;

  return (
    <section>
      {message && <p role="alert">{message}</p>}
      {editing ? (
        <>
          <textarea value={draft} onChange={(e) => setDraft(e.target.value)} rows={8} />
          <button onClick={() => save(draft)}>Save</button> <button onClick={cancel}>Cancel</button>
        </>
      ) : (
        <>
          <pre>{note.text || "(empty)"}</pre>
          <button disabled={!canEdit} onClick={async () => { setDraft(note.text); await startEditing(); }}>Edit</button>
        </>
      )}
    </section>
  );
}
```

**`withDibs.tsx`**: the wrapper (HOC). All Dibs behaviour in the browser.

```tsx
// web/src/withDibs.tsx: the only place in the frontend that knows about Dibs
import { ComponentType, useCallback, useEffect, useState } from "react";
import { call, EditGate } from "./api";
import "./dibs.css";

type Claim = { by: string; kind: string } | null;

/** Wrap any screen that takes `{ id }` and the EditGate props: `const NoteWithDibs = withDibs(Note);` */
export function withDibs<P extends { id: string }>(Inner: ComponentType<P & EditGate>): ComponentType<P> {
  return function WithDibs(props: P) {
    const { id } = props;
    const [claim, setClaim] = useState<Claim>(null);   // who has the note right now
    const [mine, setMine] = useState(false);           // true while this tab is the editor
    const [notice, setNotice] = useState("");

    const refresh = useCallback(async () => {
      const r = await call("GET", `/api/notes/${id}/claim`);
      if (r.status === 200) setClaim(r.body.claim);
    }, [id]);

    // Not editing: look every 3 s for who has it.
    useEffect(() => {
      if (mine) return;
      void refresh();
      const t = setInterval(refresh, 3000);
      return () => clearInterval(t);
    }, [mine, refresh]);

    // Editing: ping every 10 s so the backend keeps the claim; closing the tab stops the pings and the claim frees itself.
    useEffect(() => {
      if (!mine) return;
      const t = setInterval(async () => {
        const r = await call("POST", `/api/notes/${id}/claim`);
        if (r.status !== 200) setNotice("Your claim ended. Saving may be refused: copy your text before reloading.");
      }, 10_000);
      const bye = () => navigator.sendBeacon?.(`/api/notes/${id}/release`); // best effort
      window.addEventListener("pagehide", bye);
      return () => { clearInterval(t); window.removeEventListener("pagehide", bye); };
    }, [mine, id]);

    const onStartEdit = async () => {
      const r = await call("POST", `/api/notes/${id}/claim`);
      if (r.status === 423) { setNotice(`${r.body.owner.id} (${r.body.owner.kind}) is editing this note.`); await refresh(); return false; }
      if (r.status !== 200) { setNotice("Editing is unavailable right now. Try again shortly."); return false; }
      setNotice("");
      setMine(true);
      return true;
    };

    const onEndEdit = () => {
      setMine(false);
      void call("POST", `/api/notes/${id}/release`).then(refresh);
    };

    const locked = !!claim && !mine;
    return (
      <div className={`dibs-frame ${locked ? "dibs-locked" : mine ? "dibs-mine" : ""}`}>
        {locked && <p className="dibs-banner" role="status">{claim!.by} ({claim!.kind}) is editing this note.</p>}
        {mine && <p className="dibs-banner" role="status">You are editing. Others wait until you save or cancel.</p>}
        {notice && <p className="dibs-notice" role="alert">{notice}</p>}
        <Inner {...props} canEdit={!locked} onStartEdit={onStartEdit} onEndEdit={onEndEdit} />
      </div>
    );
  };
}
```

**`dibs.css`**: the styling that comes with it (green frame while you edit, red while someone else does).

```css
/* web/src/dibs.css: all Dibs styling in one place */
.dibs-frame { border: 2px solid transparent; border-radius: 10px; padding: 12px; transition: border-color .2s, background .2s; }
.dibs-frame.dibs-mine { border-color: #15803d; background: #f0fdf4; }
.dibs-frame.dibs-locked { border-color: #b91c1c; background: #fef2f2; }
.dibs-banner { margin: 0 0 8px; font-size: 14px; font-weight: 600; }
.dibs-locked .dibs-banner { color: #991b1b; }
.dibs-mine .dibs-banner { color: #166534; }
.dibs-notice { margin: 0 0 8px; color: #92400e; font-size: 14px; }
.dibs-frame button:disabled { opacity: .5; cursor: not-allowed; }
```

**`App.tsx`**: one wrapper, one line.

```tsx
// web/src/App.tsx
import { Note } from "./Note";
import { withDibs } from "./withDibs";

const NoteWithDibs = withDibs(Note);   // remove this line and render <Note id="1" /> to go back to the plain app

export default function App() {
  return <NoteWithDibs id="1" />;
}
```

During development, proxy `/api` to the backend in `vite.config.ts`:
`server: { proxy: { "/api": "http://127.0.0.1:3000" } }`.

## 3. Deploy: Dibs as a sidecar on the backend's server

### Option A: systemd on Linux (no containers)

```ini
# /etc/systemd/system/dibs.service
[Unit]
Description=Dibs (sidecar for notes-api)
After=network.target

[Service]
ExecStart=/usr/local/bin/dibsd --listen 127.0.0.1:7878 --data /var/lib/dibs
DynamicUser=yes
StateDirectory=dibs
Restart=always

# /etc/systemd/system/notes-api.service
[Unit]
Description=Notes API
Requires=dibs.service
After=dibs.service

[Service]
Environment=DIBS_ENDPOINT=127.0.0.1:7878
ExecStart=/usr/bin/node /srv/notes/server/dist/index.js
User=notes
Restart=always
```

`Requires=` starts Dibs with the app and restarts the app when Dibs is
restarted. The loopback address means no other machine can reach Dibs. nginx
serves the React build and forwards the API:

```nginx
server {
  listen 443 ssl;
  server_name notes.example.com;
  root /srv/notes/web/dist;                 # the vite build
  location / { try_files $uri /index.html; }
  location /api/ { proxy_pass http://127.0.0.1:3000; }
}
```

### Option B: one pod / compose project

Share the network namespace so `127.0.0.1:7878` inside the app container is
the sidecar, and nothing is published for Dibs:

```yaml
services:
  api:
    build: ./server
    environment: { DIBS_ENDPOINT: "127.0.0.1:7878" }
    ports: ["3000:3000"]
  dibs:
    image: dibs                      # built from the repo's Dockerfile
    network_mode: "service:api"      # same network namespace as api: the sidecar
    volumes: ["dibs-data:/data"]
    command: ["--listen", "127.0.0.1:7878", "--data", "/data"]
volumes: { dibs-data: {} }
```

(On Kubernetes this is two containers in one pod; localhost is shared by
definition.) On Windows Server, install `dibsd` as a service as in
[deploy.md](deploy.md#windows-server-windows-service) with `--listen 127.0.0.1:7878`.

### Check it

```sh
dibs ping                                   # talks to 127.0.0.1:7878
curl -s localhost:3000/api/notes/1
curl -s -XPOST -H 'x-user: bob' -H 'x-user-kind: autonomous' localhost:3000/api/notes/1/claim
curl -s -XPUT  -H 'x-user: alice' -H 'if-match: "0"' -H 'content-type: application/json' -d '{"text":"hi"}' localhost:3000/api/notes/1
# 423 {"error":"locked","owner":{"id":"bob","kind":"autonomous"}}  -> wait in line is the default for writes without a claim
```

## What to watch

- `--admin-listen 127.0.0.1:9090` gives `/metrics` and `/readyz` for the host's
  monitoring, still on loopback.
- If Dibs is down the backend answers `503` for writes and still serves reads
  (and the notes without the "who is editing" line). That is the fail-closed
  default; see [ADR 0009](decisions/) for per-actor exceptions.
- Browsers poll `GET /claim` every 3 seconds here for simplicity. For push updates,
  add a WebSocket on the backend that forwards Dibs events (`observe`, in the
  .NET client today, not yet in the TypeScript one).
