# Wire protocol (v0)

Newline-delimited JSON over TCP (`TCP_NODELAY`). One request per line; each
carries an `id` the reply echoes. Events have no `id` and an `event` field.
A reply is always written before the events it caused.

## Requests

| `op` | Fields | Reply `result` |
|---|---|---|
| `acquire` | `key`, `actor{id,kind,principal?}`, `window_ms`, `class?` (`short`/`long`, default `long`), `intent?` (string[]) | `owner{token,expires_at}` · `queued{token,position}` · `error` |
| `renew` | `key`, `token` | `owner{token,expires_at}` · `queued{token,position}` · `ok` (suspended delegator) · `error` |
| `release` | `key`, `token`, `change?{version,fields[]}`, `idempotency_key?` | `ok` |
| `leave` | `key`, `token` | `ok` · `error` |
| `delegate` | `key`, `token` (owner), `to` (waiter token) | `ok` · `error` |
| `status` | `key` | `status{record}` (`null` if idle) |
| `outcome` | `idempotency_key` | `outcome{outcome}` (`null` if unknown/expired) |
| `watch` / `unwatch` | `key` | `ok` |
| `ping` | – | `ok{now}` |

Error codes: `invalid_window`, `queue_full`, `unknown_token`, `not_owner`,
`not_queued`, `nested_delegation`, `bad_request`.

## Events

| `event` | Fields | Meaning |
|---|---|---|
| `granted` | `key`, `token`, `expires_at`, `cut_in` | `token` owns `key`; must `renew` before `expires_at` |
| `reverted` | `key`, `token`, `expires_at` | delegator owns `key` again |
| `ended` | `key`, `token`, `reason` (`released`/`left`/`expired`/`not_acked`) | claim is gone |
| `changed` | `key`, `token`, `change{version,fields}` | a writer committed a new version |
| `queue_changed` | `key`, `depth` | waiter count changed (UI: "2 actors waiting") |

Times are Unix epoch milliseconds from the server clock.

## Planned (v1)

Length-prefixed binary framing option for SDKs that want it, leader redirect
(`error{code:"not_leader", leader}`) once Raft lands, auth token on connect.
