// web/src/advanced/QueuePanel.tsx: who is editing, who waits and why in this order; a person can move a waiter up
import { call } from "../api";
import { Live } from "./useLive";

const WHY: Record<string, string> = {
  urgent: "marked urgent", aged: "waited long enough to count as urgent", cut_in: "short work, allowed to cut in", fifo: "in arrival order",
};

export function QueuePanel({ id, live }: { id: string; live: Live }) {
  return (
    <aside className="dibs-queue">
      <p>{live.connected ? "● live" : "○ reconnecting…"} · looking: {live.viewers.join(", ") || "nobody"}</p>
      <p>Editing now: <b>{live.owner ?? "nobody"}</b></p>
      {live.queue.length === 0 ? <p>Nobody is waiting.</p> : (
        <ol>
          {live.queue.map((w) => (
            <li key={w.token}>
              <b>{w.actor}</b> <small>({WHY[w.why] ?? w.why})</small>{" "}
              {w.effective !== "high" && (
                <button onClick={() => call("POST", `/api/notes/${id}/promote`, { actor: w.actor })}>Go first</button>
              )}
            </li>
          ))}
        </ol>
      )}
    </aside>
  );
}
