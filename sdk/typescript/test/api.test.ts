/** The exposed HTTP API over real HTTP against a real dibsd: `npm test` (needs target/debug/dibsd). */
import * as assert from "assert";
import * as http from "http";
import { AddressInfo } from "net";
import { dibsApi } from "../src/api";
import { DibsTestServer } from "../src/testing";

const alice = { id: "alice", kind: "human" as const };
const until = async (f: () => boolean, what: string, ms = 8000) => {
  const t0 = Date.now();
  while (!f()) { if (Date.now() - t0 > ms) throw new Error("timed out: " + what); await new Promise((r) => setTimeout(r, 25)); }
};

async function serve(api: ReturnType<typeof dibsApi>) {
  const server = http.createServer((req, res) => api(req, res, () => { res.end("mine"); }));
  await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
  const port = (server.address() as AddressInfo).port;
  const call = (method: string, path: string, actor = "alice", body?: unknown, kind?: string) =>
    new Promise<{ status: number; body: any; headers: http.IncomingHttpHeaders; text: string }>((resolve, reject) => {
      const headers: Record<string, string> = { "x-dibs-actor": actor };
      if (kind) headers["x-dibs-actor-kind"] = kind;
      const data = body === undefined ? undefined : JSON.stringify(body);
      if (data) headers["content-type"] = "application/json";
      const req = http.request({ port, host: "127.0.0.1", path, method, headers }, (res) => {
        let text = "";
        res.setEncoding("utf8");
        res.on("data", (c) => (text += c));
        res.on("end", () => resolve({ status: res.statusCode!, body: text.startsWith("{") ? JSON.parse(text) : undefined, headers: res.headers, text }));
      });
      req.on("error", reject);
      req.end(data);
    });
  return { call, port, close: () => { (server as any).closeAllConnections?.(); server.close(); } };
}

const tests: Record<string, () => Promise<void>> = {
  async "ping and status in read mode; writes refused; other routes untouched"() {
    const dibsd = await DibsTestServer.start();
    const dibs = await dibsd.connect(alice);
    const web = await serve(dibsApi(dibs, { expose: "read" }));
    const bob = await dibsd.connect({ id: "bob", kind: "human" });
    try {
      assert.ok((await web.call("GET", "/dibs/ping")).body.now !== undefined);
      const lease = await bob.hold("api/1");
      assert.ok(JSON.stringify((await web.call("GET", "/dibs/status?key=api%2F1")).body).includes("bob"));
      await lease.release();
      assert.equal((await web.call("GET", "/dibs/status?key=api%2F1")).body.record, null);
      assert.equal((await web.call("POST", "/dibs/hold", "alice", { key: "api/2" })).status, 403);
      assert.equal((await web.call("GET", "/dibs/status")).status, 400);
      assert.equal((await web.call("GET", "/other")).text, "mine");
      assert.equal((await web.call("GET", "/dibs/ping", "alice", undefined, "wizard")).status, 400);
    } finally { web.close(); await bob.close(); await dibs.close(); await dibsd.stop(); }
  },

  async "hold, heartbeat, release and a busy record over http"() {
    const dibsd = await DibsTestServer.start();
    const dibs = await dibsd.connect(alice);
    const web = await serve(dibsApi(dibs, { expose: "all" }));
    const watcher = await dibsd.connect({ id: "watcher", kind: "human" });
    try {
      const h = await web.call("POST", "/dibs/hold", "alice", { key: "api/3" });
      assert.equal(h.status, 200);
      const id = h.body.lease;
      assert.ok(JSON.stringify(await watcher.status("api/3")).includes("alice"));
      assert.equal((await web.call("POST", `/dibs/leases/${id}/heartbeat`, "mallory", {})).status, 403);
      assert.equal((await web.call("POST", `/dibs/leases/${id}/heartbeat`, "alice", {})).body.ok, true);
      const busy = await web.call("POST", "/dibs/hold", "carol", { key: "api/3" });
      assert.equal(busy.status, 423);
      assert.equal(busy.body.owner.id, "alice");
      assert.ok(busy.headers["retry-after"]);
      assert.equal((await web.call("DELETE", `/dibs/leases/${id}`)).status, 200);
      assert.equal(await watcher.status("api/3"), null);
      assert.equal((await web.call("POST", `/dibs/leases/${id}/heartbeat`, "alice", {})).status, 404);
    } finally { web.close(); await watcher.close(); await dibs.close(); await dibsd.stop(); }
  },

  async "a reservation over http: reserve, see it, extend and release from another request"() {
    const dibsd = await DibsTestServer.start();
    const dibs = await dibsd.connect(alice);
    const web = await serve(dibsApi(dibs, { expose: "all" }));
    try {
      const id = (await web.call("POST", "/dibs/hold", "alice", { key: "api/res" })).body.lease;
      assert.equal((await web.call("POST", `/dibs/leases/${id}/reserve`, "alice", { duration_ms: 0 })).status, 400);
      const r = await web.call("POST", `/dibs/leases/${id}/reserve`, "alice", { duration_ms: 3_600_000 });
      assert.equal(r.status, 200);
      assert.equal((await web.call("POST", `/dibs/leases/${id}/heartbeat`, "alice", {})).status, 404); // the lease is gone, the reservation is not
      const seen = (await web.call("GET", "/dibs/reservation?key=api%2Fres", "bob")).body.reservation;
      assert.equal(seen.token, r.body.token);
      assert.ok(seen.remaining_ms > 0);
      assert.equal((await web.call("POST", "/dibs/reservations/extend", "mallory", { key: "api/res", token: r.body.token, duration_ms: 1000 })).status, 403);
      assert.equal((await web.call("POST", "/dibs/reservations/extend", "alice", { key: "api/res", token: r.body.token, duration_ms: 7_200_000 })).status, 200);
      assert.equal((await web.call("POST", "/dibs/reservations/release", "alice", { key: "api/res", token: r.body.token, version: "9" })).status, 200);
      assert.equal((await web.call("GET", "/dibs/reservation?key=api%2Fres", "bob")).body.reservation, null);
      assert.equal((await web.call("POST", "/dibs/reservations/release", "alice", { key: "api/res", token: r.body.token })).status, 404);
    } finally { web.close(); await dibs.close(); await dibsd.stop(); }
  },

  async "a waiter asks for a turn over http and the owner's lease declines it"() {
    const dibsd = await DibsTestServer.start();
    const dibs = await dibsd.connect(alice);
    const bob = await dibsd.connect({ id: "bob", kind: "human" });
    const web = await serve(dibsApi(dibs, { expose: "all" }));
    const read = await serve(dibsApi(dibs, { expose: "read" }));
    try {
      const id = (await web.call("POST", "/dibs/hold", "alice", { key: "api/rt" })).body.lease;
      const waiting = bob.hold("api/rt", { queue: true }); waiting.catch(() => undefined);
      let q: any[] = [];
      for (let i = 0; i < 200 && q.length < 1; i++) { q = await dibs.queue("api/rt"); if (!q.length) await new Promise((r) => setTimeout(r, 25)); }
      const token = q[0].token;
      assert.equal((await read.call("POST", "/dibs/request-turn", "bob", { key: "api/rt", token })).status, 403);
      assert.equal((await web.call("GET", "/dibs/request-turn")).status, 405);
      assert.equal((await web.call("POST", "/dibs/request-turn", "bob", { key: "api/rt" })).status, 400);
      assert.equal((await web.call("POST", "/dibs/request-turn", "bob", { key: "api/rt", token, reason: "release deadline", need_ms: 600_000 })).status, 200);
      const open = await dibs.requests("api/");
      assert.equal(open.length, 1);
      assert.equal(open[0].request.reason, "release deadline");
      assert.equal((await web.call("POST", `/dibs/leases/${id}/decline`, "mallory", { to: token })).status, 403);
      assert.equal((await web.call("POST", `/dibs/leases/${id}/decline`, "alice", { to: 999_999 })).status, 409);
      assert.equal((await web.call("POST", `/dibs/leases/${id}/decline`, "alice", { to: token, note: "after lunch" })).status, 200);
      assert.equal((await dibs.requests("api/")).length, 0);
      assert.equal((await web.call("DELETE", `/dibs/leases/${id}`)).status, 200);
      await (await waiting).release();
    } finally { web.close(); read.close(); await bob.close(); await dibs.close(); await dibsd.stop(); }
  },

  async "a lease nobody heartbeats is released"() {
    const dibsd = await DibsTestServer.start();
    const dibs = await dibsd.connect(alice);
    const web = await serve(dibsApi(dibs, { expose: "all", leaseTtl: 0.4 }));
    const watcher = await dibsd.connect({ id: "watcher", kind: "human" });
    try {
      assert.equal((await web.call("POST", "/dibs/hold", "alice", { key: "api/5" })).status, 200);
      let free = false;
      await until(() => { void watcher.status("api/5").then((r) => { free = r === null; }, () => {}); return free; }, "released");
    } finally { web.close(); await watcher.close(); await dibs.close(); await dibsd.stop(); }
  },

  async "poll reports what changed"() {
    const dibsd = await DibsTestServer.start();
    const dibs = await dibsd.connect(alice);
    const web = await serve(dibsApi(dibs, { expose: "read" }));
    const bob = await dibsd.connect({ id: "bob", kind: "human" });
    try {
      const lease = await bob.hold("api/6");
      const r = await web.call("POST", "/dibs/poll", "alice", { keys: ["api/6"], last: {} });
      assert.ok("api/6" in r.body.changed);
      await lease.release();
    } finally { web.close(); await bob.close(); await dibs.close(); await dibsd.stop(); }
  },

  async "observe streams hello first, then owner, queue, presence and changed"() {
    const dibsd = await DibsTestServer.start();
    const dibs = await dibsd.connect(alice);
    const web = await serve(dibsApi(dibs, { expose: "read" }));
    const bob = await dibsd.connect({ id: "bob", kind: "human" });
    const carol = await dibsd.connect({ id: "carol", kind: "human" });
    const dave = await dibsd.connect({ id: "dave", kind: "human" });
    let text = "";
    const req = http.get({ port: web.port, host: "127.0.0.1", path: "/dibs/observe?key=api%2F8", headers: { "x-dibs-actor": "alice" } }, (res) => {
      assert.equal(res.headers["content-type"], "text/event-stream");
      res.setEncoding("utf8");
      res.on("data", (c) => (text += c));
    });
    req.on("error", () => {});
    try {
      await until(() => text.includes("event: hello"), "hello");
      assert.ok(text.startsWith("event: hello"), text);
      const lease = await bob.hold("api/8");
      await until(() => text.includes("event: owner"), "owner");
      assert.ok(text.includes('"owner":"bob"'), text);
      const waiting = carol.hold("api/8");
      await until(() => text.includes("event: queue"), "queue");
      const ob = await dave.observe("api/8", { onEvent: () => {} });
      await until(() => text.includes("event: presence"), "presence");
      await ob.close();
      lease.report("v2", ["title"]);
      await lease.release();
      await until(() => text.includes("event: changed"), "changed");
      await (await waiting).release();
    } finally { req.destroy(); web.close(); for (const c of [bob, carol, dave, dibs]) await c.close(); await dibsd.stop(); }
  },
};

(async () => {
  let failed = 0;
  for (const [name, fn] of Object.entries(tests)) {
    try { await fn(); console.log("ok   ", name); } catch (e) { failed++; console.log("FAIL ", name, e); }
  }
  console.log(failed === 0 ? "all passed" : `${failed} failed`);
  process.exit(failed === 0 ? 0 : 1);
})();
