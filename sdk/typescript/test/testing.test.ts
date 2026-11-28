/** The test server helper: `npm test` (needs target/debug/dibsd). */
import * as assert from "assert";
import { DibsUnavailable } from "../src";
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
