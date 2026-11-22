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
