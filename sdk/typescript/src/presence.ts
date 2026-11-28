/**
 * Live view of one record in a browser: who is looking, who is editing, the line, and a nudge to re-read.
 *
 * Browsers never talk to Dibs. Your backend holds one Dibs observer per open page and relays it as Server-Sent Events:
 *
 *     app.get("/api/notes/:id/events", (req, res) => serveLive(dibs, `note/${req.params.id}`, req, res, { actor }));
 *
 * and the page watches that stream:
 *
 *     const stop = watchLive(`/api/notes/${id}/events`, { onPresence: (e) => ..., onReload: () => refetch() });
 *
 * Events on the stream: `hello` (queue and record, once), `queue`, `presence`, `owner` (`{owner: id | null}`, only when it changes), `changed`, `reload` (events
 * were missed and cannot be replayed: re-read the record). The server side needs `@mstransky/dibs-lock`'s client; the browser side
 * is plain `EventSource` and imports nothing from Node.
 */
import type { Actor, Client, DibsEvent } from "./index";

export interface ServeLiveOptions {
  /** The viewer, shown in `status().viewers` and sent as `viewer_joined` to everyone else. */
  actor?: Actor;
  /** Seconds a silent viewer claim lasts (renewed for you while the page is open). Default 15. */
  window?: number;
  /** Only `changed` events that touch one of these fields. */
  fields?: string[];
  /**
   * Milliseconds between owner checks while the page is open. A free key that is taken sends observers no event, so
   * the owner is read from `status` after every event and on this timer. Default 2000; 0 turns the timer off.
   */
  ownerPollMs?: number;
}

/** Relay a Dibs observer to one open page. Dibs unreachable: the response just ends, and the page falls back to polling. */
export async function serveLive(dibs: Client, key: string, req: any, res: any, o: ServeLiveOptions = {}): Promise<void> {
  const write = (name: string, data: unknown) => {
    if (!res.writableEnded) res.write(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`);
  };
  let early: [string, unknown][] | undefined = [];   // events that arrive while `hello` is being prepared wait behind it
  const emit = (name: string, data: unknown) => { if (early) early.push([name, data]); else write(name, data); };
  res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache", connection: "keep-alive" });
  res.flushHeaders?.();                            // before observing: the observer's first events arrive during the call
  let last: string | null | undefined;
  let timer: ReturnType<typeof setInterval> | undefined;
  const owner = async () => {
    try {
      const rec: any = await dibs.status(key);
      const id: string | null = rec?.owner?.actor?.id ?? null;
      if (id !== last) { last = id; emit("owner", { owner: id }); }
    } catch { /* Dibs is away: the next check tries again */ }
  };
  try {
    const ob = await dibs.observe(key, {
      actor: o.actor, window: o.window ?? 15, fields: o.fields,
      onEvent: (e: DibsEvent) => {
        if (e.event === "queue_changed") emit("queue", { depth: e.depth, queue: e.queue, bypassed_by: e.bypassed_by });
        else if (e.event === "changed") emit("changed", { by: e.token, ...e.change });
        else if (e.event === "viewer_joined" || e.event === "viewer_left") emit("presence", e);
        if (e.event !== "viewer_joined" && e.event !== "viewer_left") void owner();
      },
      onGap: async () => { try { emit("reload", await dibs.status(key)); } catch { emit("reload", null); } void owner(); },
    });
    const stop = () => { if (timer) clearInterval(timer); void ob.close(); };
    req.on("close", stop);
    const record: any = await dibs.status(key);
    last = record?.owner?.actor?.id ?? null;
    write("hello", { queue: await dibs.queue(key), record });
    const waiting = early ?? []; early = undefined;
    for (const [n, d] of waiting) write(n, d);
    if ((o.ownerPollMs ?? 2000) > 0) timer = setInterval(() => void owner(), o.ownerPollMs ?? 2000);
  } catch {
    if (timer) clearInterval(timer);
    if (!res.writableEnded) res.end();
  }
}

export interface LiveState {
  connected: boolean;
  owner: string | null;
  viewers: string[];
  queue: unknown[];
  version: number | null;
}

export interface WatchLiveHandlers {
  /** Called with the new state after every event. */
  onState?: (s: LiveState) => void;
  /** The line changed: fetch the order with reasons from your backend if you show it. */
  onQueue?: (e: any) => void;
  /** A change was committed, or events were missed (`reload`): re-read the record. */
  onReload?: () => void;
  /** The `EventSource` to use (tests, or a polyfill). Default: the global one. */
  EventSource?: new (url: string) => any;
}

const idOf = (v: any): string => v?.actor?.id ?? v?.actor ?? v?.id ?? "?";

/** Follow the stream. Returns the function that closes it. The browser reconnects by itself. */
export function watchLive(url: string, h: WatchLiveHandlers = {}): () => void {
  const ES = h.EventSource ?? (globalThis as any).EventSource;
  if (!ES) throw new Error("no EventSource here: pass { EventSource } (e.g. the `eventsource` package)");
  const es = new ES(url);
  let s: LiveState = { connected: false, owner: null, viewers: [], queue: [], version: null };
  const set = (p: Partial<LiveState>) => { s = { ...s, ...p }; h.onState?.(s); };
  const json = (e: any) => JSON.parse(e.data);

  es.onopen = () => set({ connected: true });
  es.onerror = () => set({ connected: false });
  es.addEventListener("hello", (e: any) => {
    const d = json(e);
    set({ queue: d.queue ?? [], owner: d.record?.owner ? idOf(d.record.owner) : null, viewers: (d.record?.viewers ?? []).map(idOf) });
  });
  es.addEventListener("queue", (e: any) => h.onQueue?.(json(e)));
  es.addEventListener("presence", (e: any) => {
    const d = json(e), who = idOf(d);
    set({ viewers: d.event === "viewer_joined" ? [...new Set([...s.viewers, who])] : s.viewers.filter((v) => v !== who) });
  });
  es.addEventListener("owner", (e: any) => set({ owner: json(e).owner ?? null }));
  es.addEventListener("changed", (e: any) => { set({ version: Number(json(e).version) }); h.onReload?.(); });
  es.addEventListener("reload", () => h.onReload?.());
  return () => es.close();
}
