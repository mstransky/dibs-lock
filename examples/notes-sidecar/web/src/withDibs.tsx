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
