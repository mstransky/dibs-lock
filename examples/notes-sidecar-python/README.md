# Notes with Dibs as a sidecar (Python)

The Python version of [notes-sidecar-react-ts](../notes-sidecar-react-ts/): the same HTTP API, so its React screen
(`web/`) works against this server unchanged. Standard library only: `server.py` is one file of about 150 lines.

- People edit through a **session**: `POST /api/notes/:id/claim` takes a Dibs hold for the person (and every ping
  keeps it), `POST .../release` ends it. A second person gets `423` with the owner and `Retry-After`.
- Agents and jobs just `PUT`: the server holds the note for that one write and waits up to 10 s in line.
- Your version check stays (`If-Match`, `409 stale`): Dibs orders writers, it does not make a write correct.
- Dibs unreachable: `503` for anything that claims or writes (fail closed); reads of the note never touch Dibs.

```sh
cargo build -p dibsd                              # from the repository root
target/debug/dibsd --dev --listen 127.0.0.1:7878 &
python examples/notes-sidecar-python/server.py    # notes api on 127.0.0.1:3000
cd examples/notes-sidecar-react-ts/web && npm install && npm run dev      # the screen
```

`python -m unittest test_server` (in this directory) starts its own `dibsd` with `dibs_lock.testing.DibsTestServer` and
plays the cases above against the running server, over HTTP. The `advanced` routes of the TypeScript example are here too: `GET /api/notes/:id/events` (live view, server-sent
events through the SDK's `DibsApi`), `GET .../queue` (promotion order with reasons), `POST .../promote` (a person moves
a waiting agent up), the headers `X-Urgency: high` and `X-Work: short` on a `PUT`, and a caller that hangs up leaves the
line. The tests run all of it over HTTP. The screen is driven in a real browser against this server by `../notes-sidecar-react-ts/e2e` (`BACKEND=python`).

For a framework app, `dibs_lock.web` does the "agent holds for one write" part as middleware:
`app = DibsASGI(app, [("PUT", "/api/notes/{id}", "note/{id}")])`.
