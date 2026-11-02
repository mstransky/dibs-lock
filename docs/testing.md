# Testing

Three levels. Each one runs on Linux and Windows.

| Level | What | Where | Clock |
|---|---|---|---|
| 1. Core | State machine rules | `crates/dibs-core/src/tests.rs` | passed as `now` |
| 2. Conformance | Wire behaviour, shared by every SDK | `conformance/*.ndjson` vs `dibsd` | `--manual-clock` |
| 3. App integration | The integrating app's own write paths | app repo, `DibsTestServer` | manual or real |

## Level 2: conformance fixtures

One file per scenario, named after the design rule it proves
(`r05-grant-needs-ack.ndjson`). Each line is one step:

```text
{"conn":"alice","send":{"id":1,"op":"acquire","key":"k","actor":{"id":"alice","kind":"human"},"window_ms":1000}}
{"conn":"alice","expect":{"id":1,"result":"owner","token":"$t1"}}
{"conn":"bot","send":{"id":1,"op":"acquire","key":"k","actor":{"id":"bot","kind":"code"},"window_ms":500,"class":"short"}}
{"conn":"bot","expect":{"id":1,"result":"queued","token":"$t2","position":0}}
{"clock":1500}
{"conn":"alice","expect":{"event":"ended","token":"$t1","reason":"expired"}}
{"conn":"bot","expect":{"event":"granted","token":"$t2"}}
{"conn":"bot","expect_none":true}
```

- `send` writes a request on the named connection (opened on first use).
- `expect` reads the next message on that connection and **subset-matches**
  it: fields not listed are ignored, `seq` included. `"$name"` binds on first
  use and must be equal afterwards. `"*"` matches anything.
- `expect_none` asserts there's no pending message (runner waits 50 ms).
- `{"clock": N}` sets server time to N ms with the test-only `advance` op,
  which also runs `Tick`.

**Runner contract:** about 150 lines in any language. Start
`dibsd --dev --manual-clock`, read the port from the first stdout line
(`dibsd: listening on 127.0.0.1:PORT`), then play each file. The Rust runner
is the reference implementation; the .NET runner and the Java runner are
xUnit / JUnit 5 parameterized tests over the same directory.

**Server support needed** (roadmap "Agent-ready adoption" 1 and 3):
`--dev` (port 0, no data dir, no snapshots) and `--manual-clock` (time
starts at 0, moves only via `{"op":"advance","to":N}`; refused otherwise).

## Level 3: in the integrating app

`DibsTestServer` (in `Dibs.Testing` and `dibs-testing`) starts the `dibsd`
binary that ships in the testing package, or a container through
Testcontainers when `DIBS_TEST_IMAGE` is set. It exposes `Endpoint`,
`AdvanceClock(ms)` and `Dispose`/`close`. There's one server per test
class, and keys are prefixed per test, so tests run in parallel.

Scenarios every integrating app should test:

1. Two `hold`s on the same key: the second waits, then runs after the first
   releases.
2. A short job queued behind a human cuts in on release (if the app uses
   `class: short`).
3. A stale write (version check) fails and `retryConflicts` recovers.
4. An observer of field A is not notified for a change to field B only.
5. With the Dibs server stopped, `hold` throws `DibsUnavailable` and reads
   still work.
6. Every entity is a root, mapped to a root, or exempt (scoping test,
   [scoping.md](scoping.md)).

## What not to do

- Don't mock the client in app tests. Use the real server; it starts in
  milliseconds.
- Don't `sleep` past a lease in tests. Use the manual clock.
