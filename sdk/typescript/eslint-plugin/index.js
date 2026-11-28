"use strict";
// eslint-plugin-dibs-lock: keeps an integration honest while an agent (or a person) edits it. The same three checks as the
// .NET analyzer (DIBS001-003); each message names the fix. They only look at files that import `@mstransky/dibs-lock`.
const { isFunction, callsAny, mentionsVersion, writeRoute, label, importsDibs, DIBS_CALLS, TAKES_HOLD } = require("./lib");

const DOC = "https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/integrate.md#eslint";
const meta = (description, messages, type = "problem") => ({ type, docs: { description, url: DOC }, messages, schema: [] });

/** Runs `check` for write routes once we know the file uses dibs-lock. */
function onRoutes(context, check) {
  let active = false;
  return {
    Program(node) { active = importsDibs(node); },
    CallExpression(node) {
      if (!active) return;
      const route = writeRoute(node);
      if (route) check(node, route);
    },
  };
}

// The handlers we can read: inline functions, and the arguments that are calls (`dibs.guard(...)`, `express.json()`).
// A handler passed by name cannot be seen, so a route that has one is left alone.
const visible = (handlers) => handlers.every((h) => isFunction(h) || h.type === "CallExpression");

const writeNeedsHold = {
  meta: meta(
    "a write route must take a Dibs hold",
    { missing: "'{{route}}' is a write route without a Dibs hold: add `dibs.guard(\"type/:id\")` before the handler or call `dibs.hold(key, ...)` inside it (key = the record the version check protects). If it does not change a governed record, disable this rule for the line and say why" },
  ),
  create: (context) => onRoutes(context, (node, route) => {
    if (!visible(route.handlers)) return;
    if (callsAny(route.handlers, DIBS_CALLS)) return;
    context.report({ node, messageId: "missing", data: { route: label(route) } });
  }),
};

const versionCheck = {
  meta: meta(
    "a route that takes a Dibs hold must check a version",
    { missing: "'{{route}}' takes a Dibs hold but its handler never checks a version: read If-Match / an ETag / a row version (or compare lease.token with a stored last token) and fail the stale write with 409 or 412. Dibs orders writers; it does not make a write correct" },
  ),
  create: (context) => onRoutes(context, (node, route) => {
    if (!visible(route.handlers)) return;
    if (!callsAny(route.handlers, TAKES_HOLD)) return;          // no hold: write-needs-hold speaks, not this
    if (!mentionsVersion(route.handlers)) context.report({ node, messageId: "missing", data: { route: label(route) } });
  }),
};

const checkLost = {
  meta: meta(
    "a lease must have `lost` or `isLost` observed",
    { missing: "'{{name}}' is never checked for loss: pass `{{name}}.lost` to your write (or test `{{name}}.isLost` before writing) so a hold that ended is not written under" },
    "suggestion",
  ),
  create(context) {
    let active = false;
    const sourceCode = context.sourceCode ?? context.getSourceCode();
    const declared = (n) => (sourceCode.getDeclaredVariables ? sourceCode.getDeclaredVariables(n) : context.getDeclaredVariables(n));

    // True if the lease variable is looked at (`.lost`, `.isLost`) or handed to something else (argument, property, return).
    function observed(variable) {
      return variable.references.some((ref) => {
        const p = ref.identifier.parent;
        if (p && p.type === "MemberExpression" && p.object === ref.identifier) return ["lost", "isLost"].includes(p.property.name);
        return ref.init ? false : true;
      });
    }
    function report(variable, node) {
      if (variable && !observed(variable)) context.report({ node, messageId: "missing", data: { name: variable.name } });
    }

    return {
      Program(node) { active = importsDibs(node); },
      CallExpression(node) {
        if (!active || node.callee.type !== "MemberExpression" || node.callee.computed || node.callee.property.name !== "hold") return;
        const last = node.arguments[node.arguments.length - 1];
        if (node.arguments.length >= 2 && isFunction(last)) {              // dibs.hold(key, opts, async (lease) => ...)
          const first = last.params[0];
          if (first && first.type === "Identifier") report(declared(last).find((v) => v.name === first.name), first);
          return;
        }
        // const lease = await dibs.hold(key, opts)
        const parent = node.parent.type === "AwaitExpression" ? node.parent : node;
        const decl = parent.parent;
        if (decl && decl.type === "VariableDeclarator" && decl.init === parent && decl.id.type === "Identifier") {
          report(declared(decl)[0], decl.id);
        }
      },
    };
  },
};

const rules = { "write-needs-hold": writeNeedsHold, "version-check": versionCheck, "check-lost": checkLost };

const plugin = {
  meta: { name: "eslint-plugin-dibs-lock", version: require("./package.json").version },
  rules,
  configs: {},
};
const recommended = { "dibs-lock/write-needs-hold": "warn", "dibs-lock/version-check": "warn", "dibs-lock/check-lost": "warn" };
plugin.configs.recommended = { plugins: ["dibs-lock"], rules: recommended };                       // .eslintrc
plugin.configs["flat/recommended"] = { plugins: { "dibs-lock": plugin }, rules: recommended };      // eslint.config.js

module.exports = plugin;
