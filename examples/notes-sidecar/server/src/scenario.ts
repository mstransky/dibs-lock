// A scripted run against the advanced server (npm run start:advanced) with dibsd on 127.0.0.1:7878:
// a person is editing a note while two agents and a job all want to write it.
//
//   bob (human)         holds the note in an edit session
//   summarizer (agent)  writes, normal urgency, first in line
//   linter (agent)      writes, normal urgency, second
//   nightly (job)       writes, X-Urgency: high, arrives last but goes ahead
//   carol (human)       only watches (read presence) through the live stream
//   bob promotes "linter" while everyone waits, then lets go
//
// Uses only node's http module, so it runs on any Node.
import * as http from "http";

const HOST = "127.0.0.1", PORT = 3000;
const t0 = Date.now();
const log = (who: string, msg: string) => console.log(`${String(Date.now() - t0).padStart(5)} ms  ${who.padEnd(11)} ${msg}`);
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

function call(method: string, path: string, who: string, kind: string, body?: unknown, extra: Record<string, string> = {}): Promise<{ status: number; body: any }> {
  return new Promise((ok, fail) => {
    const data = body === undefined ? undefined : JSON.stringify(body);
    const req = http.request({
      host: HOST, port: PORT, method, path,
      headers: { "x-user": who, "x-user-kind": kind, "content-type": "application/json", ...(data ? { "content-length": Buffer.byteLength(data) } : {}), ...extra },
    }, (res) => {
      let s = "";
      res.on("data", (d) => (s += d));
      res.on("end", () => { let b: any = s; try { b = JSON.parse(s); } catch { /* not json */ } ok({ status: res.statusCode ?? 0, body: b }); });
    });
    req.on("error", fail);
    if (data) req.write(data);
    req.end();
  });
}

/** Opens the live stream as `who` and logs what the page would receive. Returns a function that closes it. */
function watch(who: string, path: string): Promise<() => void> {
  return new Promise((ok, fail) => {
    const req = http.get({ host: HOST, port: PORT, path, headers: { "x-user": who, "x-user-kind": "human" } }, (res) => {
      let buf = "";
      res.setEncoding("utf8");
      res.on("data", (d: string) => {
        buf += d;
        let i: number;
        while ((i = buf.indexOf("\n\n")) >= 0) {
          const block = buf.slice(0, i); buf = buf.slice(i + 2);
          const name = /^event: (.*)$/m.exec(block)?.[1] ?? "";
          const data = JSON.parse(/^data: (.*)$/m.exec(block)?.[1] ?? "null");
          if (name === "queue") log(`${who} sees`, `queue: ${data.queue.map((w: any) => `${w.actor}(${w.why})`).join(" > ") || "empty"}`);
          else if (name === "changed") log(`${who} sees`, `note changed: version ${data.version} (fields ${data.fields})`);
          else if (name === "presence") log(`${who} sees`, `${data.event} ${data.actor?.id ?? ""}`);
          else if (name === "hello") ok(() => req.destroy());
        }
      });
    });
    req.on("error", (e) => { if ((e as any).code !== "ECONNRESET") fail(e); });
  });
}

async function main() {
  const note = "/api/notes/demo";
  const stop = await watch("carol", `${note}/events`);
  log("carol", "is looking at the note (read presence, never blocks anyone)");

  log("bob", `starts editing: ${JSON.stringify((await call("POST", `${note}/claim`, "bob", "human")).body)}`);
  const done: string[] = [];
  const write = (who: string, kind: string, text: string, extra: Record<string, string> = {}) =>
    call("PUT", note, who, kind, { text }, { "if-match": "0", ...extra }).then((r) => {
      log(who, `write answered ${r.status} ${r.body.error ? `(${r.body.error})` : `version ${r.body.version}`}`);
      done.push(who);
    });

  const w1 = write("summarizer", "autonomous", "summary");   await sleep(300);
  const w2 = write("linter", "autonomous", "lint fixes");     await sleep(300);
  const w3 = write("nightly", "code", "nightly rewrite", { "x-urgency": "high" }); await sleep(500);

  const q = (await call("GET", `${note}/queue`, "bob", "human")).body.queue;
  log("bob", `asks who is next: ${q.map((w: any) => `${w.actor} [${w.why}]`).join(" > ")}`);

  log("bob", "promotes linter");
  await call("POST", `${note}/promote`, "bob", "human", { actor: "linter" });
  await sleep(300);
  const q2 = (await call("GET", `${note}/queue`, "bob", "human")).body.queue;
  log("bob", `now: ${q2.map((w: any) => `${w.actor} [${w.why}]`).join(" > ")}`);

  log("bob", "stops editing");
  await call("POST", `${note}/release`, "bob", "human");
  await Promise.all([w1, w2, w3]);
  await sleep(300);

  log("result", `writes completed in this order: ${done.join(", ")}`);
  const final = await call("GET", note, "bob", "human");
  log("result", `the note is at version ${final.body.version}: "${final.body.text}" (the others were refused by the version check, as they should be)`);
  stop();
}
main().catch((e) => { console.error(e); process.exit(1); });
