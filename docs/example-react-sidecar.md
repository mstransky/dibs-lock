# Example: Node/TypeScript backend, React frontend, Dibs as a sidecar

A small notes app where people, AI agents and jobs edit the same note. The
backend is Express in TypeScript, the frontend is React, and `dibsd` runs on the
same server as the backend (a sidecar, not a separate Dibs cluster). The backend
code below was type-checked and run against a real `dibsd` (claim, 423 for
another actor, write, stale version 409, release, write by an agent). The React
code and the deploy files were not run.

What you get:

- A person who opens a note for editing **claims** it. Agents and jobs that
  try to write meanwhile get `423` with the name of who is editing, or wait in line.
- The claim stays alive while the browser tab is open and **frees itself** when
  it is closed or the backend dies.
- The person's save is never refused because someone else got in first, and a
  stale version is still refused by your own version check (Dibs does not
  replace it).
- The page shows "Bob (agent) is editing" without any extra service.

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
+import { connect, Actor, ActorKind, DibsUnavailable, DibsWaitTimeout } from "dibs-lock";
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

+  try {
+    await dibs.hold(`note/${id}`, { actor: (req as any).actor as Actor, waitTimeout: 10 }, () => {
       const cur = notes.get(id) ?? { text: "", version: 0 };
       if (cur.version !== sent) return res.status(409).json({ error: "stale", version: cur.version });   // unchanged
       const next = { text: String(req.body.text ?? ""), version: cur.version + 1 };
       notes.set(id, next);
       res.json(next);
+    });
+  } catch (e) {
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

### Step 2: edit sessions (a person claims the note while the form is open)

The rest of this page is that version. Compared with step 1:

- the backend gets two routes (`POST /claim`, which doubles as the keep-alive,
  and `POST /release`), a small `sessions` map that keeps one Dibs hold per
  (person, note), and a 5-second sweep that releases sessions whose tab went
  quiet;
- `GET` also returns **who** holds the note (`dibs.status`), so the page can
  show it;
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

The frontend changes are all in `useNote.ts` and `Note.tsx`:

```diff
 // web/src/useNote.ts
-type Loaded = { text: string; version: number };
+export type Claim = { by: string; kind: string } | null;
+type Loaded = { text: string; version: number; claim: Claim };      // the backend now says who has it
 ...
-  useEffect(() => { void load(); }, [load]);
+  // Show who is editing: poll every 3 s while not editing.
+  useEffect(() => { void load(); if (editing) return; const t = setInterval(load, 3000); return () => clearInterval(t); }, [load, editing]);
+  // While editing, ping /claim every 10 s; if it fails the person lost the note.
+  useEffect(() => { /* setInterval(POST /claim, 10_000) + sendBeacon(/release) on pagehide */ }, [editing, id]);

   const startEditing = async () => {
+    const r = await call("POST", `/api/notes/${id}/claim`);                    // ask for the note first
+    if (r.status === 423) { setMessage(`${r.body.owner.id} (${r.body.owner.kind}) is editing this note.`); await load(); return; }
+    if (r.status !== 200) { setMessage("Editing is unavailable right now. Try again shortly."); return; }
     await load();
 ...
   const save = async (text: string) => {
     ...
-    if (r.status === 200) { setNote(r.body); setEditing(false); setMessage("Saved."); }
+    if (r.status === 200) { setNote({ ...r.body, claim: null }); setEditing(false); await call("POST", `/api/notes/${id}/release`); await load(); setMessage("Saved."); }
     else if (r.status === 409) setMessage("The note changed under you. Reload it and redo your edit.");
+    else if (r.status === 423) setMessage(`${r.body.owner.id} is editing this note.`);
 ...
-  const cancel = () => setEditing(false);
+  const cancel = async () => { setEditing(false); await call("POST", `/api/notes/${id}/release`); await load(); };

 // web/src/Note.tsx
+  const someoneElse = note.claim && !editing;
   return (
     <section>
+      {someoneElse && <p role="status">🔒 {note.claim!.by} ({note.claim!.kind}) is editing this note.</p>}
 ...
-          <button onClick={...}>Edit</button>
+          <button disabled={!!someoneElse} onClick={...}>Edit</button>
```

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
import { connect, Actor, ActorKind, DibsBusy, DibsUnavailable, Lease } from "dibs-lock";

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
    if (e instanceof DibsBusy) {
      res.set("Retry-After", String(Math.max(1, Math.ceil(e.expiresInMs / 1000))));
      return res.status(423).json({ error: "locked", owner: e.owner && { id: e.owner.id, kind: e.owner.kind } });
    }
    if (e instanceof DibsUnavailable) return res.status(503).json({ error: "dibs_unavailable" }); // fail closed
    throw e;
  };

  // ---- read: the note and who is editing it. Reads keep working when Dibs is down. ----
  app.get("/api/notes/:id", async (req, res) => {
    const note = notes.get(req.params.id) ?? { text: "", version: 0 };
    let claim: { by: string; kind: string } | null = null;
    try {
      const rec = await dibs.status(`note/${req.params.id}`);
      if (rec?.owner) claim = { by: rec.owner.actor.id, kind: rec.owner.actor.kind };
    } catch { /* Dibs down: show the note without the "who" */ }
    res.json({ id: req.params.id, ...note, claim });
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
        await dibs.hold(`note/${id}`, { actor, window: 10, waitTimeout: 10 }, async (lease) => {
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

```tsx
// FILE: web/src/useNote.ts
import { useCallback, useEffect, useRef, useState } from "react";

export type Claim = { by: string; kind: string } | null;
type Loaded = { text: string; version: number; claim: Claim };

const who = { "x-user": "alice", "x-user-kind": "human" }; // replace with your real session; the backend must not trust these

async function call(method: string, path: string, body?: unknown, headers: Record<string, string> = {}) {
  const r = await fetch(path, {
    method,
    headers: { "content-type": "application/json", ...who, ...headers },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  return { status: r.status, body: await r.json().catch(() => null) };
}

export function useNote(id: string) {
  const [note, setNote] = useState<Loaded | null>(null);
  const [editing, setEditing] = useState(false);
  const [message, setMessage] = useState("");
  const seen = useRef(0); // the version the person started from

  const load = useCallback(async () => {
    const r = await call("GET", `/api/notes/${id}`);
    if (r.status === 200) setNote(r.body);
  }, [id]);

  // Show who is editing: poll every 3 s while not editing.
  useEffect(() => {
    void load();
    if (editing) return;
    const t = setInterval(load, 3000);
    return () => clearInterval(t);
  }, [load, editing]);

  // While editing, ping the claim every 10 s; the backend lets go if the pings stop (closed tab, crashed browser).
  useEffect(() => {
    if (!editing) return;
    const t = setInterval(async () => {
      const r = await call("POST", `/api/notes/${id}/claim`);
      if (r.status !== 200) { setEditing(false); setMessage("You lost this note."); }
    }, 10_000);
    const bye = () => navigator.sendBeacon?.(`/api/notes/${id}/release`); // best effort; the 30 s timeout covers the rest
    window.addEventListener("pagehide", bye);
    return () => { clearInterval(t); window.removeEventListener("pagehide", bye); };
  }, [editing, id]);

  const startEditing = async () => {
    const r = await call("POST", `/api/notes/${id}/claim`);
    if (r.status === 423) { setMessage(`${r.body.owner.id} (${r.body.owner.kind}) is editing this note.`); await load(); return; }
    if (r.status !== 200) { setMessage("Editing is unavailable right now. Try again shortly."); return; }
    await load();
    seen.current = note?.version ?? 0;
    setMessage("");
    setEditing(true);
  };

  const save = async (text: string) => {
    const r = await call("PUT", `/api/notes/${id}`, { text }, { "if-match": `"${seen.current}"` });
    if (r.status === 200) { setNote({ ...r.body, claim: null }); setEditing(false); await call("POST", `/api/notes/${id}/release`); await load(); setMessage("Saved."); }
    else if (r.status === 409) setMessage("The note changed under you. Reload it and redo your edit.");
    else if (r.status === 423) setMessage(`${r.body.owner.id} is editing this note.`);
    else setMessage("Could not save. Nothing was lost on screen; try again.");
  };

  const cancel = async () => { setEditing(false); await call("POST", `/api/notes/${id}/release`); await load(); };
  return { note, editing, message, startEditing, save, cancel };
}
```

```tsx
// FILE: web/src/Note.tsx
import { useState } from "react";
import { useNote } from "./useNote";

export function Note({ id }: { id: string }) {
  const { note, editing, message, startEditing, save, cancel } = useNote(id);
  const [draft, setDraft] = useState("");
  if (!note) return <p>Loading…</p>;

  const someoneElse = note.claim && !editing;
  return (
    <section>
      {someoneElse && <p role="status">🔒 {note.claim!.by} ({note.claim!.kind}) is editing this note.</p>}
      {message && <p role="alert">{message}</p>}
      {editing ? (
        <>
          <textarea value={draft} onChange={(e) => setDraft(e.target.value)} rows={8} />
          <button onClick={() => save(draft)}>Save</button> <button onClick={cancel}>Cancel</button>
        </>
      ) : (
        <>
          <pre>{note.text || "(empty)"}</pre>
          <button disabled={!!someoneElse} onClick={async () => { setDraft(note.text); await startEditing(); }}>Edit</button>
        </>
      )}
    </section>
  );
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
- Browsers poll `GET` every 3 seconds here for simplicity. For push updates,
  add a WebSocket on the backend that forwards Dibs events (`observe`, in the
  .NET client today, not yet in the TypeScript one).
