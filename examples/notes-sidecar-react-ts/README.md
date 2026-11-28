# Notes with Dibs as a sidecar (Node, React)

The runnable version of [docs/example-react-sidecar.md](../../docs/example-react-sidecar.md): a notes API in
Express, a React screen, and `dibsd` next to the API on the same server. The docs explain the steps and the
pictures; these are the files:

- [example-react-sidecar.md](../../docs/example-react-sidecar.md): the steps, the pictures, deploy
- [example-react-sidecar-backend.md](../../docs/example-react-sidecar-backend.md): `server/src/index.ts` in detail
- [example-react-sidecar-frontend.md](../../docs/example-react-sidecar-frontend.md): `web/src` in detail
- [example-react-sidecar-advanced.md](../../docs/example-react-sidecar-advanced.md): `advanced.ts`, the live panel, the scripted run

```
server/src/index.ts      the API from the doc: edit sessions for people, a wait in line for agents and jobs
server/src/advanced.ts   the same API plus live view, urgency and promotion (below)
server/src/scenario.ts   a scripted run: a person, two agents and a job write one note at once
web/src/                 React: Note.tsx is a plain screen, withDibs.tsx adds Dibs to it
web/src/advanced/        the live panel: who is looking, the queue in order, a "Go first" button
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

For the screen, in a second terminal:

```sh
cd examples/notes-sidecar-react-ts/web
npm install && npm run dev        # http://localhost:5173 (basic) and http://localhost:5173/#advanced (live panel)
```

Node 18 or newer is what Express 5 asks for (it ran here on Node 16 with a warning). The screens were
type-checked and built with Vite, and the advanced screen is driven in a real browser by `e2e/`.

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
- The advanced screen is driven in a real browser by `e2e/` (`cd e2e && npm install && BACKEND=ts node run.mjs`, also
  `python` or `java`; add `RECORD=out` for a screenshot per check and a video, `out/<backend>/run.mp4`, which needs ffmpeg; it starts `dibsd`, the backend and Vite, and needs Chrome, Chromium or Edge). It checks the live panel,
  the queue order and reasons, "Go first", and that the person's save wins while the waiting writes are refused as stale.
