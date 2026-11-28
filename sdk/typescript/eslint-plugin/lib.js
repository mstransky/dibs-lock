"use strict";
// Helpers shared by the rules. Everything here is a heuristic over syntax: a rule stays quiet when it cannot see
// what a handler does (a handler passed by name, say) rather than guess.

const WRITE_METHODS = new Set(["put", "post", "patch", "delete"]);
/** Calls that take or give back a hold: a route doing one of these is governed by Dibs. */
const DIBS_CALLS = new Set(["hold", "guard", "release", "reprioritize", "delegate"]);
/** Calls that take a hold, so the route is expected to check a version. */
const TAKES_HOLD = new Set(["hold", "guard"]);
/** Words that show a version (or fencing token) is being checked. */
const VERSION_WORDS = ["ifmatch", "if-match", "etag", "expectedversion", "expectdibsversion", "rowversion", "row_version", "lasttoken", "last_token", "concurrency"];
const COMPARE = new Set(["===", "!==", "==", "!=", "<", ">", "<=", ">="]);
const SKIP = new Set(["parent", "loc", "range", "tokens", "comments", "leadingComments", "trailingComments"]);

const isFunction = (n) => n && (n.type === "FunctionExpression" || n.type === "ArrowFunctionExpression");

/** Calls `visit` on `node` and every node below it. */
function walk(node, visit) {
  if (!node || typeof node.type !== "string") return;
  visit(node);
  for (const key of Object.keys(node)) {
    if (SKIP.has(key)) continue;
    const v = node[key];
    if (Array.isArray(v)) v.forEach((c) => walk(c, visit));
    else if (v && typeof v.type === "string") walk(v, visit);
  }
}

/** The name called in `x.name(...)` or `name(...)`, else null. */
function calledName(call) {
  const c = call.callee;
  if (c.type === "MemberExpression" && !c.computed && c.property.type === "Identifier") return c.property.name;
  if (c.type === "Identifier") return c.name;
  return null;
}

/** True if any call under `nodes` is to one of `names`. */
function callsAny(nodes, names) {
  let found = false;
  for (const n of nodes) walk(n, (x) => { if (x.type === "CallExpression" && names.has(calledName(x))) found = true; });
  return found;
}

const nameOf = (n) => (n.type === "Identifier" ? n.name : n.type === "MemberExpression" && !n.computed ? n.property.name : "");

/** A version is read, or a version-named value is compared. Writing `version: v + 1` alone is not a check. */
function mentionsVersion(nodes) {
  let found = false;
  const hit = (s) => VERSION_WORDS.some((w) => s.toLowerCase().includes(w));
  for (const root of nodes) {
    walk(root, (n) => {
      if (n.type === "Identifier" && hit(n.name)) found = true;
      else if (n.type === "Literal" && typeof n.value === "string" && hit(n.value)) found = true;
      else if (n.type === "TemplateElement" && hit(n.value.raw)) found = true;
      else if (n.type === "BinaryExpression" && COMPARE.has(n.operator)) {
        walk(n, (m) => { if (m.type === "Identifier" && m.name.toLowerCase().includes("version")) found = true; });
      }
    });
  }
  return found;
}

/**
 * `app.put("/x/:id", ...handlers)` and friends: `{ method, path, handlers }` for a write route, else null.
 * The path must be a literal that starts with "/" so `map.delete(key)` and `set.delete(x)` are not mistaken for routes.
 */
function writeRoute(call) {
  const c = call.callee;
  if (c.type !== "MemberExpression" || c.computed || c.property.type !== "Identifier" || !WRITE_METHODS.has(c.property.name)) return null;
  const [first, ...handlers] = call.arguments;
  if (!first || handlers.length === 0) return null;
  const path = first.type === "Literal" && typeof first.value === "string" ? first.value
    : first.type === "TemplateLiteral" && first.quasis.length ? first.quasis[0].value.raw : null;
  if (path === null || !path.startsWith("/")) return null;
  return { method: c.property.name, path, handlers };
}

/** `PUT /api/notes/:id`, for messages. */
const label = (r) => `${r.method.toUpperCase()} ${r.path}`;

/** True if the file imports or requires dibs-lock: the rules do nothing elsewhere. */
function importsDibs(program) {
  const isDibs = (s) => typeof s === "string" && (s === "dibs-lock" || s.startsWith("dibs-lock/") || s === "@mstransky/dibs-lock" || s.startsWith("@mstransky/dibs-lock/"));
  let found = false;
  walk(program, (n) => {
    if (n.type === "ImportDeclaration" && isDibs(n.source.value)) found = true;
    if (n.type === "CallExpression" && n.callee.type === "Identifier" && n.callee.name === "require"
        && n.arguments[0] && isDibs(n.arguments[0].value)) found = true;
  });
  return found;
}

module.exports = { isFunction, walk, calledName, callsAny, mentionsVersion, writeRoute, label, importsDibs, nameOf, DIBS_CALLS, TAKES_HOLD };
