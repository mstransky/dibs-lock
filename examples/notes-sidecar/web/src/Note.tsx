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
