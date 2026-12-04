# eslint-plugin-dibs-lock

Part of [Dibs](https://gitlab.com/mstransky/dibs-lock) · [Documentation](https://mstransky.gitlab.io/dibs-lock/) · [Changelog](https://gitlab.com/mstransky/dibs-lock/-/blob/main/CHANGELOG.md) · [Report an issue](https://gitlab.com/mstransky/dibs-lock/-/issues)

Three ESLint rules for code that uses [Dibs](https://gitlab.com/mstransky/dibs-lock/-/blob/main/README.md), so an agent or a person editing an Express-style API
gets a lint message instead of a silent gap. They do nothing in files that do not import `dibs-lock`.

| Rule | Fires when |
|---|---|
| `dibs-lock/write-needs-hold` | a write route (`app.put/post/patch/delete("/path", ...)`) has no `dibs.guard(...)` and its handler never calls `hold`, `release`, `reprioritize` or `delegate` |
| `dibs-lock/version-check` | a route that takes a hold never reads a version (`If-Match`, `ETag`, a row version, a last token, or a comparison on a version-named value) |
| `dibs-lock/check-lost` | the lease from `dibs.hold(...)` never has `.lost` or `.isLost` looked at and is never passed on |

```js
// eslint.config.js (flat config)
import dibs from "eslint-plugin-dibs-lock";
export default [dibs.configs["flat/recommended"]];
```

```json
// .eslintrc
{ "extends": ["plugin:dibs-lock/recommended"] }
```

All three are heuristics over syntax. A handler passed by name cannot be seen, so that route is left alone. To exempt a
route that does not change a governed record, disable the rule for that line and say why:

```ts
// eslint-disable-next-line dibs-lock/version-check -- takes the edit session only; the PUT does the write
app.post("/api/notes/:id/claim", ...)
```

`npm test` runs the rule tests, then lints the sample servers in `examples/notes-sidecar-react-ts` and checks that they
fail once their version check or their hold is removed. See [docs/integrate.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/integrate.md#eslint).
