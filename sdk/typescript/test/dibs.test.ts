/** Runs against a real dibsd: `npm test` (needs target/debug/dibsd). */
import * as assert from "assert";
import { execFileSync, spawn } from "child_process";
import { mkdtempSync, readFileSync, writeFileSync } from "fs";
import { tmpdir } from "os";
import * as path from "path";
import { DibsTestServer } from "../src/testing";
import { Client, connect, DibsAborted, DibsBusy, DibsBusyAll, HOLD_ALL_MAX_KEYS, DibsConflict, DibsProtocolError, retryConflicts, DibsUnavailable, DibsWaitTimeout, Actor } from "../src";

const root = path.resolve(__dirname, "..", "..", "..", "..");
const exe = process.env.DIBSD ?? path.join(root, "target", "debug", process.platform === "win32" ? "dibsd.exe" : "dibsd");
const port = 30000 + Math.floor(Math.random() * 10000);
const ep = `127.0.0.1:${port}`;
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const as = (id: string, kind: Actor["kind"] = "human") => ({ id, kind });
const c = (who: Actor, window?: number) => connect({ endpoints: [ep], actor: who, window });
/** The ops this client sends, in order. */
function spy(client: Client): string[] {
  const sent: string[] = [], real = client.send.bind(client);
  (client as any).send = (req: any) => { sent.push(req.op); return real(req); };
  return sent;
}

async function main() {
  const proc = spawn(exe, ["--dev", "--listen", ep], { stdio: "ignore" });
  try {
    for (let i = 0; i < 50; i++) { try { (await connect(ep)).close(); break; } catch { await sleep(100); } }
    const tests: Record<string, () => Promise<void>> = {
      async "hold shows the owner and release frees it"() {
        const a = await c(as("alice"));
        await a.hold("t/1", async (lease) => {
          assert.ok(lease.token > 0);
          assert.equal((await a.status("t/1"))!.owner.actor.id, "alice");
          lease.report(3, ["title"]);
        });
        assert.equal(await a.status("t/1"), null);
      },
      async "poll returns only what changed since the last look"() {
        const a = await c(as("alice")), b = await c(as("bob"));
        const keys = ["poll/1", "poll/2"];
        let r = await a.poll(keys);
        assert.deepEqual([r.changed, r.state], [{}, {}]);
        const lease = await a.hold("poll/1");
        r = await a.poll(keys, r.state);
        assert.deepEqual(Object.keys(r.changed), ["poll/1"]);
        assert.equal(r.changed["poll/1"]!.owner.actor.id, "alice");
        assert.deepEqual((await a.poll(keys, r.state)).changed, {});        // nothing moved: a renewal is not a change
        const waiting = b.hold("poll/1", { waitTimeout: 10 });
        while (((await a.status("poll/1"))?.queue ?? []).length < 1) await sleep(20);
        const r2 = await a.poll(keys, r.state);
        assert.deepEqual(Object.keys(r2.changed), ["poll/1"]);
        assert.equal(r2.changed["poll/1"]!.queue.length, 1);
        await lease.release();
        const bl = await waiting;
        const r3 = await a.poll(keys, r2.state);
        assert.equal(r3.changed["poll/1"]!.owner.actor.id, "bob");
        await bl.release();
        const r4 = await a.poll(keys, r3.state);
        assert.deepEqual([r4.changed, r4.state], [{ "poll/1": null }, {}]);   // idle again
      },
      async "busy without a queue names the owner"() {
        const a = await c(as("alice")), b = await c(as("bob", "autonomous"));
        const l = await a.hold("t/2");
        await assert.rejects(b.hold("t/2", { queue: false }), (e: any) => e instanceof DibsBusy && e.owner?.id === "alice");
        await l.release();
      },
      async "the queue is FIFO"() {
        const [a, b, d] = [await c(as("a")), await c(as("b")), await c(as("c"))];
        const order: string[] = [];
        const la = await a.hold("t/3");
        const go = (cl: Client, n: string) => cl.hold("t/3", async () => { order.push(n); await sleep(200); });
        const pb = go(b, "b"); await sleep(300);
        const pd = go(d, "c"); await sleep(300);
        assert.deepEqual(order, []);
        await la.release(); await Promise.all([pb, pd]);
        assert.deepEqual(order, ["b", "c"]);
      },
      async "wait timeout leaves no ghost in the queue"() {
        const a = await c(as("a")), b = await c(as("b"));
        const la = await a.hold("t/4");
        const t0 = Date.now();
        await assert.rejects(b.hold("t/4", { waitTimeout: 0.5 }), DibsWaitTimeout);
        assert.ok(Date.now() - t0 < 3000);
        await la.release();
        await b.hold("t/4", async () => undefined);
      },
      async "an aborted wait leaves the queue at once and never gets the key"() {
        const a = await c(as("a")), b = await c(as("b"));
        const la = await a.hold("t/6");
        const ac = new AbortController();
        const waiting = b.hold("t/6", { signal: ac.signal });
        await sleep(400);
        assert.equal((await a.status("t/6"))!.queue.length, 1, "b is waiting in line");
        const t0 = Date.now();
        ac.abort();
        await assert.rejects(waiting, DibsAborted);
        assert.ok(Date.now() - t0 < 1000, "noticed within a second");
        assert.equal((await a.status("t/6"))!.queue?.length ?? 0, 0, "no ghost left in the line");
        await la.release();
        assert.equal(await a.status("t/6"), null, "free, not granted to the one who left");
        await assert.rejects(b.hold("t/6", { signal: ac.signal }), DibsAborted);   // already aborted: does not even queue
      },
      async "observe sees changes, filters by field, shows presence and leaves on close"() {
        const a = await c(as("a")), v = await c(as("viewer", "assisted"));
        const seen: string[] = [];
        const ob = await v.observe("t/7", { fields: ["title"], onEvent: (e) => seen.push(e.event) });
        const rec = await a.status("t/7");
        assert.equal(rec?.viewers?.length, 1, "the viewer shows in status");
        await a.hold("t/7", async (l) => l.report(2, ["body"]));    // a change to another field
        await a.hold("t/7", async (l) => l.report(3, ["title"]));    // a change the viewer cares about
        await sleep(300);
        assert.equal(seen.filter((x) => x === "changed").length, 1, `only the title change: ${seen}`);
        assert.ok(seen.includes("viewer_joined") && seen.includes("ended"), `presence and owner events arrive: ${seen}`);
        await ob.close();
        assert.equal((await a.status("t/7")), null, "viewer left");
      },
      async "observe resumes after a dropped connection and replays what it missed"() {
        const a = await c(as("a")), v = await c(as("viewer", "assisted"));
        const versions: string[] = [];
        const ob = await v.observe("t/8", { window: 1.5, onEvent: (e) => { if (e.event === "changed") versions.push(e.change!.version); } });
        await a.hold("t/8", async (l) => l.report(1, ["x"]));
        await sleep(200);
        (ob as any).conn.close();                                  // the viewer's connection drops
        await a.hold("t/8", async (l) => l.report(2, ["x"]));      // missed while away
        await sleep(2500);
        await a.hold("t/8", async (l) => l.report(3, ["x"]));
        await sleep(300);
        assert.deepEqual(versions, ["1", "2", "3"], "nothing lost, nothing twice");
        assert.equal((await a.status("t/8"))?.viewers?.length, 1, "viewer re-took its claim");
        await ob.close();
      },
      async "high urgency, declared or set later by anyone, goes ahead of waiters in line"() {
        const a = await c(as("a")), b = await c(as("b")), j = await c(as("job", "code")), p = await c(as("promoter"));
        const la = await a.hold("t/9");
        const order: string[] = [];
        const wb = b.hold("t/9", async () => { order.push("b"); });                       // first in line, normal
        await sleep(150);
        const wj = j.hold("t/9", { urgency: "high" }, async () => { order.push("job"); }); // declared high: ahead of b
        await sleep(150);
        let q = await a.queue("t/9");
        assert.deepEqual(q.map((e) => e.actor), ["job", "b"]);
        assert.equal(q[0].why, "urgent");
        const wp = p.hold("t/9", async () => { order.push("p"); });                       // last, normal
        await sleep(150);
        q = await a.queue("t/9");
        await a.reprioritize("t/9", q.find((e) => e.actor === "promoter")!.token, "high");  // someone promotes it
        q = await a.queue("t/9");
        assert.deepEqual(q.map((e) => e.actor), ["job", "promoter", "b"]);
        await la.release();
        await Promise.all([wb, wj, wp]);
        assert.deepEqual(order, ["job", "p", "b"]);
      },
      async "detach stops the heartbeat; renew by key and token keeps the hold, release ends it"() {
        const a = await c(as("alice")), b = await c(as("bob"));
        const lease = await a.hold("dt/1");
        const token = lease.detach();
        assert.equal(token, lease.token);
        await lease.release();  // does nothing now
        assert.equal((await b.status("dt/1"))!.owner.actor.id, "alice");
        const before = (await b.status("dt/1"))!.owner.expires_at;
        await sleep(50);
        const end = await a.renew("dt/1", token);
        assert.ok(end > before, "renew moves the end");
        assert.equal((await b.status("dt/1"))!.owner.expires_at, end);
        await a.release("dt/1", token);
        assert.equal(await b.status("dt/1"), null);
        await assert.rejects(a.renew("dt/1", token), (e: any) => e instanceof DibsProtocolError && (e.code === "unknown_token" || e.code === "not_owner"));
      },
      async "holdAll takes every key, sorted, and releases them together"() {
        const a = await c(as("alice")), b = await c(as("bob"));
        const leases = await a.holdAll(["ha/3", "ha/1", "ha/2", "ha/1"]);
        assert.deepEqual(leases.map((l) => l.key), ["ha/1", "ha/2", "ha/3"]);
        assert.equal((await b.status("ha/3"))!.owner.actor.id, "alice");
        for (const l of leases) await l.release();
        assert.deepEqual([await b.status("ha/1"), await b.status("ha/2"), await b.status("ha/3")], [null, null, null]);
      },
      async "holdAll takes the set with one acquire_many"() {
        const a = await c(as("alice")), b = await c(as("bob"));
        const sent = spy(a);
        const leases = await a.holdAll(["hm/2", "hm/1", "hm/3"]);
        assert.deepEqual(leases.map((l) => l.key), ["hm/1", "hm/2", "hm/3"]);
        assert.equal(sent.filter((o) => o === "acquire_many").length, 1);
        assert.ok(!sent.includes("acquire"));
        assert.equal((await b.status("hm/2"))!.owner.actor.id, "alice");
        for (const l of leases) await l.release();
        assert.equal(await b.status("hm/2"), null);
      },
      async "holdAll names every blocker from one acquire_many and takes nothing"() {
        const a = await c(as("alice")), b = await c(as("bob")), d = await c(as("carol"));
        const lb = await b.hold("hn/2"), ld = await d.hold("hn/3");
        const sent = spy(a);
        await assert.rejects(a.holdAll(["hn/1", "hn/2", "hn/3"]), (e: any) =>
          e instanceof DibsBusyAll && e.blocked.map((x: any) => `${x.key}:${x.owner.id}`).join() === "hn/2:bob,hn/3:carol");
        assert.deepEqual(sent, ["status_many", "acquire_many"]);
        assert.equal(await b.status("hn/1"), null);
        await lb.release(); await ld.release();
      },
      async "holdAll returns a key the same actor holds elsewhere and never releases it"() {
        const a1 = await c(as("alice")), a2 = await c(as("alice"));
        const held = await a1.hold("ho/2");
        const leases = await a2.holdAll(["ho/1", "ho/2"]);
        assert.deepEqual(leases.map((l) => l.key), ["ho/1", "ho/2"]);
        await a2.holdAll(["ho/1", "ho/2", "ho/3"], async () => undefined);
        assert.equal((await a1.status("ho/2"))!.owner.actor.id, "alice");   // the guard did not release the borrowed key
        assert.equal(await a1.status("ho/3"), null);
        for (const l of leases) await l.release();
        await held.release();
      },
      async "holdAll falls back to one acquire per key when the server refuses acquire_many"() {
        const srv = await DibsTestServer.start({ args: ["--disable-acquire-many"] });
        try {
          const a = await connect({ endpoints: [srv.endpoint], actor: as("alice") }), b = await connect({ endpoints: [srv.endpoint], actor: as("bob") });
          const sent = spy(a);
          const leases = await a.holdAll(["hp/1", "hp/2"]);
          assert.equal(sent.filter((o) => o === "acquire_many").length, 1);
          assert.equal(sent.filter((o) => o === "acquire").length, 2);
          assert.equal((await b.status("hp/2"))!.owner.actor.id, "alice");
          for (const l of leases) await l.release();
          sent.length = 0;
          for (const l of await a.holdAll(["hp/3"])) await l.release();
          assert.ok(!sent.includes("acquire_many"));                  // remembered for a while
          const held = await b.hold("hp/5");
          await assert.rejects(a.holdAll(["hp/4", "hp/5"]), (e: any) => e instanceof DibsBusyAll);
          assert.equal(await b.status("hp/4"), null);
          await held.release();
        } finally { await srv.stop(); }
      },
      async "holdAll with a busy key holds nothing and names every blocker"() {
        const a = await c(as("alice")), b = await c(as("bob")), d = await c(as("carol"));
        const l2 = await b.hold("hb/2"), l4 = await d.hold("hb/4");
        try {
          await assert.rejects(a.holdAll(["hb/1", "hb/2", "hb/3", "hb/4"]), (e: any) => {
            assert.ok(e instanceof DibsBusyAll);
            assert.deepEqual(e.blocked.map((x: DibsBusy) => [x.key, x.owner?.id]), [["hb/2", "bob"], ["hb/4", "carol"]]);
            return true;
          });
          assert.deepStrictEqual([await b.status("hb/1"), await b.status("hb/3")], [null, null]);
        } finally { await l2.release(); await l4.release(); }
      },
      async "holdAll keeps keys this client already holds, also when it fails"() {
        const a = await c(as("alice")), b = await c(as("bob"));
        const mine = await a.hold("hc/1"), theirs = await b.hold("hc/3");
        await assert.rejects(a.holdAll(["hc/1", "hc/2", "hc/3"]), (e: any) => e instanceof DibsBusyAll && e.blocked.length === 1 && e.blocked[0].key === "hc/3");
        assert.equal((await b.status("hc/1"))!.owner.actor.id, "alice");
        assert.equal(await b.status("hc/2"), null);
        await theirs.release();
        const leases = await a.holdAll(["hc/1", "hc/2", "hc/3"]);
        assert.equal(leases[0], mine);
        await leases[1].release(); await leases[2].release();
        assert.equal((await b.status("hc/1"))!.owner.actor.id, "alice");
        await mine.release();
      },
      async "a failed ack releases every key of the set"() {
        const a = await c(as("alice")), b = await c(as("bob"));
        const real = a.send.bind(a);
        (a as any).send = (req: any) => { if (req.op === "renew") throw new Error("ack failed"); return real(req); };
        await assert.rejects(a.holdAll(["hk/1", "hk/2", "hk/3"]), /ack failed/);
        (a as any).send = real;
        assert.deepStrictEqual([await b.status("hk/1"), await b.status("hk/2"), await b.status("hk/3")], [null, null, null]);
      },
      async "holdAll ignores the queue option and never waits"() {
        const a = await c(as("alice")), b = await c(as("bob"));
        const theirs = await b.hold("he/1");
        await assert.rejects(a.holdAll(["he/1"], { queue: true }), DibsBusyAll);
        assert.deepEqual((await b.status("he/1"))!.queue, []);
        await theirs.release();
      },
      async "holdAll leaves a hold the caller already had, and a hold of the same actor from another connection"() {
        const a = await c(as("alice")), a2 = await c(as("alice")), b = await c(as("bob"));
        const mine = await a.hold("hf/1");
        await a.holdAll(["hf/1", "hf/2"], async () => {});
        assert.equal((await b.status("hf/1"))!.owner.actor.id, "alice");
        assert.equal(mine.isLost, false);
        assert.equal(await b.status("hf/2"), null);
        await mine.release();
        const other = await a2.hold("hg/1");
        const theirs = await b.hold("hg/3");
        await assert.rejects(a.holdAll(["hg/1", "hg/2", "hg/3"]), (e: any) => e instanceof DibsBusyAll && e.blocked.length === 1);
        assert.equal((await b.status("hg/1"))!.owner.actor.id, "alice");
        assert.equal(other.isLost, false);
        assert.equal(await b.status("hg/2"), null);
        await theirs.release();
        await a.holdAll(["hg/1", "hg/2"], async () => {});
        assert.equal((await b.status("hg/1"))!.owner.actor.id, "alice");
        await other.release();
      },
      async "a claim still waiting in line is not a hold for holdAll"() {
        const a = await c(as("alice")), b = await c(as("bob"));
        const theirs = await b.hold("hh/1");
        const waiting = a.hold("hh/1", { waitTimeout: 3 }).then((l) => l.release(), () => undefined);
        for (let i = 0; i < 250 && !((await b.status("hh/1"))!.queue ?? []).length; i++) await sleep(20);
        await assert.rejects(a.holdAll(["hh/1"]), DibsBusyAll);
        await theirs.release();
        await waiting;
      },
      async "holdAll refuses an empty list and too many keys; the body form releases after an error"() {
        const a = await c(as("alice")), b = await c(as("bob"));
        await assert.rejects(a.holdAll([]), RangeError);
        await assert.rejects(a.holdAll(Array.from({ length: HOLD_ALL_MAX_KEYS + 1 }, (_, i) => `hd/many${i}`)), RangeError);
        await assert.rejects(a.holdAll(["hd/1", "hd/2"], async () => { throw new Error("boom"); }), /boom/);
        assert.deepEqual([await b.status("hd/1"), await b.status("hd/2")], [null, null]);
      },
      async "a policy for a prefix changes how long a waiter takes to age"() {
        const a = await c(as("a")), b = await c(as("b"));
        const la = await a.hold("t/11");
        const wb = b.hold("t/11", async () => {});
        await sleep(150);
        assert.equal((await a.queue("t/11"))[0].why, "fifo");                              // the server's default: 5 minutes
        await a.setPolicy("t/", { ageToHighMs: 100 });                                     // 0 would switch aging off
        await sleep(250);
        const e = (await a.queue("t/11"))[0];
        assert.equal(e.why, "aged");                                                       // it has waited longer than that
        assert.equal(e.effective, "high");
        await a.setPolicy("t/", null);                                                     // removing it is accepted (a waiter that already aged stays aged)
        await la.release();
        await wb;
      },
      async "a delegated key goes to the chosen waiter and comes back to the delegator"() {
        const a = await c(as("a")), b = await c(as("b")), x = await c(as("x"));
        const la = await a.hold("t/10");
        const order: string[] = [];
        const wx = x.hold("t/10", async () => { order.push("x"); });                     // first in line
        await sleep(150);
        const wb = b.hold("t/10", async () => { order.push("b"); });                     // second
        await sleep(150);
        const q = await a.queue("t/10");
        await la.delegate(q.find((e) => e.actor === "b")!.token);                        // "let b go first"
        await wb;
        assert.deepEqual(order, ["b"], "b went ahead of x");
        assert.equal(la.isLost, false, "the delegator still owns it afterwards");
        assert.equal((await a.status("t/10"))!.owner.actor.id, "a", "the key came back to a");
        await la.release();
        await wx;
        assert.deepEqual(order, ["b", "x"]);
      },
      async "retryConflicts retries a failed version check with backoff and then gives up"() {
        let tries = 0;
        const v = await retryConflicts(async () => { if (++tries < 3) throw new DibsConflict("stale"); return tries; }, { baseMs: 5, capMs: 10 });
        assert.equal(v, 3);
        tries = 0;
        await assert.rejects(retryConflicts(async () => { tries++; throw new DibsConflict("stale"); }, { attempts: 4, baseMs: 1, capMs: 2 }), DibsConflict);
        assert.equal(tries, 4);
        tries = 0;
        await assert.rejects(retryConflicts(async () => { tries++; throw new Error("boom"); }, { baseMs: 1 }), /boom/);
        assert.equal(tries, 1, "other errors are not retried");
      },
      async "a lease outlives its window while alive and frees when the holder dies"() {
        const a = await c(as("a"), 0.9), b = await c(as("b"));
        const la = await a.hold("t/5");
        await sleep(2000);
        assert.equal(la.isLost, false);
        await assert.rejects(b.hold("t/5", { queue: false }), DibsBusy);
        a.close();
        const t0 = Date.now();
        await b.hold("t/5", { waitTimeout: 5 }, async () => assert.ok(Date.now() - t0 < 3000));
      },
      async "guard answers 423 with the owner, then passes the owner's own request and releases at the end"() {
        const g = await c(as("svc", "code"));
        const holder = await c(as("bob"));
        const l = await holder.hold("note/9");
        const res = () => {
          const h: Record<string, any> = { code: 0, body: null, ev: {} as Record<string, () => void>, locals: {} };
          return Object.assign(h, {
            status(n: number) { h.code = n; return h; }, json(b: any) { h.body = b; h.done?.(); return h; }, set() { return h; },
            on(e: string, f: () => void) { h.ev[e] = f; },
          });
        };
        const r1: any = res();
        await new Promise<void>((ok) => { r1.done = ok; g.guard("note/:id")({ params: { id: "9" }, headers: { "x-dibs-actor": "alice" } }, r1, () => assert.fail("must not pass")); });
        assert.equal(r1.code, 423);
        assert.equal(r1.body.owner.id, "bob");
        await l.release();
        const r2: any = res();
        await new Promise<void>((ok) => g.guard("note/:id")({ params: { id: "9" }, headers: { "x-dibs-actor": "alice" } }, r2, () => ok()));
        assert.equal((await g.status("note/9"))!.owner.actor.id, "alice");
        r2.ev.finish();
        await sleep(200);
        assert.equal(await g.status("note/9"), null);
        const r3: any = res();
        await new Promise<void>((ok) => { r3.done = ok; g.guard("note/:id")({ params: { id: "9" }, headers: { "x-dibs-actor-kind": "agent" } }, r3, () => assert.fail("bad kind")); });
        assert.equal(r3.code, 400);
        assert.match(r3.body.hint, /autonomous/);
      },
      async "a server that dies fails closed: new holds and reads throw, and a held lease is lost"() {
        const ep2 = `127.0.0.1:${port + 1}`;
        const p2 = spawn(exe, ["--dev", "--listen", ep2], { stdio: "ignore" });
        try {
          for (let i = 0; i < 50; i++) { try { (await connect(ep2)).close(); break; } catch { await sleep(100); } }
          const a = await connect({ endpoints: [ep2], actor: as("a"), window: 1, connectTimeoutMs: 300 });
          const lease = await a.hold("f/1");
          assert.equal((await a.status("f/1"))!.owner.actor.id, "a");
          p2.kill();
          await sleep(300);
          await assert.rejects(a.hold("f/2"), DibsUnavailable);                           // a new governed write is refused
          await assert.rejects(a.status("f/1"), DibsUnavailable);                         // and so is a read of the lock state
          for (let i = 0; i < 40 && !lease.isLost; i++) await sleep(100);
          assert.ok(lease.isLost, "the lease reports lost once it cannot renew for a whole window");
        } finally { p2.kill(); }
      },
      async "a token is sent first and a wrong one is refused"() {
        const dir = mkdtempSync(path.join(tmpdir(), "dibs-ts-"));
        writeFileSync(path.join(dir, "auth.txt"), "s3cret-s3cret-s3cret alice team/" + String.fromCharCode(10));
        const ep3 = `127.0.0.1:${40000 + Math.floor(Math.random() * 10000)}`;
        const p3 = spawn(exe, ["--dev", "--listen", ep3, "--auth-file", path.join(dir, "auth.txt")], { stdio: "ignore" });
        try {
          const ok = { endpoints: [ep3], actor: as("alice", "code"), token: "s3cret-s3cret-s3cret", connectTimeoutMs: 300 };
          for (let i = 0; i < 50; i++) { try { (await connect(ok)).close(); break; } catch { await sleep(100); } }
          const a = await connect(ok);
          const l = await a.hold("team/1");
          assert.ok(l.token > 0);
          await l.release();
          await assert.rejects(a.hold("other/1"), (e: any) => e instanceof DibsProtocolError && e.code === "forbidden");
          await assert.rejects(connect({ ...ok, token: "not-the-secret-at-all" }), (e: any) => e instanceof DibsProtocolError);
          await assert.rejects(connect({ ...ok, token: undefined }).then((x) => x.status("team/1")), (e: any) => e instanceof DibsProtocolError && e.code === "unauthorized");
          a.close();
        } finally { p3.kill(); }
      },
      async "TLS with a trusted certificate"() {
        const dir = mkdtempSync(path.join(tmpdir(), "dibs-ts-"));
        const crt = path.join(dir, "s.pem"), key = path.join(dir, "s.key");
        try {
          execFileSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=localhost",
            "-addext", "subjectAltName=IP:127.0.0.1,DNS:localhost", "-keyout", key, "-out", crt], { stdio: "ignore" });
        } catch { console.log("     (skipped: openssl not found)"); return; }
        const ep4 = `127.0.0.1:${40000 + Math.floor(Math.random() * 10000)}`;
        const p4 = spawn(exe, ["--dev", "--listen", ep4, "--tls-cert", crt, "--tls-key", key], { stdio: "ignore" });
        try {
          const trusted = { endpoints: [ep4], tls: { ca: readFileSync(crt) }, connectTimeoutMs: 500 };
          for (let i = 0; i < 50; i++) { try { (await connect(trusted)).close(); break; } catch { await sleep(100); } }
          const a = await connect({ ...trusted, actor: as("a") });
          await a.hold("t/tls", async () => {});
          a.close();
          await assert.rejects(connect({ endpoints: [ep4], tls: true, connectTimeoutMs: 500 }).then((x) => x.status("t/x")), DibsUnavailable); // system CAs do not know it
          await assert.rejects(connect({ endpoints: [ep4], connectTimeoutMs: 500 }).then((x) => x.status("t/x")), DibsUnavailable);             // plain client
        } finally { p4.kill(); }
      },
      async "a rate-limited request waits and is sent again"() {
        const ep5 = `127.0.0.1:${40000 + Math.floor(Math.random() * 10000)}`;
        const p5 = spawn(exe, ["--dev", "--listen", ep5, "--max-requests-per-sec", "20", "--request-burst", "5"], { stdio: "ignore" });
        try {
          for (let i = 0; i < 50; i++) { try { (await connect(ep5)).close(); break; } catch { await sleep(100); } }
          const a = await connect({ endpoints: [ep5], connectTimeoutMs: 500 });
          const t0 = Date.now();
          for (let i = 0; i < 40; i++) await a.status("r/1");
          assert.ok(Date.now() - t0 > 1000, "40 requests at 20 a second cannot take less");
          a.close();
        } finally { p5.kill(); }
      },
      async "a full server is told apart from a dead one and not dialed again at once"() {
        const ep6 = `127.0.0.1:${40000 + Math.floor(Math.random() * 10000)}`;
        const p6 = spawn(exe, ["--dev", "--listen", ep6, "--max-connections", "1"], { stdio: "ignore" });
        try {
          let first: Awaited<ReturnType<typeof connect>> | undefined;
          for (let i = 0; i < 50 && !first; i++) { try { const c = await connect({ endpoints: [ep6], connectTimeoutMs: 500 }); await c.status("c/1"); first = c; } catch { await sleep(100); } }
          assert.ok(first, "the server did not come up");
          const b = await connect({ endpoints: [ep6], connectTimeoutMs: 500 });
          await assert.rejects(b.status("c/1"), (e: any) => e instanceof DibsUnavailable && /connection limit/.test(e.message));
          await assert.rejects(b.status("c/1"), (e: any) => e instanceof DibsUnavailable && /not dialing/.test(e.message));
          first.close();
          let ok = false;
          for (let i = 0; i < 60 && !ok; i++) { try { await b.status("c/1"); ok = true; } catch { await sleep(200); } }
          assert.ok(ok, "the place was never freed");
          b.close();
        } finally { p6.kill(); }
      },
      async "unavailable fails closed"() {
        await assert.rejects(connect({ endpoints: ["127.0.0.1:1"], connectTimeoutMs: 300 }), DibsUnavailable);
      },
    };
    let failed = 0;
    for (const [name, fn] of Object.entries(tests)) {
      try { await fn(); console.log("ok   ", name); } catch (e) { failed++; console.log("FAIL ", name, e); }
    }
    console.log(failed ? `${failed} failed` : "all passed");
    process.exitCode = failed ? 1 : 0;
  } finally { proc.kill(); }
}
main();
