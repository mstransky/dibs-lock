# Hello, Dibs

A hands-on demo. One web page, opened in three browser tabs, where each tab
is a human actor. Buttons start automatic actors in the backend. It makes
every Dibs concept visible: owner, FIFO queue and positions, grant and ack,
cut-in of short jobs, expiry of an idle human, delegation, viewers, live
`changed` updates, and the version check catching a write that bypasses Dibs.

```text
browser tab --WebSocket--> HelloDibs (ASP.NET Core) --TCP/NDJSON--> dibsd
                                  |
                                  +-- in-memory record note/1 (PUT needs If-Match)
```

Browsers never talk to dibsd. Each tab gets its own Dibs connection in the
backend (`HumanSession`). `DibsConnection` (from `sdk/dotnet/Dibs.Client`) is a small wire client
that could seed the real .NET SDK ([docs/sdk-spec.md](../../docs/sdk-spec.md)).
The record store is not Dibs: `PUT /api/note` demands `If-Match: <version>` and
answers 409 on a mismatch. That check is the correctness guarantee (ADR 0003).
Dibs only orders the work.

## Run

Needs the Rust toolchain and the .NET 9 SDK.

**Windows (PowerShell)**

```powershell
cd examples\hello-dibs-dotnet
.\run-demo.ps1
```

**Linux / macOS**

```sh
cd examples/hello-dibs-dotnet
./run-demo.sh
```

Or by hand, in two terminals, from the repo root:

```sh
cargo run -p dibsd -- --listen 127.0.0.1:7878 --data ./data-demo
cd examples/hello-dibs-dotnet/app && dotnet run
```

Then open three tabs:

- http://localhost:5080/?actor=Alice
- http://localhost:5080/?actor=Bob
- http://localhost:5080/?actor=Carol

Without `?actor=` the page asks for a name. Use distinct names: the name is
the actor id. Dibs address: `Dibs:Endpoint` in `app/appsettings.json`, or
`Dibs__Endpoint=host:port` in the environment. Port: `ASPNETCORE_URLS`.

## Guided script

Put the three tabs side by side. Watch the **Live** panel and the event log.

1. **Owner and queue.** In Alice, press *Start editing*: she is OWNER and the
   fields unlock. In Bob and then Carol press *Start editing*: "You are #1 in
   queue", "#2". All three tabs show the same owner and queue, and the
   viewers list shows all three tabs.
2. **Grant and ack.** In Alice change the title and press *Save*. Bob's
   values update live (a `changed` event), Alice releases, and Bob is granted
   the record. His tab acks (renews) by itself because you are active.
3. **Idle expiry.** As Bob (owner), stop touching the mouse and keyboard. The
   lease countdown runs down (window 20 s; the backend stops renewing a few
   seconds after the last activity). The lease ends with `ended ... expired`,
   Carol is granted, and Bob's tab keeps his draft and says what happened.
4. **Cut-in.** While Carol owns the record, press *Start editing* in Alice
   (she queues), then *Start long agent* (queues behind Alice), then *Start
   short bot*. The queue shows the bot first, marked "will cut in". When Carol
   saves, the bot gets the record ahead of Alice (`granted ... CUT-IN`),
   bumps `counter` and releases, then Alice gets her turn. Cut-in happens only
   on release, never in the middle of someone's session.
5. **Delegation.** As owner with someone waiting, pick a waiter in the
   drop-down and press *Let next go first*. They get the record, you show as
   delegated, and the record comes back to you (`reverted`) when they finish.
6. **Long agent.** *Start long agent* holds the record for about 10 s,
   renewing, then edits `body` and releases with a `changed` event.
7. **Version check.** As owner, press *Rogue writer* (a write with no Dibs at
   all), then *Save*. The save is refused with a conflict and shows the
   server's values, and nothing is overwritten. Press *Reload* to take the
   server values and save again. Dibs ordered the work; the version check
   kept the data right.

## Tests

```sh
cargo build -p dibsd                      # tests start target/debug/dibsd(.exe)
cd examples/hello-dibs-dotnet && dotnet test
```

They start a real dibsd on a free port with a temp data dir. They cover the
queue and grant, cut-in of the short bot, observers receiving `changed`, the
rogue write giving 409, and two tabs plus the short bot through the WebSocket.

## Files

| Path | What |
|---|---|
| `sdk/dotnet/Dibs.Client/DibsConnection.cs` | Dibs wire client: id multiplexing, reader loop, events |
| `app/HumanSession.cs` | One tab = one human actor (observe, renew while active, forward events) |
| `app/Bots.cs` | Short bot, long agent, rogue writer |
| `app/NoteStore.cs`, `app/Program.cs` | Record store with version check, HTTP + WebSocket endpoints |
| `app/wwwroot/index.html` | The page (vanilla JS, no build) |
| `tests/` | xUnit tests against a real dibsd |
