/** The code shown in docs/sdks.md, run for real: `npm test` (needs target/debug/dibsd). scripts/check-snippets.py keeps the page and this file equal. */
import * as assert from "assert";
import { DibsTestServer } from "../src/testing";

(async () => {
  const server = await DibsTestServer.start();
  try {
    const dibs = await server.connect({ id: "alice", kind: "human" });
    const id = 42;
    const order = { total: 10 };
    const expectedVersion = 1;
    const save = async (_o: unknown, v: number) => v + 1;
    let reported = "";

    // docs:guard-ts
    await dibs.hold(`order/${id}`, async (lease) => {
      const version = await save(order, expectedVersion);
      lease.report(version);
    });
    // docs:end

    reported = "done";
    assert.equal(reported, "done");
    assert.equal(await dibs.status("order/42"), null, "the hold is released after the block");
    console.log("ok    docs snippets");
  } catch (e) {
    console.log("FAIL  docs snippets", e);
    process.exitCode = 1;
  } finally {
    await server.stop();
  }
})();
