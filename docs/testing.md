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

- `send` writes a request on the named connection (opened on first use). A
  `"$name"` string anywhere in the request is replaced by its bound value
  (e.g. `"token":"$t1"`); using a name before it is bound is an error. The
  runner then waits until the reply has arrived (without consuming it), so
  steps on different connections run in file order.
- `expect` reads the next message on that connection (waits up to 2 s) and
  **subset-matches** it: objects match if every listed field matches (other
  fields, `seq` included, are ignored); arrays must have the same length and
  match element-wise; scalars must be equal. `"$name"` binds on first use
  (any JSON value) and must be equal afterwards; names are shared by all
  connections of the file. `"*"` matches anything.
- `expect_none` asserts there's no pending message (runner waits 50 ms).
- `{"clock": N}` sets server time to N ms with the test-only `advance` op
  (sent on a hidden control connection), which also runs `Tick`. Time starts
  at 0 and never goes backwards.
- `{"conn":"x","close":true}` closes the connection `x`.
- `{"note":"..."}` is a comment; blank lines and lines starting with `#` are
  skipped. Failures report file, line, step number, expected and actual.

Order on a connection: a reply comes before the events it caused, and a
connection hears every event of every key it acquired, observed or watched
(including its own `queue_changed`), so fixtures `expect` those too, or end a
scenario with `expect_none` to prove nothing else arrived. Token numbers are
deterministic per fresh server (1, 2, ...) but fixtures bind them with
`$name` anyway.

- `{"server":["--max-queue","2"]}` (anywhere in the file, usually the first
  line) adds flags to the `dibsd` started for that file. Used by
  `errors-queue-full.ndjson`.

**HA fixtures** live in `conformance/ha/` (a subdirectory, so runners of the
single-node set skip them). A file containing `{"cluster":true}` is played
against a fresh three-node cluster on localhost, with the real clock: use long
windows and no `clock` steps. Extra steps:

- `{"conn":"x","connect":"leader"}` or `"follower"` (re)opens `x` on that node
  and waits for a leader if there is none. A connection first used without
  `connect` goes to the leader.
- A `send` on a connection meant for the leader that is answered `not_leader`
  or `unavailable` is re-sent to the current leader (up to 15 s), as a client
  would after an election; a `connect: follower` connection never retries.
- `{"kill":"leader"}` kills the leader process; connections to it end.
- `"$leader"` is pre-bound to the leader's client address at each `connect`,
  so `expect {"code":"not_leader","leader":"$leader"}` works.

`dibs-conformance` runs them with `cargo run -p dibs-conformance -- target/debug/dibsd conformance/ha`
and `cargo test -p dibs-conformance` includes them.

Not covered by fixtures: snapshot and restart durability (fixtures run
`--dev`, which has no data dir). `crates/dibs-conformance/tests/restart.rs`
covers it. Fail-closed (rule 10) is client behaviour and is checked by the SDK
tests ([roadmap](roadmap.md) M4).

**Runner contract:** about 150 lines in any language. Start
`dibsd --dev --manual-clock` (a fresh one per file), read the port from the
first stdout line (`dibsd: listening on 127.0.0.1:PORT`), then play the file.
The Rust runner is the reference implementation; the .NET runner and the Java
runner are xUnit / JUnit 5 parameterized tests over the same directory.

```text
cargo test -p dibs-conformance                       # builds dibsd, runs conformance/
cargo run -p dibs-conformance -- target/debug/dibsd conformance
DIBSD_BIN=/path/to/dibsd cargo test -p dibs-conformance
```

**Server flags** (test-only; see [protocol.md](protocol.md)): `--dev` listens
on `127.0.0.1:0` unless `--listen` is given, uses no data dir and no
snapshots, and prints the bound address first on stdout. `--manual-clock`
(only with `--dev`) starts time at 0, disables the ticker and moves time only
through `{"op":"advance","to":N}`.

## Doc snippets

Code that the docs show is run, so it cannot rot. Put `<!-- docs:NAME -->` before a fenced block in a doc, and wrap the
same code in a test between `// docs:NAME` and `// docs:end` (`#` in Python). `python scripts/check-snippets.py` fails
CI when a block and its tested twin differ, when a block has no twin, or when a twin is used nowhere. Today
"Guard a write" in `docs/sdks.md` and the status, queue, urgency, delegate, retry, policy, poll and observe blocks in the four SDK
READMEs are covered (29 snippets), each run against a real `dibsd`; add more the same way. The script also checks that every
error and one-line-guard name in the `docs/sdks.md` tables exists in an SDK source file.

## Server safety under faults (Jepsen-style)

`cargo test -p dibs-raft --test jepsen` runs a three-node cluster under random
partitions, node crashes and restarts, and clock skew, then checks the
histories (same entries and results on every node, a fresh engine replaying the
log reproduces them, acknowledged ops are never lost or applied twice, tokens
unique and increasing, one owner per key at every index and no owner appearing or vanishing without a grant or an
end, a failed command changing nothing, consistent reads seeing every write acknowledged before them, equal final
state). Two reader tasks do Raft ReadIndex reads; a mutation check (reads without the barrier) fails the run.
It runs three seeds of three seconds. For a longer hunt:
`DIBS_JEPSEN_SECS=30 DIBS_JEPSEN_SEED=42 cargo test -p dibs-raft --test jepsen -- --nocapture`.
A failure names its seed. This is for server developers, not for apps.

## Level 3: in the integrating app

`DibsTestServer` starts a private in-memory `dibsd` on a free port and stops it when the test ends. It is in all four
SDKs: `Dibs.Testing` (.NET, package `dibs-lock-testing`), `dev.dibs.DibsTestServer` (Java), `dibs_lock.testing`
(Python) and `@mstransky/dibs-lock/testing` (TypeScript). Each exposes the endpoint, a `connect`/`client` helper for an actor,
extra `dibsd` flags (`--auth-file`, `--tls-cert`, ...), and `stop` then `start` (or `restart`) to simulate a restart,
which forgets all state. It finds the binary in this order: `$DIBSD`, the copy shipped in the package, `target/debug/dibsd` of a Dibs
checkout above the working directory, `dibsd` on the PATH, and says so if none runs. The package copy is put there at release time:
`scripts/bundle-dibsd.sh <dibsd> <os>-<arch>` (for example `linux-x64`, a static musl build) copies it into all four SDKs
(`native/<rid>/` in the npm and Python packages, `dibs-native/<rid>/` in the Java jar, `runtimes/<rid>/native/` in the NuGet
package); run it once per platform before packing. The copies are git-ignored, so a checkout never shadows a fresh `cargo build`. There's one server per test class,
and keys are prefixed per test, so tests run in parallel. Not built yet: a container through Testcontainers.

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
