/** The code shown in docs/sdks.md, run for real: `npm test` (needs target/debug/dibsd). scripts/check-snippets.py keeps the page and this file equal. */
import * as assert from "assert";
import { DibsTestServer } from "../src/testing";
import { DibsConflict, retryConflicts } from "../src";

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

    // The other snippets in README.md: a second actor waits behind alice on note/1.
    const bob = await server.connect({ id: "bob", kind: "human" });
    const first = await dibs.hold("note/1");
    const waiting = bob.hold("note/1", { queue: true });
    for (let i = 0; i < 100 && (await dibs.queue("note/1")).length === 0; i++) await new Promise((r) => setTimeout(r, 20));
    const token = (await dibs.queue("note/1"))[0].token;

    // docs:queue-ts
    await dibs.queue("note/1");            // [{ token, actor, urgency, effective, why: "urgent" | "aged" | "cut_in" | "fifo" }, ...] in promotion order
    await dibs.reprioritize("note/1", token, "high");   // anyone may; only queued claims
    // docs:end
    assert.equal((await dibs.queue("note/1"))[0].urgency, "high");

    // docs:policy-ts
    await dibs.setPolicy("title/", { ageToHighMs: 60_000, cutinCapMs: 5_000 });   // longest matching prefix wins
    await dibs.setPolicy("title/", null);                                          // remove it
    // docs:end

    let seen = 0;
    const show = (_key: string, _rec: unknown) => void seen++;
    const setInterval = (f: () => Promise<void>, _ms: number) => void f();   // run the loop body once
    // docs:poll-ts
    let last = {};
    async function check() {
      const r = await dibs.poll(["note/1", "note/2"], last);
      last = r.state;
      for (const [key, rec] of Object.entries(r.changed)) show(key, rec);   // rec is null when it went idle
    }
    setInterval(check, 2000);
    // docs:end
    await new Promise((r) => setTimeout(r, 200));
    assert.equal(seen, 1, "note/1 is held, so one record changed");

    const events: string[] = [];
    const console2 = { log: (...a: unknown[]) => void events.push(String(a[0])) };
    const reloadFromDatabase = () => events.push("gap");
    {
      const console = console2;
      // docs:observe-ts
      const ob = await dibs.observe(`note/${id}`, {
        fields: ["title"],                       // optional: only changes that touch these fields
        onEvent: (e) => console.log(e.event, e.change),   // changed, granted, ended, queue_changed, viewer_joined, viewer_left
        onGap: () => reloadFromDatabase(),       // changes were missed and cannot be replayed
      });
      await ob.close();                          // leaves
      // docs:end
    }

    await first.release();
    (await waiting).release();
    // docs:status-ts
    await dibs.status("order/42");    // { owner: { actor: { id, kind }, ... }, queue: [...] } or null
    // docs:end

    const alice = dibs;
    {
      // delegate and retry: alice holds note/2, bob waits, carol (the `dibs` below) retries a hold behind him
      const key = "note/2";
      const carol = await server.connect({ id: "carol", kind: "human" });
      const lease = await alice.hold(key);
      const bobWaits = bob.hold(key, { queue: true });
      let token = 0;
      for (let i = 0; i < 100 && !token; i++) token = (await carol.queue(key))[0]?.token ?? (await new Promise((r) => setTimeout(r, 20)), 0);
      const load = async (_id: number) => ({ version: 7 });
      const saveIfVersion = async (_v: number) => true;
      void (async () => {
        const b = await bobWaits;
        await new Promise((r) => setTimeout(r, 100));
        await b.release();
        await new Promise((r) => setTimeout(r, 100));
        await lease.release();
      })();
      const dibs = carol;
      // docs:delegate-ts
      await lease.delegate(token);     // hand the key to that waiter (token from queue()); it comes back to you when it releases

      await retryConflicts(async () => {                    // full-jitter backoff, 5 tries by default
        await dibs.hold(key, async () => {
          const note = await load(id);                      // read afresh on every try
          if (!(await saveIfVersion(note.version))) throw new DibsConflict("stale");   // your version check failed
        });
      });
      // docs:end
    }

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
