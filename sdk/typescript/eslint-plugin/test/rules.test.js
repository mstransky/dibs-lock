"use strict";
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const { ESLint, RuleTester, Linter } = require("eslint");
const plugin = require("../index.js");

const tester = new RuleTester({ parserOptions: { ecmaVersion: 2022, sourceType: "module" } });
const imp = `import { connect } from "@mstransky/dibs-lock";\n`;
const rule = (name) => plugin.rules[name];

tester.run("write-needs-hold", rule("write-needs-hold"), {
  valid: [
    { code: imp + `app.put("/n/:id", dibs.guard("n/:id"), (req, res) => { if (req.header("if-match")) res.end(); });` },
    { code: imp + `app.put("/n/:id", async (req, res) => { await dibs.hold("n/1", async () => {}); });` },
    { code: imp + `app.post("/n/:id/release", async (req, res) => { await lease.release(); });` },
    { code: imp + `app.post("/n/:id/promote", async (req, res) => { await dibs.reprioritize(k, 1, "high"); });` },
    { code: imp + `app.get("/n/:id", (req, res) => res.end());` },                          // reads are not governed
    { code: imp + `app.put("/n/:id", handler);` },                                         // cannot see it: quiet
    { code: imp + `seen.delete("x"); map.delete(key);` },                                  // not routes
    { code: `app.put("/n/:id", (req, res) => res.end());` },                               // file does not use dibs-lock
  ],
  invalid: [
    { code: imp + `app.put("/n/:id", (req, res) => { res.end(); });`, errors: [{ messageId: "missing" }] },
    { code: imp + `router.delete("/n/:id", express.json(), async (req, res) => {});`, errors: [{ messageId: "missing" }] },
    { code: `const d = require("dibs-lock");\napp.post("/n", function (req, res) {});`, errors: [{ messageId: "missing" }] },
  ],
});

tester.run("version-check", rule("version-check"), {
  valid: [
    { code: imp + `app.put("/n/:id", dibs.guard("n/:id"), (req, res) => { const v = req.header("If-Match"); res.end(); });` },
    { code: imp + `app.put("/n/:id", dibs.guard("n/:id"), (req, res) => { if (cur.version !== sent) return res.status(409).end(); });` },
    { code: imp + `app.put("/n/:id", async (req, res) => { await dibs.hold("k", async (l) => { check(req.headers.etag); }); });` },
    { code: imp + `app.put("/n/:id", dibs.guard("n/:id"), handler);` },                      // cannot see it: quiet
    { code: imp + `app.post("/n/:id/release", async (req, res) => { await lease.release(); });` },  // no hold taken here
  ],
  invalid: [
    { code: imp + `app.put("/n/:id", dibs.guard("n/:id"), (req, res) => { db.save(req.body); res.end(); });`, errors: [{ messageId: "missing" }] },
    // writing version: v + 1 is not a check
    { code: imp + `app.put("/n/:id", dibs.guard("n/:id"), (req, res) => { db.save({ version: cur.version + 1 }); });`, errors: [{ messageId: "missing" }] },
    { code: imp + `app.patch("/n/:id", async (req, res) => { await dibs.hold("k", async () => { db.save(1); }); });`, errors: [{ messageId: "missing" }] },
  ],
});

tester.run("check-lost", rule("check-lost"), {
  valid: [
    { code: imp + `await dibs.hold("k", async (lease) => { await db.save(x, { signal: lease.lost.signal }); });` },
    { code: imp + `await dibs.hold("k", {}, async (lease) => { if (lease.isLost) return; });` },
    { code: imp + `const lease = await dibs.hold("k"); sessions.set(id, { lease });` },      // handed on
    { code: imp + `const lease = await dibs.hold("k"); keep(lease);` },
    { code: imp + `const lease = await dibs.hold("k"); if (lease.isLost) throw new Error("x");` },
    { code: imp + `await dibs.hold("k", async () => {});` },                                  // no lease name to check
    { code: `await dibs.hold("k", async (lease) => {});` },                                  // file does not use dibs-lock
  ],
  invalid: [
    { code: imp + `await dibs.hold("k", async (lease) => { await db.save(x); });`, errors: [{ messageId: "missing" }] },
    { code: imp + `await dibs.hold("k", {}, async (l) => { l.report(1); });`, errors: [{ messageId: "missing" }] },
    { code: imp + `const lease = await dibs.hold("k"); await db.save(x); await lease.release();`, errors: [{ messageId: "missing" }] },
  ],
});

// ---- the real sample, with the TypeScript parser: removing the guard fails the lint, restoring it passes ----
const root = path.resolve(__dirname, "../../../..");
const sample = path.join(root, "examples/notes-sidecar-react-ts/server/src");
const lint = async (file, source) => {
  const eslint = new ESLint({
    useEslintrc: false,
    plugins: { "dibs-lock": plugin },
    overrideConfig: { parser: require.resolve("@typescript-eslint/parser"), parserOptions: { ecmaVersion: 2022, sourceType: "module" }, plugins: ["dibs-lock"], rules: plugin.configs.recommended.rules },
  });
  const [r] = await eslint.lintText(source, { filePath: file });
  return r.messages.map((m) => `${m.ruleId} ${m.line}: ${m.message.slice(0, 60)}`);
};

(async () => {
  for (const f of ["index.ts", "advanced.ts"]) {
    const file = path.join(sample, f);
    const src = fs.readFileSync(file, "utf8");
    const clean = await lint(file, src);
    assert.deepStrictEqual(clean, [], `${f} should lint clean, got ${JSON.stringify(clean)}`);

    const noCheck = src.replace(/const sent = Number\(String\(req\.header\("if-match"\)[^\n]*\n[^\n]*428[^\n]*\n/, "").replace(/cur\.version !== sent/g, "false");
    assert.notStrictEqual(noCheck, src, "the version check was not found to remove");
    const broken = await lint(file, noCheck);
    assert.ok(broken.some((m) => m.startsWith("dibs-lock/version-check")), `${f} without its version check should fail: ${JSON.stringify(broken)}`);

    const noHold = src.replace(/await dibs\.hold\(/g, "await dibsHoldRemoved(").replace(/dibs\.hold\(/g, "dibsHoldRemoved(");
    const unheld = await lint(file, noHold);
    assert.ok(unheld.some((m) => m.startsWith("dibs-lock/write-needs-hold")), `${f} without its hold should fail: ${JSON.stringify(unheld)}`);
    console.log(`ok    ${f}: clean as shipped, fails without its version check, fails without its hold`);
  }
  console.log("all passed");
})().catch((e) => { console.error(e); process.exit(1); });
