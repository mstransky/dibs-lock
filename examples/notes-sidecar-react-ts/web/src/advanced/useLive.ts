// web/src/advanced/useLive.ts: the live view of one note. One Server-Sent Events stream per open page.
import { useEffect, useState } from "react";
import { who } from "../api";

export type Waiter = { token: number; actor: string; class: string; urgency: string; effective: string; why: string };
export type Live = {
  connected: boolean;
  queue: Waiter[];                 // promotion order, with the reason for each place
  viewers: string[];               // who has the note open
  owner: string | null;            // who is editing now
  version: number | null;          // last committed version seen on the stream
};

const idOf = (v: any): string => v?.actor?.id ?? v?.actor ?? v?.id ?? "?";

export function useLive(id: string, onChanged: () => void): Live {
  const [live, setLive] = useState<Live>({ connected: false, queue: [], viewers: [], owner: null, version: null });

  useEffect(() => {
    // An EventSource cannot send headers, so the stand-in identity goes in the query. The browser reconnects by itself;
    // the server replays what was missed.
    const es = new EventSource(`/api/notes/${id}/events?user=${encodeURIComponent(who["x-user"])}&kind=${who["x-user-kind"]}`);
    const merge = (p: Partial<Live>) => setLive((l) => ({ ...l, ...p }));
    const json = (e: Event) => JSON.parse((e as MessageEvent).data);

    es.onopen = () => merge({ connected: true });
    es.onerror = () => merge({ connected: false });
    es.addEventListener("hello", (e) => {
      const d = json(e);
      merge({
        queue: d.queue, owner: d.record?.owner ? idOf(d.record.owner) : null,
        viewers: (d.record?.viewers ?? []).map(idOf),
      });
    });
    es.addEventListener("queue", () => {
      // the event says the line changed; ask for the order with reasons
      void fetch(`/api/notes/${id}/queue`, { headers: { "x-user": "alice", "x-user-kind": "human" } })
        .then((r) => r.json()).then((d) => merge({ queue: d.queue }));
    });
    es.addEventListener("presence", (e) => {
      const d = json(e), who = idOf(d);
      setLive((l) => ({ ...l, viewers: d.event === "viewer_joined" ? [...new Set([...l.viewers, who])] : l.viewers.filter((v) => v !== who) }));
    });
    es.addEventListener("owner", (e) => merge({ owner: json(e).owner ?? null }));   // sent when the owner changes
    es.addEventListener("changed", (e) => { merge({ version: Number(json(e).version) }); onChanged(); });
    es.addEventListener("reload", () => onChanged());          // events were missed and cannot be replayed: re-read the note
    return () => es.close();
  }, [id, onChanged]);

  return live;
}
