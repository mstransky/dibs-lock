/** The test server helper: `npm test` (needs target/debug/dibsd). */
import * as assert from "assert";
import { DibsBusy, DibsProtocolError, DibsUnavailable } from "../src";
import { DibsTestServer } from "../src/testing";

const tests: Record<string, () => Promise<void>> = {
  async "it starts on a free port and serves a client"() {
    const server = await DibsTestServer.start();
    try {
      const a = await server.connect({ id: "alice", kind: "human" });
      const lease = await a.hold("ts/1");
      assert.ok(lease.token > 0);
      await lease.release();
      assert.equal(await (await server.connect({ id: "bob", kind: "human" })).status("ts/1"), null);
    } finally { await server.stop(); }
  },
  async "extra flags are passed and a restart forgets state"() {
    const server = await DibsTestServer.start({ args: ["--max-connections", "50"] });
    try {
      const a = await server.connect({ id: "alice", kind: "human" });
      await a.hold("ts/2");
      await server.stop();
      await assert.rejects(server.connect({ id: "alice", kind: "human" }, { connectTimeoutMs: 500 }), (e: any) => e instanceof DibsUnavailable);
      await server.restart();
      assert.equal(await (await server.connect({ id: "alice", kind: "human" })).status("ts/2"), null);
    } finally { await server.stop(); }
  },
  async "advanceClock ends a lease without waiting"() {
    const server = await DibsTestServer.start({ args: ["--manual-clock"] });
    try {
      const a = await server.connect({ id: "alice", kind: "human" });
      await a.hold("clock/1");
      const b = await server.connect({ id: "bob", kind: "human" });
      assert.equal((await b.status("clock/1"))?.owner?.actor?.id, "alice");
      assert.equal(await server.advanceClock(600_000), 600_000);
      assert.equal(await b.status("clock/1"), null);
    } finally { await server.stop(); }
  },
  async "ping reports the server clock"() {
    const server = await DibsTestServer.start({ args: ["--manual-clock"] });
    try {
      const a = await server.connect({ id: "alice", kind: "human" });
      assert.equal((await a.ping()).now, 0);
      await server.advanceClock(5000);
      assert.equal((await a.ping()).now, 5000);
    } finally { await server.stop(); }
  },
  async "a reservation outlives its heartbeat, queues others and ends at its time"() {
    const server = await DibsTestServer.start({ args: ["--manual-clock"] });
    try {
      const ed = await server.connect({ id: "ed", kind: "human" });
      const bo = await server.connect({ id: "bo", kind: "human" });
      const lease = await ed.hold("res/1", { window: 10 });
      const res = await lease.reserve(3_600_000);
      assert.equal(res.token, lease.token);
      await lease.release(); // a no-op now
      await server.advanceClock(3_000_000); // far beyond the 10 s window
      const got = await bo.reservation("res/1");
      assert.ok(got && got.remainingMs! > 500_000);
      await assert.rejects(bo.hold("res/1", { queue: false }), (e: any) => e instanceof DibsBusy);
      const again = await ed.extend("res/1", res.token, 60_000);
      assert.ok(again.expiresAt >= res.expiresAt);
      await server.advanceClock(700_000);
      assert.equal(await bo.reservation("res/1"), null);
      await bo.hold("res/1", { queue: false }).then((l) => l.release());
    } finally { await server.stop(); }
  },
  async "extend needs a reservation, release and break work from a stored token"() {
    const server = await DibsTestServer.start({ args: ["--manual-clock"] });
    try {
      const ed = await server.connect({ id: "ed", kind: "human" });
      const lease = await ed.hold("res/2");
      await assert.rejects(ed.extend("res/2", lease.token, 1000), (e: any) => e instanceof DibsProtocolError && e.code === "not_reserved");
      await assert.rejects(lease.reserve(0), RangeError);
      const res = await lease.reserve(60_000);
      await ed.release(res.key, res.token, { version: 7 });
      assert.equal(await ed.status("res/2"), null);
      const l2 = await ed.hold("res/3");
      await l2.reserve(60_000);
      await ed.break("res/3");
      assert.equal(await ed.status("res/3"), null);
    } finally { await server.stop(); }
  },
  async "a waiter asks, the owner declines or accepts, an administrator breaks and names who goes next"() {
    const server = await DibsTestServer.start({ args: ["--manual-clock", "--request-gap-ms", "0"] });
    try {
      const ed = await server.connect({ id: "ed", kind: "human" });
      const bo = await server.connect({ id: "bo", kind: "human" });
      const cy = await server.connect({ id: "cy", kind: "human" });
      const lease = await ed.hold("req/1");
      const boLease = bo.hold("req/1");
      const cyLease = cy.hold("req/1");
      boLease.catch(() => {}); cyLease.catch(() => {});
      let q: any[] = [];
      for (let i = 0; i < 50 && q.length < 2; i++) { q = (await ed.status("req/1"))?.queue ?? []; await new Promise((r) => setTimeout(r, 20)); }
      const tok = (id: string) => q.find((x) => x.actor.id === id).token;
      await bo.requestTurn("req/1", tok("bo"), { reason: "release deadline", needMs: 600_000 });
      const open = await ed.requests("req/");
      assert.equal(open.length, 1);
      assert.deepEqual([open[0].waiter, open[0].owner, open[0].request.reason, open[0].request.needMs], ["bo", "ed", "release deadline", 600_000]);
      await assert.rejects(ed.requestTurn("req/1", lease.token), (e: any) => e instanceof DibsProtocolError && e.code === "not_queued");
      await ed.declineTurn("req/1", lease.token, tok("bo"), "after lunch");
      assert.equal((await ed.requests()).length, 0);
      await cy.requestTurn("req/1", tok("cy"), { reason: "on call" });
      await ed.break("req/1", tok("cy"));
      assert.equal((await ed.status("req/1"))?.owner?.actor?.id, "cy");
      await assert.rejects(ed.break("req/1", 999999), (e: any) => e instanceof DibsProtocolError && e.code === "not_queued");
      await lease.release(); await (await cyLease).release(); await (await boLease).release();
    } finally { await server.stop(); }
  },
  async "advanceClock needs the flag"() {
    const server = await DibsTestServer.start();
    try { await assert.rejects(server.advanceClock(1000), /manual-clock/); } finally { await server.stop(); }
  },
  async "a bad flag is reported, not waited out"() {
    await assert.rejects(DibsTestServer.start({ args: ["--no-such-flag"] }), /exited with code/);
  },
  async "a missing binary says how to fix it"() {
    await assert.rejects(DibsTestServer.start({ exe: "no-such-dibsd-binary" }), /cannot run no-such-dibsd-binary/);
  },
};

(async () => {
  let failed = 0;
  for (const [name, fn] of Object.entries(tests)) {
    try { await fn(); console.log("ok   ", name); } catch (e) { failed++; console.log("FAIL ", name, e); }
  }
  console.log(failed ? `${failed} failed` : "all passed");
  process.exitCode = failed ? 1 : 0;
})();
