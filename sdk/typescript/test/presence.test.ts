/** The live view: `npm test` (needs target/debug/dibsd). */
import * as assert from "assert";
import * as http from "http";
import { AddressInfo } from "net";
import { serveLive, watchLive, LiveState } from "../src/presence";
import { DibsTestServer } from "../src/testing";

const alice = { id: "alice", kind: "human" as const };
const bob = { id: "bob", kind: "human" as const };
const until = async (f: () => boolean, what: string, ms = 5000) => {
  const t0 = Date.now();
  while (!f()) { if (Date.now() - t0 > ms) throw new Error("timed out: " + what); await new Promise((r) => setTimeout(r, 20)); }
};

/** The page's side: GET the stream, keep the events it has seen. */
function open(port: number) {
  const seen: { name: string; data: any }[] = [];
  const req = http.get({ port, host: "127.0.0.1", path: "/events" }, (res) => {
    let buf = "";
    res.setEncoding("utf8");
    res.on("data", (c) => {
      buf += c;
      let i;
      while ((i = buf.indexOf("\n\n")) >= 0) {
        const block = buf.slice(0, i); buf = buf.slice(i + 2);
        const name = /^event: (.*)$/m.exec(block)?.[1], data = /^data: (.*)$/m.exec(block)?.[1];
        if (name && data) seen.push({ name, data: JSON.parse(data) });
      }
    });
  });
  req.on("error", () => {});
  return { seen, close: () => req.destroy() };
}

class FakeES {
  static last: FakeES;
  listeners: Record<string, (e: any) => void> = {};
  closed = false;
  onopen: () => void = () => {};
  onerror: () => void = () => {};
  constructor(public url: string) { FakeES.last = this; }
  addEventListener(n: string, f: (e: any) => void) { this.listeners[n] = f; }
  fire(n: string, d?: unknown) { this.listeners[n]({ data: JSON.stringify(d ?? {}) }); }
  close() { this.closed = true; }
}

const tests: Record<string, () => Promise<void>> = {
  async "a page gets hello, then who joined, who owns it and what changed"() {
    const dibsd = await DibsTestServer.start();
    const dibs = await dibsd.connect(alice);
    const server = http.createServer((req, res) => { void serveLive(dibs, "live/1", req, res, { actor: alice }); });
    await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
    const port = (server.address() as AddressInfo).port;
    const page = open(port);
    try {
      await until(() => page.seen.some((e) => e.name === "hello"), "hello");
      const b = await dibsd.connect(bob);
      const lease = await b.hold("live/1");
      await until(() => page.seen.some((e) => e.name === "owner" && e.data.owner === "bob"), "owner granted");
      lease.report(7, ["text"]);
      await lease.release();
      await until(() => page.seen.some((e) => e.name === "changed" && e.data.version === "7"), "changed");
      await until(() => page.seen.some((e) => e.name === "owner" && e.data.owner === null), "owner ended");
    } finally {
      page.close(); server.close(); await dibs.close(); await dibsd.stop();
    }
  },
  async "closing the page leaves: the viewer is gone from status"() {
    const dibsd = await DibsTestServer.start();
    const dibs = await dibsd.connect(alice);
    const server = http.createServer((req, res) => { void serveLive(dibs, "live/2", req, res, { actor: alice }); });
    await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
    const page = open((server.address() as AddressInfo).port);
    try {
      await until(() => page.seen.some((e) => e.name === "hello"), "hello");
      const b = await dibsd.connect(bob);
      const viewers = async () => ((await b.status("live/2")) as any)?.viewers?.length ?? 0;
      assert.equal(await viewers(), 1);
      page.close();
      const t0 = Date.now();
      while ((await viewers()) !== 0) { if (Date.now() - t0 > 5000) throw new Error("viewer still there"); await new Promise((r) => setTimeout(r, 50)); }
    } finally { page.close(); server.close(); await dibs.close(); await dibsd.stop(); }
  },
  async "Dibs away: the stream just ends so the page can poll"() {
    const dibsd = await DibsTestServer.start();
    const dibs = await dibsd.connect(alice);
    await dibsd.stop();
    const server = http.createServer((req, res) => { void serveLive(dibs, "live/3", req, res, { actor: alice }); });
    await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
    try {
      const ended = await new Promise<boolean>((resolve) => {
        http.get({ port: (server.address() as AddressInfo).port, host: "127.0.0.1", path: "/events" }, (res) => {
          res.resume(); res.on("end", () => resolve(true));
        });
        setTimeout(() => resolve(false), 15000);
      });
      assert.ok(ended, "the response did not end");
    } finally { server.close(); await dibs.close(); }
  },
  async "watchLive folds events into one state and asks for a re-read"() {
    const states: LiveState[] = [];
    let reloads = 0;
    const stop = watchLive("/api/x/events", { EventSource: FakeES as any, onState: (s) => states.push(s), onReload: () => reloads++ });
    const es = FakeES.last;
    assert.equal(es.url, "/api/x/events");
    es.onopen();
    es.fire("hello", { queue: [], record: { owner: { actor: { id: "bob" } }, viewers: [{ actor: { id: "alice" } }] } });
    es.fire("presence", { event: "viewer_joined", actor: { id: "carol" } });
    es.fire("presence", { event: "viewer_left", actor: { id: "alice" } });
    es.fire("owner", { owner: null });
    es.fire("changed", { version: "4" });
    es.fire("reload");
    const last = states[states.length - 1];
    assert.deepEqual(last.viewers, ["carol"]);
    assert.equal(last.owner, null);
    assert.equal(last.version, 4);
    assert.equal(last.connected, true);
    assert.equal(reloads, 2);
    es.onerror();
    assert.equal(states[states.length - 1].connected, false);
    stop();
    assert.ok(es.closed);
  },
  async "no EventSource says so"() {
    assert.throws(() => watchLive("/x", { EventSource: undefined }), /no EventSource/);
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
