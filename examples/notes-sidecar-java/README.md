# Notes with Dibs as a sidecar (Java)

The Java version of [notes-sidecar-react-ts](../notes-sidecar-react-ts/): the same HTTP API, so its React screen
(`web/`) works against this server unchanged. Java 11, the JDK's own HTTP server, no dependencies: `NotesServer.java`
is one file.

- People edit through a **session**: `POST /api/notes/:id/claim` takes a Dibs hold for the person (and every ping
  keeps it), `POST .../release` ends it. A second person gets `423` with the owner and `Retry-After`.
- Agents and jobs just `PUT`: the server holds the note for that one write and waits up to 10 s in line.
- Your version check stays (`If-Match`, `409 stale`): Dibs orders writers, it does not make a write correct.
- Dibs unreachable: `503` for anything that claims or writes (fail closed); reads of the note never touch Dibs.

```sh
cargo build -p dibsd                              # from the repository root
target/debug/dibsd --dev --listen 127.0.0.1:7878 &
cd examples/notes-sidecar-java
javac -d out ../../sdk/java/src/main/java/dev/dibs/*.java NotesServer.java
java -cp out NotesServer                          # notes api on 127.0.0.1:3000
cd ../notes-sidecar-react-ts/web && npm install && npm run dev            # the screen
```

`NotesServerTest` starts its own `dibsd` with `DibsTestServer` and plays the cases above against the running server, over
HTTP:

```sh
javac -d out ../../sdk/java/src/main/java/dev/dibs/*.java NotesServer.java NotesServerTest.java
java -cp out NotesServerTest
```

The `advanced` routes of the TypeScript example are here too: `GET /api/notes/:id/events` (live view, server-sent
events through the SDK's `DibsApi`), `GET .../queue` (promotion order with reasons), `POST .../promote` (a person moves
a waiting agent up) and the headers `X-Urgency: high` and `X-Work: short` on a `PUT`. The tests run all of it over HTTP.
Not ported: leaving the line when the caller hangs up (the JDK HTTP server does not tell a handler that the client
went away; use a servlet container or `HoldOptions.cancelIf`). The screen is driven in a real browser against this server by `../notes-sidecar-react-ts/e2e` (`BACKEND=java`).
