// Drives the advanced React screen in a real browser against a real dibsd and one of the three backends.
//
//   cd e2e && npm install
//   BACKEND=ts|python|java node run.mjs        # CHROME=<path to chrome/chromium> if it is not found
//   RECORD=out node run.mjs                     # also writes out/<backend>/*.png (one per check) and run.mp4 (needs ffmpeg)
//
// Needs: target/debug/dibsd (or $DIBSD), `npm run build` in ../server (ts), python on the path (python), a JDK (java).
// What it checks, as the page "alice" with two agents and a job calling the API over HTTP:
//   the live panel shows who is looking and who is editing; waiting agents appear in promotion order with their reason;
//   "Go first" moves one up for every page; the person's save is the write that wins; the others are refused as stale.
import { spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import puppeteer from "puppeteer-core";

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "../../..");
const web = path.resolve(here, "../web");
const backend = process.env.BACKEND ?? "ts";
const exe = process.env.DIBSD ?? path.join(root, "target", "debug", os.platform() === "win32" ? "dibsd.exe" : "dibsd");
const procs = [];
let failed = 0;
let shot = async () => {};                       // replaced by a screenshot-taker when RECORD is set

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const log = (m) => console.log(m);

function start(cmd, args, opts = {}) {
  const p = spawn(cmd, args, { stdio: ["ignore", "pipe", "pipe"], ...opts });
  p.output = "";
  p.stdout.on("data", (d) => (p.output += d));
  p.stderr.on("data", (d) => (p.output += d));
  procs.push(p);
  return p;
}

function waitPort(port, what, timeout = 60_000) {
  const until = Date.now() + timeout;
  return new Promise((resolve, reject) => {
    const probe = () => {
      const s = net.connect(port, "127.0.0.1");
      s.on("connect", () => { s.destroy(); resolve(); });
      s.on("error", () => {
        s.destroy();
        if (Date.now() > until) reject(new Error(`${what} did not listen on ${port}`));
        else setTimeout(probe, 150);
      });
    };
    probe();
  });
}

function api(method, urlPath, who, kind, body, headers = {}) {
  return new Promise((resolve, reject) => {
    const data = body === undefined ? null : JSON.stringify(body);
    const req = http.request({ host: "127.0.0.1", port: 3000, method, path: urlPath,
      headers: { "x-user": who, "x-user-kind": kind, "content-type": "application/json", ...headers, ...(data ? { "content-length": Buffer.byteLength(data) } : {}) } },
      (res) => { let b = ""; res.on("data", (d) => (b += d)); res.on("end", () => resolve({ status: res.statusCode, body: b ? JSON.parse(b) : null })); });
    req.on("error", reject);
    req.end(data);
  });
}

function findChrome() {
  const candidates = [process.env.CHROME,
    "C:/Program Files/Google/Chrome/Application/chrome.exe", "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
    "/usr/bin/chromium", "/usr/bin/chromium-browser", "/usr/bin/google-chrome", "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"];
  const found = candidates.find((c) => c && fs.existsSync(c));
  if (!found) throw new Error("no browser found: set CHROME to a chrome/chromium/edge executable");
  return found;
}

async function check(name, fn) {
  try { await fn(); log(`ok    ${name}`); } catch (e) { failed++; log(`FAIL  ${name}: ${e.message}`); }
  await shot(name);
}

async function main() {
  start(exe, ["--dev", "--listen", "127.0.0.1:7878"]);
  await waitPort(7878, "dibsd");

  if (backend === "ts") start("node", ["dist/advanced.js"], { cwd: path.join(here, "../server") });
  else if (backend === "python") start("python", [path.join(root, "examples/notes-sidecar-python/server.py")]);
  else if (backend === "java") {
    const out = fs.mkdtempSync(path.join(os.tmpdir(), "dibs-java-"));
    const dir = path.join(root, "examples/notes-sidecar-java");
    const sources = fs.readdirSync(path.join(root, "sdk/java/src/main/java/dev/dibs")).filter((f) => f.endsWith(".java"))
      .map((f) => path.join(root, "sdk/java/src/main/java/dev/dibs", f));
    const c = spawnSync("javac", ["-d", out, ...sources, path.join(dir, "NotesServer.java")], { encoding: "utf8" });
    if (c.status !== 0) throw new Error("javac failed: " + c.stderr);
    start("java", ["-cp", out, "NotesServer"]);
  } else throw new Error(`BACKEND must be ts, python or java, not ${backend}`);
  await waitPort(3000, `the ${backend} backend`);

  start("node", [path.join(web, "node_modules/vite/bin/vite.js"), "--port", "5173", "--strictPort", "--host", "127.0.0.1"], { cwd: web });
  await waitPort(5173, "vite");

  const browser = await puppeteer.launch({ executablePath: findChrome(), headless: "new", args: ["--no-sandbox", "--disable-gpu", "--disable-backgrounding-occluded-windows", "--disable-renderer-backgrounding", "--disable-background-timer-throttling"] });
  let stopFrames = async () => {};
  try {
    const page = await browser.newPage();
    await page.setViewport({ width: 900, height: 700 });
    await page.bringToFront();
    if (process.env.RECORD) {
      const dir = path.resolve(process.env.RECORD, backend);
      const frames = path.join(dir, "frames");
      fs.rmSync(dir, { recursive: true, force: true });
      fs.mkdirSync(frames, { recursive: true });
      let n = 0, steps = 0, running = true, queue = Promise.resolve();
      const snap = (file) => (queue = queue.then(() => page.screenshot({ path: file, captureBeyondViewport: false }).catch(() => {})));   // one at a time
      const loop = (async () => {                  // about 5 frames a second, to make the video
        while (running) { if (page.url().includes("5173")) await snap(path.join(frames, `f${String(n++).padStart(5, "0")}.png`)); await sleep(200); }
      })();
      shot = (name) => snap(path.join(dir, `${String(++steps).padStart(2, "0")}-${name.replace(/[^a-z0-9]+/gi, "-").toLowerCase().slice(0, 50)}.png`));
      stopFrames = async () => {
        running = false; await loop;
        const r = spawnSync("ffmpeg", ["-y", "-loglevel", "error", "-framerate", "5", "-i", path.join(frames, "f%05d.png"), "-pix_fmt", "yuv420p", "-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2", path.join(dir, "run.mp4")], { encoding: "utf8" });
        log(r.status === 0 ? `recorded ${path.join(dir, "run.mp4")}` : `no video (ffmpeg: ${r.error?.message ?? r.stderr}); the PNGs are in ${dir}`);
        fs.rmSync(frames, { recursive: true, force: true });
      };
    }
    page.on("pageerror", (e) => { failed++; log(`FAIL  page error: ${e.message}`); });
    await page.goto("http://127.0.0.1:5173/#advanced");
    const text = () => page.evaluate(() => document.body.innerText);
    const until = (what, test, timeout = 15_000) =>
      page.waitForFunction(test, { timeout, polling: 100 }).catch(async () => { throw new Error(`${what}; the page says: ${(await text()).replace(/\s+/g, " ")}`); });
    const click = (label) => page.evaluate((l) => {
      const b = [...document.querySelectorAll("button")].find((x) => x.textContent.trim() === l && !x.disabled);
      if (!b) throw new Error(`no enabled button "${l}"`);
      b.click();
    }, label);

    await check("the live panel connects and shows who is looking", async () => {
      await until("not live", () => document.body.innerText.includes("● live") && document.body.innerText.includes("looking: alice"));
      await until("nobody editing", () => document.body.innerText.includes("Editing now: nobody"));
    });

    await check("Edit takes the note and the panel says alice has it", async () => {
      await click("Edit");
      await until("not editing", () => document.body.innerText.includes("You are editing"));
      await until("owner not shown", () => document.body.innerText.includes("Editing now: alice"));
    });

    const results = {};
    const write = (who, kind, headers) => api("PUT", "/api/notes/1", who, kind, { text: `from ${who}` }, { "if-match": '"0"', ...headers })
      .then((r) => { results[who] = r.status; });

    await check("waiting agents appear in order, each with its reason", async () => {
      void write("summarizer", "autonomous");
      await until("summarizer missing", () => document.body.innerText.includes("summarizer"));
      void write("linter", "autonomous");
      await until("linter missing", () => document.body.innerText.includes("linter"));
      const t = await text();
      if (!(t.indexOf("summarizer") < t.indexOf("linter"))) throw new Error("expected summarizer before linter: " + t);
      if (!t.includes("in arrival order")) throw new Error("the reason is not shown: " + t);
    });

    await check("an urgent job that arrives last is shown first", async () => {
      void write("nightly", "code", { "x-urgency": "high" });
      await until("nightly not first", () => {
        const t = document.body.innerText;
        return t.includes("nightly") && t.indexOf("nightly") < t.indexOf("summarizer") && t.includes("marked urgent");
      });
    });

    await check("Go first moves a waiting agent up, for the whole page at once", async () => {
      await page.evaluate(() => {
        const li = [...document.querySelectorAll("li")].find((x) => x.textContent.includes("linter"));
        [...li.querySelectorAll("button")].find((b) => b.textContent.trim() === "Go first").click();
      });
      await until("linter not promoted", () => {
        const li = [...document.querySelectorAll("li")].find((x) => x.textContent.includes("linter"));
        return li && !li.textContent.includes("Go first");
      });
    });

    await check("the person's save wins; the waiting writes are refused as stale", async () => {
      await page.type("textarea", "written in the browser");
      await click("Save");
      const deadline = Date.now() + 20_000;
      while (Object.keys(results).length < 3 && Date.now() < deadline) await sleep(100);
      const statuses = Object.values(results);
      if (statuses.length !== 3 || !statuses.every((s) => s === 409)) throw new Error("expected three 409s, got " + JSON.stringify(results));
      const note = await api("GET", "/api/notes/1", "alice", "human");
      if (note.body.text !== "written in the browser" || note.body.version !== 1) throw new Error("note is " + JSON.stringify(note.body));
    });

    await check("the panel shows the note free again", async () => {
      await until("still has an owner", () => document.body.innerText.includes("Editing now: nobody") && document.body.innerText.includes("Nobody is waiting"));
    });
  } finally {
    await stopFrames();
    await browser.close();
  }
}

main()
  .catch((e) => { failed++; log(`FAIL  ${e.stack ?? e.message}`); for (const p of procs) if (p.output) log(`--- output of ${p.spawnfile}:\n${p.output.slice(-1500)}`); })
  .finally(() => {
    for (const p of procs) { try { p.kill(); } catch { /* already gone */ } }
    log(failed ? `${failed} failed` : `all passed (${backend})`);
    process.exit(failed ? 1 : 0);
  });
