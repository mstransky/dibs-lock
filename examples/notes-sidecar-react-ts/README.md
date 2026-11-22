# Notes with Dibs as a sidecar (Node, React)

The runnable version of [docs/example-react-sidecar.md](../../docs/example-react-sidecar.md): a notes API in
Express, a React screen, and `dibsd` next to the API on the same server. The doc explains the steps and the
pictures; these are the files.

```
server/src/index.ts      the API from the doc: edit sessions for people, a wait in line for agents and jobs
server/src/advanced.ts   the same API plus live view, urgency and promotion (below)
server/src/scenario.ts   a scripted run: a person, two agents and a job write one note at once
web/src/                 React: Note.tsx is a plain screen, withDibs.tsx adds Dibs to it
```

## Run it

```sh
cargo build -p dibsd                      # from the repository root
target/debug/dibsd --dev --listen 127.0.0.1:7878 &
cd examples/notes-sidecar-react-ts/server
npm install && npm run build
npm run start:advanced &                  # or: npm start  (the plain version of the doc)
npm run scenario
```

Node 18 or newer for Express 5 (the scenario itself runs on any Node). The `web/src` files are the doc's
frontend; create a Vite React-TS app and drop them in (see the doc, section 2).

## What the advanced server adds

| Need | Dibs feature | Where |
|---|---|---|
| Show who is looking at a note, who waits and every committed change, live | `observe` (read presence): a viewer never queues or blocks, events replay after a reconnect | `GET /api/notes/:id/events` (Server-Sent Events) |
| A job must not wait behind agents that can wait | `urgency: "high"` on the hold | `PUT` with `X-Urgency: high` |
| A person decides an agent should go first | `reprioritize`, audited by Dibs, seen by every page at once | `POST /api/notes/:id/promote` |
| Explain the order to the user | `queue()`: promotion order with a reason (`urgent`, `aged`, `cut_in`, `fifo`) | `GET /api/notes/:id/queue` |
| A one-field patch should not wait behind a long rewrite | `short: true` may cut in under a cap | `PUT` with `X-Work: short` |
| A caller that hangs up must not hold the key for nobody | `signal` tied to `res.on("close")` | every `PUT` |

Waiters also age: a `normal` waiter counts as `high` after `--age-to-high-ms` (default 5 minutes), so nobody
waits forever behind a stream of urgent work.

## The scenario

`npm run scenario` plays this out against a real `dibsd` (times in ms, trimmed):

```
   28 ms  carol sees  viewer_joined carol
   62 ms  bob         starts editing
   71 ms  carol sees  queue: summarizer(fifo)
  392 ms  carol sees  queue: summarizer(fifo) > linter(fifo)
  689 ms  carol sees  queue: nightly(urgent) > summarizer(fifo) > linter(fifo)     <- the job arrived last, went first
 1202 ms  bob         promotes linter
 1207 ms  carol sees  queue: linter(urgent) > nightly(urgent) > summarizer(fifo)   <- a person moved an agent up
 1521 ms  bob         stops editing
 1596 ms  linter      write answered 200 version 1
 1598 ms  carol sees  note changed: version 1 (fields text)
 1600 ms  nightly     write answered 409 (stale)
 1601 ms  summarizer  write answered 409 (stale)
```

Dibs decided the **order**. The version check in the API decided which write was **correct**: all three
writers had read version 0, so only the first could win and the other two were refused. Dibs never makes a
write correct; it only makes sure they take turns.

## What is not here

- No authentication. The actor comes from `X-User` headers; take it from your session.
- `dibsd` is a single node (a sidecar gives no Dibs high availability). See [docs/deploy.md](../../docs/deploy.md).
- The React screen does not draw the queue yet. The stream carries everything it needs: subscribe with
  `new EventSource("/api/notes/1/events")` and listen for `queue`, `changed` and `presence`.
