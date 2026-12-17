/**
 * Dibs client for Node: take a record while you edit it, see who has it.
 *
 *   import { connect } from "@mstransky/dibs-lock";
 *   const dibs = await connect("127.0.0.1:7878");
 *
 *   await dibs.hold(`order/${id}`, async (lease) => {
 *     const version = await save(order, expectedVersion);   // your write, with your own version check
 *     lease.report(version);
 *   });
 *
 * Express / Connect, one line per route:
 *
 *   app.put("/notes/:id", dibs.guard("note/:id"), handler);
 *
 * Dibs orders the writers; your database still decides whether a write is correct, so keep
 * the version check. If Dibs cannot be reached, `hold` rejects with DibsUnavailable: refuse the
 * write and keep reads working (fail closed).
 */
import * as net from "net";
import * as tls from "tls";
import { readFileSync } from "fs";
import { randomUUID } from "crypto";

export const KINDS = ["human", "assisted", "autonomous", "code"] as const;
export type ActorKind = (typeof KINDS)[number];
export interface Actor { id: string; kind: ActorKind; principal?: string }

export class DibsError extends Error {}
/** Dibs cannot be reached. Fail closed: refuse the write (HTTP 503). */
export class DibsUnavailable extends DibsError {}
export class DibsWaitTimeout extends DibsError {}
/** The caller's AbortSignal fired while waiting in line. The claim has left the queue. */
export class DibsAborted extends DibsError {}
/** Throw this from your write when your own version check fails; `retryConflicts` retries on it. */
export class DibsConflict extends DibsError {}
export class DibsProtocolError extends DibsError {
  constructor(public code: string, message = "", public hint = "", public retryAfterMs = 0) { super(`${code}: ${message} ${hint}`.trim()); }
}
/** The key is held and `queue: false` was asked for. */
export class DibsBusy extends DibsError {
  constructor(public key: string, public owner: Actor | undefined, public expiresInMs: number, public queueDepth: number) {
    super(`'${key}' is held by ${owner?.id ?? "someone"}`);
  }
}

/** `holdAll` found keys held by others. Nothing is held: the keys it took were given back. `blocked` has every blocked key, in key order (`expiresInMs` is an estimate). */
export class DibsBusyAll extends DibsError {
  constructor(public blocked: DibsBusy[]) {
    super(`${blocked.length} key(s) are held by others: ${blocked.map((x) => `${x.key} by ${x.owner?.id ?? "someone"}`).join(", ")}`);
  }
}

/** The most keys one `holdAll` call takes. */
export const HOLD_ALL_MAX_KEYS = 32;

export interface HoldOptions {
  /** false: reject with DibsBusy at once instead of waiting in line. Default true. */
  queue?: boolean;
  /** Seconds a silent hold lasts (it is renewed every third of that while you work). Default 30. */
  window?: number;
  /** Seconds to wait in line before DibsWaitTimeout. */
  waitTimeout?: number;
  actor?: Actor;
  /** "short" work may go ahead of long waiters. */
  short?: boolean;
  /** `high` goes ahead of `normal` waiters (a waiter also becomes `high` after waiting long enough). Default `normal`. */
  urgency?: "normal" | "high";
  intent?: string[];
  onQueued?: (position: number) => void;
  /** Abort while waiting in line (for example when the HTTP caller hangs up): the claim leaves the queue and `DibsAborted` is thrown. */
  signal?: AbortSignal;
}

export interface ClientOptions {
  endpoints?: string[];
  actor?: Actor;
  window?: number;
  connectTimeoutMs?: number;
  /** The secret from the server's --auth-file; sent as the first request on every connection. Default: $DIBS_SECRET. */
  token?: string;
  /** TLS: `true` (system CAs), or options such as `{ ca }` to trust a private CA and `{ cert, key }` for a client
   *  certificate. Default: on with `$DIBS_TLS_CA` (a CA file) when that is set. */
  tls?: boolean | tls.ConnectionOptions;
}

interface Security { token?: string; tls?: tls.ConnectionOptions | null }

type Msg = Record<string, any>;

class Conn {
  private buf = "";
  private nextId = 1;
  private pending = new Map<number, { ok: (m: Msg) => void; fail: (e: Error) => void; timer: NodeJS.Timeout }>();
  grants = new Map<number, Msg>();
  ended = new Map<number, string>();
  private waiters = new Map<number, () => void>();
  dead = false;
  /** The server was at --max-connections and said so before closing. */
  refused = false;
  /** Every pushed event, for observers. */
  onEvent?: (m: Msg) => void;

  private constructor(private sock: net.Socket, private onRefused?: () => void) {
    sock.setNoDelay(true);
    sock.setEncoding("utf8");
    sock.on("data", (d: string) => this.onData(d));
    const die = () => this.die();
    sock.on("close", die);
    sock.on("error", die);
  }

  static async connect(endpoint: string, timeoutMs: number, sec: Security = {}, onRefused?: () => void): Promise<Conn> {
    const c = await Conn.open(endpoint, timeoutMs, sec.tls, onRefused);
    if (sec.token) {  // must be the first request on the connection
      try { await c.request({ op: "auth", token: sec.token }, timeoutMs); } catch (e) { c.sock.destroy(); throw e; }
    }
    return c;
  }

  private static open(endpoint: string, timeoutMs: number, secure?: tls.ConnectionOptions | null, onRefused?: () => void): Promise<Conn> {
    const i = endpoint.lastIndexOf(":");
    const host = i > 0 ? endpoint.slice(0, i) : "127.0.0.1";
    const port = Number(endpoint.slice(i + 1));
    return new Promise((ok, fail) => {
      const s: net.Socket = secure ? tls.connect({ ...secure, host, port }) : net.createConnection({ host, port });
      const t = setTimeout(() => { s.destroy(); fail(new DibsUnavailable(`cannot connect to dibs at ${endpoint}: timed out`)); }, timeoutMs);
      s.once(secure ? "secureConnect" : "connect", () => { clearTimeout(t); ok(new Conn(s, onRefused)); });
      s.once("error", (e) => { clearTimeout(t); fail(new DibsUnavailable(`cannot connect to dibs at ${endpoint}: ${e.message}`)); });
    });
  }

  private onData(d: string) {
    this.buf += d;
    let nl: number;
    while ((nl = this.buf.indexOf("\n")) >= 0) {
      const line = this.buf.slice(0, nl).trim();
      this.buf = this.buf.slice(nl + 1);
      if (!line) continue;
      let m: Msg;
      try { m = JSON.parse(line); } catch { continue; }
      if (m.event) {
        this.onEvent?.(m);
        if (m.event === "granted" && m.token != null) { this.grants.set(m.token, m); this.waiters.get(m.token)?.(); }
        else if (m.event === "ended" && m.token != null) this.ended.set(m.token, m.reason ?? "ended");
      } else if (m.code === "too_many_connections" && m.id === undefined) {
        this.refused = true;
        this.onRefused?.();
      } else if (typeof m.id === "number") {
        const p = this.pending.get(m.id);
        if (p) { this.pending.delete(m.id); clearTimeout(p.timer); p.ok(m); }
      }
    }
  }

  private die() {
    if (this.dead) return;
    this.dead = true;
    for (const p of this.pending.values()) { clearTimeout(p.timer); p.fail(new DibsUnavailable(this.closedWhy())); }
    this.pending.clear();
    for (const w of this.waiters.values()) w();
  }

  private closedWhy() { return this.refused ? "dibs is at its connection limit (too_many_connections)" : "dibs connection closed"; }

  /** Send `req` and wait for its reply. A `rate_limited` reply means the server did not run it, so wait as long as it
   *  says and send it again, within `timeoutMs`. */
  async request(req: Msg, timeoutMs = 10000): Promise<Msg> {
    const end = Date.now() + timeoutMs;
    for (;;) {
      try { return await this.requestOnce(req, Math.max(end - Date.now(), 1)); } catch (e) {
        if (!(e instanceof DibsProtocolError) || e.code !== "rate_limited") throw e;
        const wait = Math.min(Math.max(e.retryAfterMs, 10), 2000) * (1 + Math.random() / 4);
        if (Date.now() + wait >= end) throw e;
        await new Promise((ok) => setTimeout(ok, wait));
      }
    }
  }

  private requestOnce(req: Msg, timeoutMs: number): Promise<Msg> {
    if (this.dead) return Promise.reject(new DibsUnavailable(this.closedWhy()));
    const id = this.nextId++;
    return new Promise((ok, fail) => {
      const timer = setTimeout(() => { this.pending.delete(id); fail(new DibsUnavailable("dibs did not answer in time")); }, timeoutMs);
      this.pending.set(id, {
        ok: (m) => m.result === "error" ? fail(new DibsProtocolError(m.code ?? "unknown", m.message, m.hint, m.retry_after_ms ?? 0)) : ok(m),
        fail, timer,
      });
      this.sock.write(JSON.stringify({ ...req, id }) + "\n", (e) => {
        if (e) { this.pending.delete(id); clearTimeout(timer); fail(new DibsUnavailable(`dibs connection lost: ${e.message}`)); }
      });
    });
  }

  /** Resolves true when the grant arrives, false after `ms`. */
  waitGranted(token: number, ms: number): Promise<boolean> {
    if (this.grants.delete(token)) return Promise.resolve(true);
    return new Promise((ok, fail) => {
      const t = setTimeout(() => { this.waiters.delete(token); ok(false); }, ms);
      this.waiters.set(token, () => {
        clearTimeout(t); this.waiters.delete(token);
        if (this.grants.delete(token)) ok(true);
        else if (this.dead) fail(new DibsUnavailable("dibs connection closed while waiting in line"));
      });
    });
  }

  close() { this.sock.destroy(); }
}

const actorOf = (o: any): Actor | undefined => (o && typeof o === "object" ? { id: o.id ?? "", kind: o.kind ?? "human", principal: o.principal } : undefined);

async function giveBack(leases: Lease[]): Promise<void> {
  for (const l of [...leases].reverse()) await l.release().catch(() => undefined);  // it lapses with its window
}

/** What one `holdAll` call holds: every lease, which of them it took itself, and which the same actor already held. */
interface HeldSet { leases: Lease[]; taken: Lease[]; borrowed: Lease[] }

/** Release what the call took; let go (without releasing) of what the same actor already held. */
async function undo(s: { taken: Lease[]; borrowed: Lease[] }): Promise<void> {
  await giveBack(s.taken);
  for (const l of s.borrowed) l.detach();
}

export class Lease {
  /** Aborts when the hold ended or the connection stayed down for a whole window. Pass `lease.lost` to your write. */
  readonly lost = new AbortController();
  lostReason?: string;
  readonly idempotencyKey = randomUUID();
  /** Usable as a fencing token. */
  constructor(private client: Client, readonly key: string, readonly token: number, private windowMs: number) {}
  private change?: { version: string; fields: string[] };
  private timer?: NodeJS.Timeout;
  private okAt = Date.now();
  private released = false;

  get isLost() { return this.lost.signal.aborted; }
  /** @internal True once the key was granted and the heartbeat runs (a claim still waiting in line is not). */
  get isGranted() { return this.timer !== undefined; }
  /** Say which version (and fields) you committed; sent with the release. */
  report(version: string | number, fields: string[] = []) { this.change = { version: String(version), fields }; }

  /** @internal */ fail(reason: string) { if (!this.isLost) { this.lostReason = reason; this.lost.abort(); } }
  /** @internal */ start() {
    this.okAt = Date.now();
    this.timer = setInterval(async () => {
      if (this.isLost) return;
      try {
        const r = await this.client.send({ op: "renew", key: this.key, token: this.token });
        if (r.result === "owner" || r.result === "ok") this.okAt = Date.now();
        else this.fail(`renew answered ${r.result}`);
      } catch (e) {
        if (e instanceof DibsProtocolError) this.fail(e.code);
        else if (Date.now() - this.okAt > this.windowMs) this.fail("connection lost for a whole lease window");
      }
      const why = this.client.endedReason(this.token);
      if (why) this.fail(why);
    }, this.windowMs / 3);
    this.timer.unref?.();
  }
  /** @internal */ stop() { if (this.timer) clearInterval(this.timer); }

  /**
   * Hand the key to a specific waiter (`token` from `queue(key)`) until it releases, then it returns to you.
   * Keep this lease open: it renews as usual while the delegate works. A delegate cannot delegate again.
   */
  async delegate(toToken: number): Promise<void> { await this.client.delegate(this.key, this.token, toToken); }

  /**
   * Keep this key for `durationMs` of offline work and stop the heartbeat. Dibs holds it with no renewals (capped by the
   * server's `reserve_max_ms` and the total limit); others queue behind it. Store the returned `key` and `token`; come back
   * with `client.extend` and finish with `client.release`. After this the lease no longer renews or releases: leaving
   * `hold` keeps the reservation. The save still needs your own version check. Needs the `+reserve` capability when the
   * server uses an auth file.
   */
  async reserve(durationMs: number): Promise<Reservation> {
    const res = await this.client.reserve(this.key, this.token, durationMs);
    this.stop();
    this.released = true; // the reservation outlives this object
    this.client.forget(this.token);
    return res;
  }

  /**
   * Stop the heartbeat and hand the lease to you: Dibs keeps the key until the window ends, and from now on
   * `client.renew(key, token)` (from any process) keeps it alive and `client.release(key, token)` ends it. Releasing
   * this object afterwards does nothing. Unlike `reserve` it needs no `--data` and no capability, and the window stays
   * the one you asked for. Returns the `token`: store it.
   */
  detach(): number {
    this.released = true;  // the caller owns the hold now
    this.stop();
    this.client.forget(this.token);
    return this.token;
  }

  async release() {
    if (this.released) return;
    this.released = true;
    this.stop();
    this.client.forget(this.token);
    const req: Msg = { op: "release", key: this.key, token: this.token, idempotency_key: this.idempotencyKey };
    if (this.change) req.change = this.change;
    try { await this.client.send(req); } catch (e) { if (!(e instanceof DibsProtocolError)) throw e; /* already ended: the version check decides */ }
  }
}

/** A key held for offline work: no heartbeat, ends at `expiresAt` (server epoch ms) unless extended. Keep `key` and `token`: they are all you need to come back. */
export interface Reservation { key: string; token: number; expiresAt: number; firstAt?: number; /** ms left, when known (`client.reservation`) */ remainingMs?: number }

/** A waiter's request for a turn (ADR 0013): who asks, why, how long they need. Times are server epoch ms. */
export interface TurnRequest { actor: string; reason?: string; needMs?: number; at: number; expiresAt: number }

/** An open request as an administrator sees it (`client.requests`). `reservedMsLeft` is set when the owner holds an offline reservation, which cannot be delegated. */
export interface OpenRequest { key: string; token: number; waiter: string; request: TurnRequest; owner?: string; reservedMsLeft?: number }

export interface PollResult { changed: Record<string, Msg | null>; state: Record<string, string> }

/** Who owns, waits, views and the version, without the lease clocks that change on every renewal. Same text in every SDK. */
export function fingerprint(rec: Msg): string {
  const t = (c: any) => (c && c.token != null ? String(c.token) : "-");
  const ts = (l: any[] | undefined) => (l ?? []).map(t).join(",");
  return `o${t(rec.owner)}|s${t(rec.suspended)}|q${ts(rec.queue)}|v${rec.version ?? "-"}|w${ts(rec.viewers)}`;
}

export interface DibsEvent { event: string; seq?: number; key: string; token?: number; change?: { version: string; fields: string[] }; [k: string]: any }

export interface ObserveOptions {
  /** Only `changed` events that touch one of these fields are delivered (empty or absent: all). */
  fields?: string[];
  /** Seconds a silent viewer claim lasts; renewed for you. Default 30. */
  window?: number;
  actor?: Actor;
  onEvent: (e: DibsEvent) => void;
  /** Changes were missed and cannot be replayed: re-read the record. */
  onGap?: () => void;
}

/** A viewer claim: renewed, deduplicated by seq, resumed after a reconnect. Created by `client.observe`. */
export class Observation {
  private conn?: Conn;
  private token = 0;
  private last = -1;
  private timer?: NodeJS.Timeout;
  private renewedAt = 0;
  private stopped = false;
  private busy = false;
  private fields: string[];

  /** @internal */
  constructor(private client: Client, readonly key: string, private o: ObserveOptions, private actor: Actor, private windowMs: number) {
    this.fields = o.fields ?? [];
  }

  /** @internal */
  async start() {
    await this.attach(true);
    const every = Math.min(this.windowMs / 3, 1000);
    this.timer = setInterval(() => void this.tick(), every);
    this.timer.unref?.();
  }

  private async attach(first: boolean) {
    const c = await this.client.dial();
    c.onEvent = (m) => this.deliver(m);
    try {
      // First time: a `since` far past the head makes the server answer gap{seq: head}, which is our baseline.
      const w = await c.request({ op: "watch", key: this.key, since: first ? Number.MAX_SAFE_INTEGER : this.last < 0 ? undefined : this.last });
      if (w.result === "gap") {
        if (typeof w.seq === "number" && w.seq > this.last) this.last = w.seq;
        if (!first) this.safely(() => this.o.onGap?.());
      }
      const v = await c.request({ op: "observe", key: this.key, actor: this.actor, window_ms: this.windowMs, fields: this.fields });
      this.token = v.token;
      this.renewedAt = Date.now();
    } catch (e) { c.close(); throw e; }
    this.conn = c;
  }

  private deliver(m: Msg) {
    if (this.stopped || m.key !== this.key) return;
    if (typeof m.seq === "number") {
      if (m.seq <= this.last) return;
      this.last = m.seq;
    }
    // `watch` turns the server-side field filter off, so filter here
    if (m.event === "changed" && this.fields.length && m.change?.fields?.length && !m.change.fields.some((f: string) => this.fields.includes(f))) return;
    this.safely(() => this.o.onEvent(m as DibsEvent));
  }

  private safely(f: () => void) { try { f(); } catch { /* a bad handler must not stop the stream */ } }

  private async tick() {
    if (this.stopped || this.busy) return;
    this.busy = true;
    try {
      if (!this.conn || this.conn.dead) { await this.attach(false); return; }
      if (Date.now() - this.renewedAt < this.windowMs / 3) return;
      try {
        await this.conn.request({ op: "renew", key: this.key, token: this.token });
      } catch (e) {
        if (!(e instanceof DibsProtocolError)) throw e;
        const v = await this.conn.request({ op: "observe", key: this.key, actor: this.actor, window_ms: this.windowMs, fields: this.fields });
        this.token = v.token;   // the claim had expired while we were away: take a new one
      }
      this.renewedAt = Date.now();
    } catch { /* Dibs is away: the next tick tries again; the server expires the claim by itself */ }
    finally { this.busy = false; }
  }

  /** Stop observing: sends `leave` and closes the connection. */
  async close() {
    if (this.stopped) return;
    this.stopped = true;
    if (this.timer) clearInterval(this.timer);
    this.client.dropObserver(this);
    const c = this.conn;
    if (c && !c.dead && this.token) { try { await c.request({ op: "leave", key: this.key, token: this.token }, 2000); } catch { /* best effort */ } }
    c?.close();
  }
}

export class Client {
  private conn?: Conn;
  private connecting?: Promise<Conn>;
  private leases = new Map<number, Lease>();
  private observers = new Set<Observation>();
  private ep = 0;
  readonly actor: Actor;
  private windowMs: number;
  private endpoints: string[];
  private connectTimeoutMs: number;
  private sec: Security;

  constructor(o: ClientOptions = {}) {
    this.endpoints = o.endpoints ?? [process.env.DIBS_ENDPOINT ?? "127.0.0.1:7878"];
    this.actor = o.actor ?? {
      id: process.env.DIBS_ACTOR ?? `${process.title.split(/[\\/]/).pop()}-${process.pid}`,
      kind: (process.env.DIBS_ACTOR_KIND as ActorKind) ?? "code",
    };
    checkKind(this.actor.kind);
    this.windowMs = (o.window ?? 30) * 1000;
    this.connectTimeoutMs = o.connectTimeoutMs ?? 2000;
    const caFile = process.env.DIBS_TLS_CA;
    const t = o.tls ?? (caFile ? { ca: readFileSync(caFile) } : false);
    this.sec = { token: o.token ?? (process.env.DIBS_SECRET || undefined), tls: t === true ? {} : t || null };
  }

  /** @internal */
  async send(req: Msg): Promise<Msg> {
    const r = await (await this.connect()).request(req);
    this.refusedN = 0; // a connection that works: forget the backoff
    return r;
  }

  private refusedN = 0; // connections the server turned away since one last worked
  private refusedUntil = 0;
  private noteRefused = () => {
    // The server is full: do not dial again at once. Wait 0.1 s, doubling to 5 s, with jitter.
    this.refusedN++;
    this.refusedUntil = Date.now() + Math.min(100 * 2 ** (this.refusedN - 1), 5000) * (0.5 + Math.random() / 2);
  };
  /** @internal */ checkRefused() {
    const left = this.refusedUntil - Date.now();
    if (left > 0) throw new DibsUnavailable(`dibs is at its connection limit (too_many_connections); not dialing for ${(left / 1000).toFixed(1)}s`);
  }
  /** @internal */ forget(token: number) { this.leases.delete(token); }
  /** @internal */ endedReason(token: number) { const r = this.conn?.ended.get(token); this.conn?.ended.delete(token); return r; }

  /** @internal a fresh connection of its own (observers keep theirs), trying each endpoint in turn. */
  async dial(): Promise<Conn> {
    this.checkRefused();
    let last: unknown;
    for (let i = 0; i < this.endpoints.length; i++) {
      try { return await Conn.connect(this.endpoints[this.ep++ % this.endpoints.length], this.connectTimeoutMs, this.sec, this.noteRefused); } catch (e) { last = e; }
    }
    throw last instanceof Error ? last : new DibsUnavailable("no dibs endpoint");
  }

  private connect(): Promise<Conn> {
    if (this.conn && !this.conn.dead) return Promise.resolve(this.conn);
    if (!this.connecting) {
      try { this.checkRefused(); } catch (e) { return Promise.reject(e); } // before the async body: its `finally` would run first
    }
    this.connecting ??= (async () => {
      try {
        let last: unknown;
        for (let i = 0; i < this.endpoints.length; i++) {
          const ep = this.endpoints[this.ep++ % this.endpoints.length];
          try {
            const c = await Conn.connect(ep, this.connectTimeoutMs, this.sec, this.noteRefused);
            for (const l of [...this.leases.values()]) {  // claims are server state: renew what we hold
              if (l.isLost) continue;
              try { await c.request({ op: "renew", key: l.key, token: l.token }, 2000); } catch (e) { if (e instanceof DibsProtocolError) l.fail(e.code); }
            }
            this.conn = c;
            return c;
          } catch (e) { last = e; }
        }
        throw last instanceof Error ? last : new DibsUnavailable("no dibs endpoint");
      } finally { this.connecting = undefined; }
    })();
    return this.connecting;
  }

  /** @internal first connect, so a missing server fails at startup. */
  async open(): Promise<this> { await this.connect(); return this; }

  /**
   * Hold `key` while `body` runs, then release (even if it throws). Waits in line if the key is taken.
   * Without a body, returns the Lease and you must call `lease.release()` yourself.
   */
  hold(key: string, opts?: HoldOptions): Promise<Lease>;
  hold<T>(key: string, body: (lease: Lease) => Promise<T> | T): Promise<T>;
  hold<T>(key: string, opts: HoldOptions, body: (lease: Lease) => Promise<T> | T): Promise<T>;
  async hold<T>(key: string, a?: HoldOptions | ((l: Lease) => Promise<T> | T), b?: (l: Lease) => Promise<T> | T): Promise<Lease | T> {
    const opts: HoldOptions = typeof a === "function" ? {} : a ?? {};
    const body = typeof a === "function" ? a : b;
    const lease = await this.acquire(key, opts);
    if (!body) return lease;
    try { return await body(lease); } finally { await lease.release(); }
  }

  /**
   * Hold every key, or none. Tries the keys in sorted order without waiting; on the first busy key it gives back the
   * ones it took and rejects with `DibsBusyAll`, which names every blocked key and its owner. The call only ever gives
   * back what it took itself: a key this client already holds, and a key the same actor already holds through another
   * client or process, are returned as they are and never released by the undo or by the `body` form. Not atomic:
   * others may see part of the set for a moment, and if this process dies half way the taken keys lapse with their
   * window. A set is never queued (waiting for several keys can deadlock), so the `queue` option is ignored.
   * Duplicates count once; at most `HOLD_ALL_MAX_KEYS` keys. The leases come back in sorted key order. Release each
   * one, or pass a `body` to release the ones this call took afterwards.
   */
  holdAll(keys: string[], opts?: HoldOptions): Promise<Lease[]>;
  holdAll<T>(keys: string[], body: (leases: Lease[]) => Promise<T> | T): Promise<T>;
  holdAll<T>(keys: string[], opts: HoldOptions, body: (leases: Lease[]) => Promise<T> | T): Promise<T>;
  async holdAll<T>(keys: string[], a?: HoldOptions | ((l: Lease[]) => Promise<T> | T), b?: (l: Lease[]) => Promise<T> | T): Promise<Lease[] | T> {
    const opts: HoldOptions = typeof a === "function" ? {} : a ?? {};
    const body = typeof a === "function" ? a : b;
    const set = await this.holdAllParts(keys, opts);
    if (!body) return set.leases;
    try { return await body(set.leases); } finally { await undo(set); }
  }

  private async holdAllParts(keys: string[], opts: HoldOptions): Promise<HeldSet> {
    const wanted = [...new Set(keys)].sort();
    if (wanted.length === 0) throw new RangeError("holdAll needs at least one key");
    if (wanted.length > HOLD_ALL_MAX_KEYS) throw new RangeError(`holdAll takes at most ${HOLD_ALL_MAX_KEYS} keys`);
    const have = new Map<string, Lease>();
    for (const l of this.leases.values()) if (l.isGranted && !l.isLost) have.set(l.key, l);
    const todo = wanted.filter((k) => !have.has(k));
    const who = (opts.actor ?? this.actor).id;
    const already = new Set<string>();
    if (todo.length) {
      const recs = await this.statusMany(todo);
      for (const k of todo) if (recs[k]?.owner?.actor?.id === who) already.add(k);
    }
    const got = new Map<string, Lease>();
    const taken: Lease[] = [];
    const borrowed: Lease[] = [];
    const blocked: DibsBusy[] = [];
    if (todo.length && Date.now() >= this.manyOffUntil) {
      const fast = await this.takeMany(todo, opts, who, already);
      if (fast) {  // the server took the whole set in one step
        for (const l of fast) { (already.has(l.key) ? borrowed : taken).push(l); got.set(l.key, l); }
        for (const [k, l] of have) got.set(k, l);
        return { leases: wanted.map((k) => got.get(k)!), taken, borrowed };
      }
    }
    try {
      for (const key of wanted) {
        const mine = have.get(key);
        if (mine) { got.set(key, mine); continue; }
        try {
          const lease = await this.acquire(key, { ...opts, queue: false });
          (already.has(key) ? borrowed : taken).push(lease);
          got.set(key, lease);
        } catch (e) {
          if (e instanceof DibsBusy) { blocked.push(e); break; }
          throw e;
        }
      }
    } catch (e) { await undo({ taken, borrowed }); throw e; }
    if (blocked.length) {
      await undo({ taken, borrowed });
      const rest = wanted.filter((k) => k > blocked[0].key && !have.has(k));
      if (rest.length) {
        try {
          const now = Date.now();
          const recs = await this.statusMany(rest);
          for (const k of rest) {
            const owner = recs[k]?.owner;
            if (owner) blocked.push(new DibsBusy(k, actorOf(owner.actor), Math.max((owner.expires_at ?? 0) - now, 0), (recs[k].queue ?? []).length));
          }
        } catch { /* the first blocker is enough */ }
      }
      throw new DibsBusyAll(blocked);
    }
    return { leases: wanted.map((k) => got.get(k)!), taken, borrowed };
  }

  private manyOffUntil = 0; // before this time `holdAll` does not try the server's `acquire_many`

  /**
   * Try the server's `acquire_many` (all or nothing, one step). Gives the leases, throws `DibsBusyAll` when keys are
   * in the way, and gives `undefined` when the server cannot do it (an older version, `--disable-acquire-many`, or a
   * cluster that is not ready yet): the caller then takes the keys one by one.
   */
  private async takeMany(keys: string[], o: HoldOptions, who: string, already: Set<string>): Promise<Lease[] | undefined> {
    const actor = o.actor ?? this.actor;
    checkKind(actor.kind);
    const windowMs = Math.round((o.window ?? this.windowMs / 1000) * 1000);
    const req: Msg = { op: "acquire_many", keys, actor, window_ms: windowMs, class: o.short ? "short" : "long", urgency: o.urgency ?? "normal" };
    if (o.intent?.length) req.intent = o.intent;
    let r: Msg;
    try { r = await this.send(req); } catch (e) {
      if (e instanceof DibsProtocolError && e.code === "bad_request") { this.manyOffUntil = Date.now() + 30_000; return undefined; }  // try again later: "not available yet" passes once every node is upgraded
      throw e;
    }
    if (r.result === "busy_many") {
      const list = [...(r.blockers ?? [])].sort((x: Msg, y: Msg) => (x.key < y.key ? -1 : x.key > y.key ? 1 : 0));
      throw new DibsBusyAll(list.map((b: Msg) => new DibsBusy(b.key, actorOf(b.owner), b.expires_in_ms ?? 0, b.queue_depth ?? 0)));
    }
    const made: Lease[] = [];
    try {
      for (const ow of r.owners as Msg[]) {  // every grant is known to the undo before the first ack
        const lease = new Lease(this, ow.key, ow.token, windowMs);
        this.leases.set(ow.token, lease);
        made.push(lease);
      }
      for (const lease of made) {
        await this.send({ op: "renew", key: lease.key, token: lease.token });  // the ack after a grant, then keep it alive
        lease.start();
      }
    } catch (e) {
      for (const l of made) this.leases.delete(l.token);
      await undo({ taken: made.filter((l) => !already.has(l.key)), borrowed: made.filter((l) => already.has(l.key)) });
      throw e;
    }
    return made;
  }

  private async acquire(key: string, o: HoldOptions): Promise<Lease> {
    const actor = o.actor ?? this.actor;
    checkKind(actor.kind);
    if (o.signal?.aborted) throw new DibsAborted(`aborted before waiting for '${key}'`);
    const windowMs = (o.window ?? this.windowMs / 1000) * 1000;
    const req: Msg = { op: "acquire", key, actor, window_ms: Math.round(windowMs), class: o.short ? "short" : "long", urgency: o.urgency ?? "normal" };
    if (o.queue === false) req.wait = false;
    if (o.intent?.length) req.intent = o.intent;
    const r = await this.send(req);
    if (r.result === "busy") throw new DibsBusy(key, actorOf(r.owner), r.expires_in_ms ?? 0, r.queue_depth ?? 0);
    if (r.result === "queued" && o.queue === false) throw new DibsBusy(key, undefined, 0, r.position ?? 0);  // the same actor already waits in line (rule 1): that claim is not ours to wait on
    const lease = new Lease(this, key, r.token, windowMs);
    this.leases.set(r.token, lease);
    try {
      if (r.result === "queued") {
        o.onQueued?.(r.position ?? 0);
        const how = await this.waitTurn(lease, windowMs, o.waitTimeout, o.signal);
        if (how !== "granted") {
          await this.send({ op: "leave", key, token: r.token }).catch(() => undefined);
          if (how === "aborted") throw new DibsAborted(`aborted while waiting for '${key}'`);
          throw new DibsWaitTimeout(`gave up waiting for '${key}' after ${o.waitTimeout}s`);
        }
      }
      await this.send({ op: "renew", key, token: r.token });  // the ack after a grant, then keep it alive
      lease.start();
      if (r.result === "queued" && o.signal?.aborted) {       // granted at the very moment the caller left: give it back
        await lease.release();
        throw new DibsAborted(`aborted while waiting for '${key}'`);
      }
      return lease;
    } catch (e) { this.leases.delete(r.token); throw e; }
  }

  private async waitTurn(lease: Lease, windowMs: number, timeoutS?: number, signal?: AbortSignal): Promise<"granted" | "timeout" | "aborted"> {
    const end = timeoutS == null ? Infinity : Date.now() + timeoutS * 1000;
    const every = windowMs / 3;
    let renewedAt = Date.now();
    for (;;) {
      if (signal?.aborted) return "aborted";
      // wake often enough to notice an abort (200 ms), but renew the queued claim only every window/3
      const step = Math.min(signal ? 200 : Infinity, Math.max(renewedAt + every - Date.now(), 0), Math.max(end - Date.now(), 0));
      const c = await this.connect();
      if (await c.waitGranted(lease.token, step)) return "granted";
      if (signal?.aborted) return "aborted";
      if (Date.now() >= end) return "timeout";
      if (Date.now() - renewedAt >= every) {
        const r = await this.send({ op: "renew", key: lease.key, token: lease.token });  // keeps a queued claim alive
        renewedAt = Date.now();
        if (r.result === "owner") return "granted";
      }
    }
  }

  /**
   * Say you are looking at `key` (read presence) and get its events: `changed`, `granted`, `ended`,
   * `queue_changed`, `viewer_joined`, `viewer_left`. Viewers never queue or block anyone. The viewer claim is
   * renewed for you and re-taken after a reconnect; missed changes are replayed, and `onGap` fires when they
   * cannot be (re-read the record from your database then). `close()` leaves.
   */
  async observe(key: string, o: ObserveOptions): Promise<Observation> {
    const ob = new Observation(this, key, o, o.actor ?? this.actor, (o.window ?? 30) * 1000);
    await ob.start();
    this.observers.add(ob);
    return ob;
  }
  /** @internal */ dropObserver(o: Observation) { this.observers.delete(o); }

  /**
   * Change the urgency of a waiter (any caller may; `token` comes from `status(key).queue[]`). Only queued claims
   * can be changed: the reply is a `DibsProtocolError` with code `not_queued` for anything else.
   */
  async reprioritize(key: string, token: number, urgency: "normal" | "high", by?: Actor): Promise<void> {
    await this.send({ op: "reprioritize", key, token, urgency, actor: by ?? this.actor });
  }

  /**
   * Override the cut-in cap and the aging time for every key under `prefix` (the longest matching prefix wins; fields
   * you leave out use the server's value). `null` removes the override. This is an operator action: in your app, check
   * who may call it.
   */
  async setPolicy(prefix: string, policy: { cutinCapMs?: number; ageToHighMs?: number; reserveMaxTotalMs?: number } | null): Promise<void> {
    const req: Msg = { op: "set_policy", prefix };
    if (policy) {
      req.policy = {};
      if (policy.cutinCapMs !== undefined) req.policy.cutin_cap_ms = policy.cutinCapMs;
      if (policy.ageToHighMs !== undefined) req.policy.age_to_high_ms = policy.ageToHighMs;
      if (policy.reserveMaxTotalMs !== undefined) req.policy.reserve_max_total_ms = policy.reserveMaxTotalMs;
    }
    await this.send(req);
  }

  /** Make the lease `token` on `key` an offline reservation of `durationMs` (see `Lease.reserve`). */
  async reserve(key: string, token: number, durationMs: number): Promise<Reservation> {
    return this.reservationOf(key, await this.send({ op: "reserve", key, token, duration_ms: this.ms(durationMs) }));
  }

  /**
   * Move the end of a reservation to `durationMs` from now. It never moves earlier and is cut at the total limit
   * (`DibsProtocolError` code `limit_exceeded` when that is used up). Call it when you come back. Only the actor the
   * token was issued to may use it, from any device.
   */
  async extend(key: string, token: number, durationMs: number): Promise<Reservation> {
    return this.reservationOf(key, await this.send({ op: "extend", key, token, duration_ms: this.ms(durationMs) }));
  }

  /**
   * One heartbeat from a stored `key` and `token` (a lease from `lease.detach()`, or any claim you hold): moves the end
   * to now plus the window you asked for at acquire and returns the new end (server epoch ms). It takes no window, the
   * server keeps it. `DibsProtocolError` `unknown_token` or `not_owner` means the hold is gone; a claim that is only
   * queued or viewing is not a hold and gets `not_owner` too. Call it about every third of the window.
   */
  async renew(key: string, token: number): Promise<number> {
    const r = await this.send({ op: "renew", key, token });
    if (r.result !== "owner") throw new DibsProtocolError("not_owner", `renew answered ${r.result}`);
    return r.expires_at as number;
  }

  /** Give the key back from a stored `key` and `token` (a reservation you come back to). Pass the version you saved so watchers see it. */
  async release(key: string, token: number, change?: { version: string | number; fields?: string[] }): Promise<void> {
    const req: Msg = { op: "release", key, token };
    if (change) req.change = { version: String(change.version), fields: change.fields ?? [] };
    await this.send(req);
  }

  /**
   * End the hold on `key`, a lease or a reservation, whoever holds it. `then` (a queued token) goes next; without it the
   * usual order applies. An administrator action: needs `+break`; `unknown_token` when nobody holds the key, `not_queued`
   * when `then` is not waiting. The audit log names who broke it.
   */
  async break(key: string, then?: number): Promise<void> {
    const req: Msg = { op: "break", key };
    if (then !== undefined) req.then = then;
    await this.send(req);
  }

  /**
   * A waiter asks the owner for a turn (ADR 0013); `token` is the waiter's own, from `status(key).queue[]`. Nothing is
   * taken from anyone: the owner accepts with `lease.delegate` or declines with `declineTurn`, and a silent owner lets it lapse.
   * One open request per claim; a new one replaces it after the server's gap (`limit_exceeded` if too soon or `reason` is
   * too long). `by` is who asks, a human may ask for an agent.
   */
  async requestTurn(key: string, token: number, opts: { reason?: string; needMs?: number; by?: Actor } = {}): Promise<void> {
    const req: Msg = { op: "request_turn", key, token, actor: opts.by ?? this.actor };
    if (opts.reason !== undefined) req.reason = opts.reason;
    if (opts.needMs !== undefined) req.need_ms = opts.needMs;
    await this.send(req);
  }

  /** The owner (`token`) declines the request of the waiter `to`, with an optional `note` the waiter sees. */
  async declineTurn(key: string, token: number, to: number, note?: string): Promise<void> {
    const req: Msg = { op: "decline_turn", key, token, to };
    if (note !== undefined) req.note = note;
    await this.send(req);
  }

  /** Open requests for turns on keys under `prefix` (all keys when omitted), oldest first. An administrator call: needs `+break`. */
  async requests(prefix?: string): Promise<OpenRequest[]> {
    const r = await this.send(prefix === undefined ? { op: "requests" } : { op: "requests", prefix });
    return (r.requests ?? []).map((q: any): OpenRequest => ({
      key: q.key, token: q.token, waiter: q.waiter, owner: q.owner ?? undefined, reservedMsLeft: q.reserved_ms_left ?? undefined,
      request: { actor: q.request.actor, reason: q.request.reason ?? undefined, needMs: q.request.need_ms ?? undefined, at: q.request.at, expiresAt: q.request.expires_at },
    }));
  }

  /** The offline reservation on `key` with the time left, or null when it is free or held by a plain lease. Use it to tell a waiter "reserved for offline editing, N minutes left". */
  async reservation(key: string): Promise<Reservation | null> {
    const o = (await this.status(key))?.owner;
    if (!o?.reservation) return null;
    const now = (await this.ping()).now;
    return { key, token: o.token, expiresAt: o.expires_at, firstAt: o.reservation.first_at, remainingMs: typeof now === "number" ? Math.max(o.expires_at - now, 0) : undefined };
  }

  private ms(d: number): number { if (!(d > 0)) throw new RangeError("duration is in milliseconds and must be positive"); return Math.max(1, Math.round(d)); }
  private reservationOf(key: string, r: Msg): Reservation { return { key, token: r.token, expiresAt: r.expires_at }; }

  /** Hand the key you hold (`token`) to the waiter `to` until it releases. Prefer `lease.delegate(to)`. */
  async delegate(key: string, token: number, to: number): Promise<void> {
    await this.send({ op: "delegate", key, token, to });
  }

  /**
   * The waiters in promotion order (who gets the key next): `{ token, actor, class, urgency, effective, why }`,
   * `why` being `urgent`, `aged`, `cut_in` or `fifo`. `status(key).queue` is the same people in arrival order.
   */
  async queue(key: string): Promise<{ token: number; actor: string; class: string; urgency: string; effective: string; why: string }[]> {
    return (await this.send({ op: "status", key })).queue ?? [];
  }

  /** The key's record (`owner`, `queue`, `viewers`), or null when nobody holds it. */
  /** The server's answer to a ping: `now` (its clock, ms); on a cluster node also `role` and `leader`. */
  async ping(): Promise<Msg> { const { id, result, ...rest } = await this.send({ op: "ping" }); return rest; }

  async status(key: string): Promise<Msg | null> { return (await this.send({ op: "status", key })).record ?? null; }
  async statusMany(keys: string[]): Promise<Record<string, Msg>> { return (await this.send({ op: "status_many", keys })).records ?? {}; }

  /**
   * What changed since the last look, for a page that polls: `const r = await dibs.poll(keys, last); last = r.state;`.
   * `changed` has the records whose owner, queue, viewers or version differ from `last` (`null`: it went idle); the first
   * call, with no `last`, returns every record that is not idle. Pass `state` back next time.
   */
  async poll(keys: string[], last: Record<string, string> = {}): Promise<PollResult> {
    const records = await this.statusMany(keys);
    const changed: Record<string, Msg | null> = {}, state: Record<string, string> = {};
    for (const k of keys) {
      const rec = records[k] ?? null;
      const fp = rec ? fingerprint(rec) : "";
      if (fp) state[k] = fp;
      if (fp !== (last[k] ?? "")) changed[k] = rec;
    }
    return { changed, state };
  }
  async outcome(idempotencyKey: string): Promise<Msg | null> { return (await this.send({ op: "outcome", idempotency_key: idempotencyKey })).outcome ?? null; }

  /**
   * Connect/Express middleware: `app.put("/notes/:id", dibs.guard("note/:id"), handler)`.
   * The key's `:name` parts come from `req.params`. The hold lasts until the response is sent.
   * Another actor holds it: 423 (or wait in line with `{ queue: true }`). Dibs down: 503.
   * The actor is `req.user?.name`, else the `X-Dibs-Actor` header (kind from `X-Dibs-Actor-Kind`).
   */
  guard(template: string, opts: HoldOptions = {}): (req: any, res: any, next: (e?: unknown) => void) => void {
    return (req, res, next) => {
      const key = template.replace(/[:{](\w+)\}?/g, (_m, n) => encodeURIComponent(String(req.params?.[n] ?? "")));
      const kind = String(req.headers?.["x-dibs-actor-kind"] ?? "human");
      if (!(KINDS as readonly string[]).includes(kind)) {
        res.status(400).json({ error: "bad_actor_kind", code: "bad_actor_kind", hint: `'${kind}' is not an actor kind; send X-Dibs-Actor-Kind as one of: ${KINDS.join(", ")}.` });
        return;
      }
      const id = req.user?.name ?? String(req.headers?.["x-dibs-actor"] || "anonymous");
      const actor: Actor = { id, kind: kind as ActorKind };
      const gone = new AbortController();           // with { queue: true }: stop waiting when the caller hangs up
      res.on("close", () => gone.abort());
      this.acquire(key, { queue: false, signal: gone.signal, ...opts, actor }).then((lease) => {
        let done = false;
        const end = () => { if (!done) { done = true; void lease.release(); } };
        res.on("finish", end);
        res.on("close", end);
        res.locals && (res.locals.dibsLease = lease);
        next();
      }, (e) => {
        if (e instanceof DibsAborted) return;          // the caller is gone: nobody to answer
        if (e instanceof DibsBusy) {
          res.set?.("Retry-After", String(Math.max(1, Math.ceil(e.expiresInMs / 1000))));
          res.status(423).json({ error: "locked", code: "locked", key, owner: e.owner && { id: e.owner.id, kind: e.owner.kind },
            expires_in_ms: e.expiresInMs, queue_depth: e.queueDepth,
            hint: "another actor owns this record; retry after expires_in_ms, or guard the route with { queue: true } to wait in line." });
        } else if (e instanceof DibsUnavailable || e instanceof DibsProtocolError) {
          res.set?.("Retry-After", "1");
          res.status(503).json({ error: "dibs_unavailable", code: "dibs_unavailable", key,
            hint: "the Dibs server cannot be reached, so this write is refused (fail closed); retry shortly." });
        } else next(e);
      });
    };
  }

  close() {
    for (const l of this.leases.values()) l.stop();
    for (const o of [...this.observers]) void o.close();
    this.conn?.close();
  }
}

function checkKind(kind: string) {
  if (!(KINDS as readonly string[]).includes(kind))
    throw new DibsError(`kind must be one of ${KINDS.join(", ")} (an AI working alone is 'autonomous', a job is 'code')`);
}

/** Connect to Dibs. `endpoint` falls back to `$DIBS_ENDPOINT`, then `127.0.0.1:7878`. */
export async function connect(endpoint?: string | ClientOptions, actor?: Actor): Promise<Client> {
  const o: ClientOptions = typeof endpoint === "object" ? endpoint : { endpoints: endpoint ? [endpoint] : undefined, actor };
  return new Client(o).open();
}

export interface RetryOptions {
  /** Tries in all, the first included. Default 5. */
  attempts?: number;
  /** First back-off ceiling in ms; it doubles per attempt up to `capMs`. Default 50. */
  baseMs?: number;
  /** Largest back-off ceiling in ms. Default 2000. */
  capMs?: number;
  /** Which errors to retry. Default: `DibsConflict` (your own version check failed). */
  retryOn?: (e: unknown) => boolean;
}

/**
 * Run `fn` again when your version check fails, sleeping a random time between 0 and min(capMs, baseMs * 2^try)
 * (full jitter, so callers that collided do not collide again). `fn` must read afresh each time, e.g. re-read the
 * record inside the hold. Other errors, and the last conflict, are thrown. A lost ack (`DibsUnavailable`) is
 * deliberately not retried: ask `client.outcome(lease.idempotencyKey)` first, because the write may have applied.
 */
export async function retryConflicts<T>(fn: () => Promise<T>, o: RetryOptions = {}): Promise<T> {
  const attempts = o.attempts ?? 5, base = o.baseMs ?? 50, cap = o.capMs ?? 2000;
  const retryOn = o.retryOn ?? ((e: unknown) => e instanceof DibsConflict);
  for (let i = 0; ; i++) {
    try { return await fn(); } catch (e) {
      if (i + 1 >= attempts || !retryOn(e)) throw e;
      await new Promise((res) => setTimeout(res, Math.random() * Math.min(cap, base * 2 ** i)));
    }
  }
}
