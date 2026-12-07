/**
 * The whole Dibs client as a small HTTP API, for a page, an agent or a script that talks to your backend.
 *
 * Off unless you mount it:
 *
 *     app.use(dibsApi(dibs, { expose: "read" }));      // or "all"; any Express-style (req, res, next) stack, or plain http
 *
 * `read` serves `/dibs/ping`, `status`, `status-many`, `queue`, `outcome`, `poll` and the live `observe` stream
 * (server-sent events, same events as `serveLive`). `all` adds `hold` (with a lease you heartbeat and release),
 * `reprioritize`, `request-turn`, `leases/{id}/decline`, `policy` and the offline reservations (`leases/{id}/reserve`, `reservations/extend`, `reservations/release`;
 * `GET reservation` is in `read`). Routes, bodies and events: `docs/sdk-spec.md`, "Exposed API". Your own authentication
 * goes in front: Dibs does not check who may call these routes.
 *
 * A lease taken over HTTP lives here; this process renews it with Dibs and releases it when the caller stops sending
 * heartbeats for `leaseTtl` seconds, or the lease is lost.
 */
import { randomBytes } from "crypto";
import { Actor, ActorKind, Client, DibsBusy, DibsError, DibsProtocolError, DibsUnavailable, DibsWaitTimeout, KINDS, Lease } from "./index";
import { serveLive } from "./presence";

export interface DibsApiOptions {
  /** `off` (default) serves nothing. */
  expose?: "off" | "read" | "all";
  /** URL prefix. Default `/dibs`. */
  path?: string;
  /** Seconds a lease may go without a heartbeat. Default 30. */
  leaseTtl?: number;
  /** Who is calling. Default: `req.user.username`/`name`/`id`, else `X-Dibs-Actor`, else `anonymous`; kind from `X-Dibs-Actor-Kind`. */
  actor?: (req: any) => Actor | undefined;
}

const ROUTES = new Set(["ping", "status", "status-many", "queue", "outcome", "poll", "observe", "hold", "leases", "reservation", "reservations", "reprioritize", "request-turn", "policy"]);
type Json = Record<string, any>;
interface Reply { status: number; body: Json; headers?: Record<string, string> }

const err = (status: number, code: string, hint: string, headers?: Record<string, string>): Reply => ({ status, body: { error: code, code, hint }, headers });
const bad = (m: string) => Object.assign(new Error(m), { badRequest: true });
const need = (b: Json, n: string): any => { if (b[n] === undefined || b[n] === null || b[n] === "") throw bad(`'${n}' is required`); return b[n]; };
const dur = (b: Json): number => { const d = Number(b.duration_ms); if (!(d > 0)) throw bad("'duration_ms' must be a positive number of milliseconds"); return d; };
const one = (q: URLSearchParams, n: string): string => { const v = q.get(n); if (!v) throw bad(`query parameter '${n}' is required`); return v; };
const strings = (v: unknown): string[] => { if (v === undefined || v === null) return []; if (!Array.isArray(v)) throw bad("expected a list of strings"); return v.map(String); };

/** Express-style middleware. Without `expose` it passes every request on. */
export function dibsApi(dibs: Client, o: DibsApiOptions = {}): (req: any, res: any, next?: (e?: unknown) => void) => void {
  const mode = o.expose ?? "off";
  const prefix = "/" + (o.path ?? "/dibs").replace(/^\/+|\/+$/g, "");
  const ttlMs = (o.leaseTtl ?? 30) * 1000;
  const held = new Map<string, { lease: Lease; owner: string; seen: number }>();
  let reaper: NodeJS.Timeout | undefined;

  const reap = () => {
    const now = Date.now();
    for (const [id, h] of [...held]) {
      if (now - h.seen > ttlMs || h.lease.isLost) { held.delete(id); void h.lease.release().catch(() => {}); }
    }
    if (!held.size && reaper) { clearInterval(reaper); reaper = undefined; }
  };

  const who = (req: any): Actor | Reply => {
    const custom = o.actor?.(req);
    if (custom) return custom;
    const u = req.user;
    const name = u?.username ?? u?.name ?? u?.id ?? req.headers["x-dibs-actor"] ?? "anonymous";
    const kind = (req.headers["x-dibs-actor-kind"] as string | undefined) ?? "human";
    if (!(KINDS as readonly string[]).includes(kind))
      return err(400, "bad_actor_kind", `'${kind}' is not an actor kind; send X-Dibs-Actor-Kind as one of: ${KINDS.join(", ")}.`);
    return { id: String(name), kind: kind as ActorKind };
  };

  const hold = async (b: Json, actor: Actor): Promise<Reply> => {
    const key = need(b, "key");
    const lease = await dibs.hold(key, {
      queue: b.queue === true, actor, urgency: b.urgency ?? "normal", short: b.short_work === true, intent: strings(b.intent),
      window: b.window_ms ? b.window_ms / 1000 : undefined, waitTimeout: b.wait_timeout_ms ? b.wait_timeout_ms / 1000 : undefined,
    });
    const id = randomBytes(16).toString("hex");
    held.set(id, { lease, owner: actor.id, seen: Date.now() });
    if (!reaper) { reaper = setInterval(reap, Math.max(100, ttlMs / 4)); reaper.unref?.(); }
    return { status: 200, body: { lease: id, key, token: lease.token, idempotency_key: lease.idempotencyKey } };
  };

  const leaseRoute = async (method: string, p: string[], b: Json, actor: Actor): Promise<Reply> => {
    const h = held.get(p[1] ?? "");
    if (!p[1] || !h) return err(404, "unknown_lease", "that lease was released, lost or timed out; hold again.");
    if (h.owner !== actor.id) return err(403, "not_your_lease", "only the actor that took this lease may use it.");
    h.seen = Date.now();
    if (p.length === 2 && method === "DELETE") { held.delete(p[1]); await h.lease.release(); return { status: 200, body: { released: true } }; }
    if (p.length === 3 && method === "POST") {
      if (p[2] === "heartbeat") return { status: 200, body: { ok: !h.lease.isLost, lost: h.lease.isLost, reason: h.lease.lostReason ?? null } };
      if (p[2] === "report") { h.lease.report(need(b, "version"), strings(b.fields)); return { status: 200, body: { ok: true } }; }
      if (p[2] === "reserve") {
        const res = await h.lease.reserve(dur(b));
        held.delete(p[1]); // the reservation outlives this adapter lease
        return { status: 200, body: { key: res.key, token: res.token, expires_at: res.expiresAt } };
      }
      if (p[2] === "delegate") { await h.lease.delegate(Number(need(b, "to"))); return { status: 200, body: { ok: true } }; }
      if (p[2] === "decline") { await dibs.declineTurn(h.lease.key, h.lease.token, Number(need(b, "to")), b.note ?? undefined); return { status: 200, body: { ok: true } }; }
    }
    return err(404, "not_found", "no such lease route");
  };

  // A stored reservation has no lease here: the token plus the actor it was issued to is the proof, from any device.
  const reservationRoute = async (method: string, p: string[], b: Json, actor: Actor): Promise<Reply> => {
    if (method !== "POST" || p.length !== 2 || !["extend", "release"].includes(p[1])) return err(404, "not_found", "no such reservation route");
    const key = need(b, "key"), token = Number(need(b, "token"));
    const o = (await dibs.status(key))?.owner;
    if (!o || o.token !== token) return err(404, "unknown_token", "that token does not hold this key any more; it ended or was released.");
    if (o.actor?.id !== actor.id) return err(403, "not_your_lease", "only the actor the reservation was issued to may use it.");
    if (p[1] === "extend") {
      const res = await dibs.extend(key, token, dur(b));
      return { status: 200, body: { key, token, expires_at: res.expiresAt } };
    }
    await dibs.release(key, token, b.version === undefined ? undefined : { version: b.version, fields: strings(b.fields) });
    return { status: 200, body: { released: true } };
  };

  const route = async (method: string, p: string[], q: URLSearchParams, b: Json, actor: Actor): Promise<Reply> => {
    const wrong = (allow: string) => err(405, "method_not_allowed", `use ${allow} for this route`, { Allow: allow });
    const r = p[0];
    if (["ping", "status", "status-many", "queue", "outcome"].includes(r)) {
      if (method !== "GET") return wrong("GET");
      if (r === "ping") return { status: 200, body: await dibs.ping() };
      if (r === "status") return { status: 200, body: { record: await dibs.status(one(q, "key")) } };
      if (r === "status-many") return { status: 200, body: { records: await dibs.statusMany(q.getAll("key")) } };
      if (r === "queue") return { status: 200, body: { queue: await dibs.queue(one(q, "key")) } };
      return { status: 200, body: { outcome: await dibs.outcome(one(q, "idempotency_key")) } };
    }
    if (r === "reservation") {
      if (method !== "GET") return wrong("GET");
      const x = await dibs.reservation(one(q, "key"));
      return { status: 200, body: { reservation: x && { key: x.key, token: x.token, expires_at: x.expiresAt, first_at: x.firstAt ?? null, remaining_ms: x.remainingMs ?? null } } };
    }
    if (r === "poll") {
      if (method !== "POST") return wrong("POST");
      return { status: 200, body: await dibs.poll(strings(b.keys), b.last ?? {}) };
    }
    if (mode !== "all") return err(403, "not_exposed", "this route changes records; expose mode 'all' serves it.");
    if (r === "hold") return method === "POST" ? hold(b, actor) : wrong("POST");
    if (r === "leases") return leaseRoute(method, p, b, actor);
    if (r === "reservations") return reservationRoute(method, p, b, actor);
    if (r === "reprioritize") {
      if (method !== "POST") return wrong("POST");
      await dibs.reprioritize(need(b, "key"), Number(need(b, "token")), need(b, "urgency"), actor);
      return { status: 200, body: { ok: true } };
    }
    if (r === "request-turn") {
      if (method !== "POST") return wrong("POST");
      await dibs.requestTurn(need(b, "key"), Number(need(b, "token")), { reason: b.reason ?? undefined, needMs: b.need_ms ?? undefined, by: actor });
      return { status: 200, body: { ok: true } };
    }
    if (r === "policy") {
      if (method === "PUT") {
        await dibs.setPolicy(need(b, "prefix"), { cutinCapMs: b.cutin_cap_ms ?? undefined, ageToHighMs: b.age_to_high_ms ?? undefined, reserveMaxTotalMs: b.reserve_max_total_ms ?? undefined });
        return { status: 200, body: { ok: true } };
      }
      if (method === "DELETE") { await dibs.setPolicy(one(q, "prefix"), null); return { status: 200, body: { ok: true } }; }
      return wrong("PUT, DELETE");
    }
    return err(404, "not_found", "no such route");
  };

  const refusal = (e: unknown): Reply => {
    if (e instanceof DibsBusy)
      return { status: 423, headers: { "Retry-After": String(Math.max(1, Math.ceil(e.expiresInMs / 1000))) }, body: {
        error: "locked", code: "locked", key: e.key, owner: e.owner && { id: e.owner.id, kind: e.owner.kind },
        expires_in_ms: e.expiresInMs, queue_depth: e.queueDepth,
        hint: "another actor owns this record; retry after expires_in_ms, or send queue:true to wait in line." } };
    if (e instanceof DibsWaitTimeout) return err(423, "wait_timeout", "the record stayed busy for the whole wait; retry shortly.", { "Retry-After": "1" });
    if (e instanceof DibsUnavailable) return err(503, "dibs_unavailable", "the Dibs server cannot be reached (fail closed); retry shortly.", { "Retry-After": "1" });
    if (e instanceof DibsProtocolError) return err(409, e.code, e.hint || e.message || e.code);
    if ((e as any)?.badRequest) return err(400, "bad_request", (e as Error).message);
    if (e instanceof DibsError) return err(500, "dibs_error", e.message);
    return err(500, "dibs_error", String((e as Error)?.message ?? e));
  };

  const readBody = (req: any): Promise<Json> => {
    if (req.body && typeof req.body === "object") return Promise.resolve(req.body);   // express.json() already ran
    return new Promise((resolve, reject) => {
      const parts: Buffer[] = [];
      req.on("data", (c: Buffer) => parts.push(c));
      req.on("error", reject);
      req.on("end", () => {
        const text = Buffer.concat(parts).toString("utf8").trim();
        if (!text) return resolve({});
        try { const v = JSON.parse(text); v && typeof v === "object" && !Array.isArray(v) ? resolve(v) : reject(bad("the body must be a JSON object")); }
        catch { reject(bad("the body must be a JSON object")); }
      });
    });
  };

  const send = (res: any, r: Reply) => {
    const data = JSON.stringify(r.body);
    res.writeHead(r.status, { "content-type": "application/json", "content-length": Buffer.byteLength(data), ...r.headers });
    res.end(data);
  };

  return (req, res, next) => {
    const url = new URL(req.originalUrl ?? req.url, "http://x");
    const path = url.pathname;
    const sub = path.startsWith(prefix + "/") ? path.slice(prefix.length + 1) : "";
    const p = sub.replace(/\/+$/, "").split("/");
    if (mode === "off" || !sub || !ROUTES.has(p[0])) return next ? next() : (res.statusCode = 404, res.end());
    void (async () => {
      try {
        const actor = who(req);
        if (!("id" in actor)) return send(res, actor);
        const method = String(req.method ?? "GET").toUpperCase();
        if (p[0] === "observe") {
          if (method !== "GET") return send(res, err(405, "method_not_allowed", "use GET for this route", { Allow: "GET" }));
          return await serveLive(dibs, one(url.searchParams, "key"), req, res, {
            actor, fields: url.searchParams.getAll("fields").flatMap((f) => f.split(",")).map((f) => f.trim()).filter(Boolean) });
        }
        const body = method === "POST" || method === "PUT" ? await readBody(req) : {};
        send(res, await route(method, p, url.searchParams, body, actor));
      } catch (e) {
        if (!res.headersSent) send(res, refusal(e)); else res.end();
      }
    })();
  };
}
