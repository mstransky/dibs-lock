// Request for turn: a waiter asks the owner to go first; the owner declines, then accepts; an administrator steps in.
//
// No LLM and no real people: three clients play Ann (the owner), Ben (a waiter) and an administrator. Needs a running
// `dibsd --dev --request-gap-ms 0` (the flag only lets the demo ask twice in a row; the default gap is 30 s).
//
//     dibsd --dev --listen 127.0.0.1:7878 --request-gap-ms 0 &
//     npm install && npm start
import { connect, DibsEvent, Lease } from "@mstransky/dibs-lock";

const endpoint = process.env.DIBS_ENDPOINT ?? "127.0.0.1:7878";
const KEY = "report/42";
const OTHER = "report/43";
const pause = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** A waiter's own token, which is what requestTurn needs: it comes from the queue. */
async function queuedToken(c: Awaited<ReturnType<typeof connect>>, key: string, actor: string): Promise<number> {
  for (let i = 0; i < 50; i++) {
    const w = (await c.queue(key)).find((x) => x.actor === actor);
    if (w) return w.token;
    await pause(100);
  }
  throw new Error(`${actor} never showed up in the queue`);
}

const ann = await connect({ endpoints: [endpoint], actor: { id: "ann", kind: "human" } });
const ben = await connect({ endpoints: [endpoint], actor: { id: "ben", kind: "human" } });
const cy = await connect({ endpoints: [endpoint], actor: { id: "cy", kind: "human" } });
const admin = await connect({ endpoints: [endpoint], actor: { id: "admin", kind: "human" } }); // with an auth file its secret needs +break

// 1. Ann holds the record and watches it, so her screen can show a request the moment it arrives.
const lease = (await ann.hold(KEY, { window: 30 })) as Lease;
const seen: DibsEvent[] = [];
await ann.observe(KEY, { onEvent: (e) => seen.push(e) });
const next = async (kind: string): Promise<DibsEvent> => {
  for (let i = 0; i < 50; i++) {
    const at = seen.findIndex((e) => e.event === kind);
    if (at >= 0) return seen.splice(at, 1)[0];
    await pause(100);
  }
  throw new Error(`timed out waiting for ${kind}`);
};
console.log("ann holds", KEY);

// 2. Ben joins the line. He needs his own token, from the queue, to ask.
let benHasIt = false;
void ben.hold(KEY, { window: 30 }).then(() => { benHasIt = true; });
const benToken = await queuedToken(ann, KEY, "ben");

// 3. Ben asks Ann for a turn. Nothing is taken from her: this is a message with a reason and a time.
await ben.requestTurn(KEY, benToken, { reason: "release at five", needMs: 600_000 });
console.log(`ann's screen: ben asks for a turn (${JSON.stringify((await next("turn_requested")).request.reason)})`);

// 4. Ann is busy and says so. She keeps her lease and Ben keeps his place.
await ann.declineTurn(KEY, lease.token, benToken, "after lunch");
console.log(`ben hears: declined (${JSON.stringify((await next("turn_declined")).note)}); still queued, ann still owns it`);
if (benHasIt) throw new Error("ben must not own the key yet");

// 5. Later Ben asks again and Ann agrees. Accepting is the existing delegate: she is suspended, not expired.
await ben.requestTurn(KEY, benToken, { reason: "release at five, really", needMs: 600_000 });
await next("turn_requested");
await lease.delegate(benToken);
for (let i = 0; i < 50 && !benHasIt; i++) await pause(100);
if (!benHasIt) throw new Error("ben should own the key now");
console.log("ann delegated; ben works and the key comes back to ann when he releases");

// 6. An administrator (needs +break) sees open requests anywhere and can end any hold, naming who goes next.
//    A separate key: Ann holds it, Ben and Cy queue, Cy asks, and the administrator puts Cy first.
await ann.hold(OTHER, { window: 30 });
void ben.hold(OTHER, { window: 30 }).catch(() => undefined);
await queuedToken(ann, OTHER, "ben");
void cy.hold(OTHER, { window: 30 }).catch(() => undefined);
const cyToken = await queuedToken(ann, OTHER, "cy");
await cy.requestTurn(OTHER, cyToken, { reason: "on call tonight" });
for (const r of await admin.requests("report/")) {
  console.log(`admin sees: ${r.waiter} asks ${r.owner} for ${r.key}: ${JSON.stringify(r.request.reason)}`);
}
await admin.break(OTHER, cyToken); // the audit log names the administrator; the grant says why: admin
console.log("admin broke the hold and named cy next; ann's old token no longer works");

for (const c of [ann, ben, cy, admin]) await c.close();
