# Example frontend: React screen and the `withDibs` wrapper

The full frontend of [the sidecar example](example-react-sidecar.md): a plain React screen, and one wrapper that
adds everything Dibs. The files are in
[examples/notes-sidecar-react-ts/web/src](../examples/notes-sidecar-react-ts/web/src/) and the code below is
those files. They were type-checked and built with Vite; the advanced screen is driven in a real browser by `e2e/`. The backend
they talk to is [example-react-sidecar-backend.md](example-react-sidecar-backend.md). For the live panel (queue,
presence, "Go first") see [example-react-sidecar-advanced.md](example-react-sidecar-advanced.md).

## Set up

```sh
npm create vite@latest web -- --template react-ts
# or use the ready project: examples/notes-sidecar-react-ts/web (npm install && npm run dev)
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

## Walkthrough

- **The plain app knows nothing about Dibs.** `Note.tsx` and `useNote.ts` import only `EditGate`, a type of three
  optional props. Without the wrapper they are not passed: `canEdit` defaults to `true` and the callbacks do not
  exist, so the screen works as before. Remove the `withDibs` line in `App.tsx` and you have the app without Dibs.
- **`withDibs` has three jobs.**
  1. *Not editing:* ask `GET /claim` every 3 s and show who has the note (red frame, Edit disabled).
  2. *Start editing:* `POST /claim`. `423` means someone else has it: show who, do not open the editor.
  3. *Editing:* ping `POST /claim` every 10 s so the backend keeps the claim. Closing the tab stops the pings and
     the backend lets the claim go after 30 s; `pagehide` sends a best-effort release so it usually goes at once.
- **Save uses the version the person started from** (`If-Match`). A `409` means the note changed under them: the
  screen says so instead of overwriting.
- **A lost claim is shown, not hidden.** If a ping fails the banner says the claim ended and that saving may be
  refused, so the person copies their text first.
- **The browser never talks to `dibsd`.** Only the backend does. The headers in `api.ts` stand in for your real
  session; the backend must not trust them.
