# Agent adoption eval

Does a fresh coding agent make an app's concurrent edits safe more reliably with
Dibs than with the usual alternatives? This is a repeatable benchmark for that
question. It lives in `eval/agent-adoption/`.

## What is measured

The same small app (`app/`, an ASP.NET API holding tickets in a SQLite file, run as two
instances at once, with a lost-update bug) and the same task (`prompts/common.md`: "make concurrent edits
safe", with a fixed HTTP contract) are given to a fresh agent three times, once
per approach:

| Arm | Extra prompt | What the agent is told to use |
|---|---|---|
| `dibs` | `prompts/dibs.md` | a running `dibsd`, the .NET SDK and `docs/integrate.md` |
| `lock-column` | `prompts/lock-column.md` | an advisory `locked_by` / `locked_until` column |
| `version-check` | `prompts/version-check.md` | an optimistic version check applied atomically |
| `kit` | `prompts/kit.md` | as `dibs`, but no Dibs docs: only what `dibs init` wrote and what `dibs scan` and `dibs lint` print (the fresh-clone check of M4.5) |

A hidden test (`hidden/test.py`, the agent never sees it) then runs against the
result:

- `concurrent_edits_are_not_lost`: 20 clients each set a different field on one
  ticket at once, retrying on 409, 412, 423, 428 and 503. Every edit acknowledged
  with 200 must be in the final ticket, and all 20 must eventually succeed.
- `stale_write_is_refused`: a write with an old `If-Match` must get 409 or 412.
  This keeps "just take the lock" from passing without a version check
  ([ADR 0003](decisions/0003-report-not-gatekeep.md)).

- `appends_wait_their_turn`: 12 callers each `POST /tickets/{id}/append` once,
  3 ms apart, with no retry. All 12 must get 200 (a caller may wait up to 30 s)
  and no appended text may be lost. A plain lock that answers 423 or 409 fails
  here, so the endpoint has to wait or be atomic. Besides pass or fail the test
  reports `append_order_inversions`: how many pairs ended up in the log in a
  different order from how they arrived (0 is perfect first-come-first-served; 33
  is what a random order gives). It is a metric, not a rule, and it is noisy
  because requests that start 3 ms apart do not arrive in a fixed order.

Each run records pass or fail, the failure messages, the agent's turn count and
the wall-clock seconds. Tokens are in the agent's own JSON output (`--keep`
leaves it in the work directory).

Two instances share one store so that an in-process lock (a `lock` statement or a
semaphore) cannot pass. The version-check arm uses a conditional `UPDATE ... WHERE
version = ?`, the SQLite form of the usual database approach. The first version of
this eval ran a single in-memory instance, where a plain lock was enough, so
those results are marked below.

## Scenario 2: a human, an agent and a job at once

Dibs is built for records that people, AI agents and background jobs edit at the
same time while none of them knows what the others are doing. The first scenario
checks writes; this one checks that situation (`--scenario mixed`, the app is
`app-mixed/`, the test is `hidden/mixed.py`).

The app gains a small contract: `POST /tickets/{id}/claim` ("I am working on
this"), `POST /tickets/{id}/release`, a `claim` field on `GET`, and 423 from
`PATCH` when another actor holds the ticket. Actors send `X-Dibs-Actor` and
`X-Dibs-Actor-Kind` (`human`, `autonomous` for an agent working alone, `code` for
a job) and each always talks to the same one of two instances.

The test plays one ticket:

1. The human claims it, reads it, and thinks for 2.5 seconds.
2. An agent and a job (on different instances) try to edit it all that time, and
   retry.
3. The human then saves with the version they read.

It fails if the agent or the job cannot see who is editing, if either edit lands
during the human's session, if the human's save is refused, or if any of the three
edits is missing in the end. The lock-column arm builds the claim as a table with
an expiry; the Dibs arm holds the key in Dibs. The version-check arm does not take
part, because it has no way to say "someone is working on this". Not covered yet:
a claimant that vanishes (the claim must free itself), which needs a clock the
test can control.

```
eval/agent-adoption/run.sh dibs --scenario mixed
eval/agent-adoption/run.sh lock-column --scenario mixed
eval/agent-adoption/run.sh dibs --scenario mixed --reference   # must pass
eval/agent-adoption/run.sh baseline --scenario mixed           # must fail
```

## Scenario 3: the holder vanishes

`--scenario vanish` (test `hidden/vanish.py`, same app as scenario 2). The human
claims a ticket and sends nothing for 12 seconds; the agent and the job (both on
instance 1) must stay out. Then instance 0 is killed without a release, and both
must get in within 10 seconds. A short fixed expiry fails the first half, a long one
fails the second, so a lock column needs a heartbeat from the owning instance. A
Dibs lease with a short window gets both from the lease itself. Both references pass,
the baseline fails.

## Run it

```
cargo build -p dibsd                      # for the dibs arm
eval/agent-adoption/run.sh dibs           # asks `claude -p` to do the task, then tests it
eval/agent-adoption/run.sh lock-column
eval/agent-adoption/run.sh version-check
```

Each run copies `app/` to a temporary directory, so runs never touch each other
or the repo. Repeat each arm at least 10 times (a loop around `run.sh`) and
compare the pass rate: one run says nothing. Agent runs spend tokens.

Check that the test itself is sound, with no agent involved:

```
eval/agent-adoption/run.sh baseline                    # must FAIL both tests
eval/agent-adoption/run.sh version-check --reference   # must pass
eval/agent-adoption/run.sh dibs --reference            # must pass
```

## What we have learned so far

- The test discriminates: the untouched app loses most of the 20 edits and
  accepts a stale write; both reference solutions pass.
- Building the test found a real adoption trap: callers that send no identity are
  all the actor `anonymous`, and Dibs does not make an actor wait for itself, so
  the first reference run lost updates behind a `WithDibs` line. The contract now
  says every client names itself, and `integrate.md` says so too. An agent that
  copies a client without an identity would hit the same thing, and the analyzer
  (DIBS001-003) cannot see it.
- On the mixed scenario both arms passed, and Dibs cost about three times as many
  turns and money (31 turns and $0.59 against 7 and $0.20). Two rough edges showed
  up while writing the Dibs reference: `StatusAsync` returns a JSON null element
  when nobody holds the key (easy to unwrap wrongly), and the ASP.NET middleware
  fails with a 500 and a protocol error when `X-Dibs-Actor-Kind` is not one of
  Dibs's four kinds, where a 400 naming the valid kinds would be easier to act on.
- The append check runs without a client-side retry, so it asks the arm to wait
  in line or be atomic. With the reference solutions, the Dibs queue ended up
  with 0 to 15 inversions in four runs and a SQLite write lock with 17 to 31, so
  the queue keeps the arrival order better, but the numbers overlap and need many
  more runs. A coding agent does not have to use the queue: the Dibs agent below
  governed only the PATCH route and made the append atomic in SQL, which also
  passes. So a pass here does not show that Dibs was used for waiting.
- Every arm passed its one run on the two-instance app, and Dibs cost about twice
  the turns and money of the others (20 turns and $0.31 against 9 and $0.12 to
  $0.17). One run each is an anecdote: there is no pass rate to report yet. The
  roadmap check ("Dibs at least as likely to pass first try, no more steps") is
  open until they are.

## Results

| Date | Release | Arm | Runs | Passed first try | Median turns | Notes |
|---|---|---|---|---|---|---|
| 2026-11-28 | 9bd4a31 | `kit` | 3 runs, 2 valid | 2 of 2 | 15, 18 | $0.28–0.30; no Dibs docs, only `dibs init`, `dibs scan` and `dibs lint`. One run was void (a port clash in the harness; `run.sh` now asks the OS for free ports). In the first valid run the agent could not run lint (a permission pattern in `run.sh`, since fixed); in the second it ran lint and it was clean. Neither run started the app, so the agent never tested it itself |
| 2026-11-22 | 368ec45 | `dibs`, vanish | 1 | 1 of 1 | 26 | $0.61 |
| 2026-11-22 | 368ec45 | `lock-column`, vanish | 1 | 1 of 1 | 15 | $0.30 |
| 2026-11-21 | faab80c | `dibs`, mixed | 1 | 1 of 1 | 31 | $0.59; the agent added an idle limit for abandoned claims unasked |
| 2026-11-21 | faab80c | `lock-column`, mixed | 1 | 1 of 1 | 7 | $0.20 |
| 2026-11-21 | ccc54e1 | `dibs` | 1 | 1 of 1 | 15 | $0.31, with the append check; 16 inversions; only PATCH was governed |
| 2026-11-21 | ccc54e1 | `lock-column` | 1 | 1 of 1 | 7 | $0.15, with the append check; 19 inversions |
| 2026-11-21 | ccc54e1 | `version-check` | 1 | 1 of 1 | 8 | $0.16, with the append check; 17 inversions |
| 2026-11-21 | ae969c3 | `dibs` | 1 | 1 of 1 | 20 | $0.31, two instances, SQLite |
| 2026-11-21 | ae969c3 | `lock-column` | 1 | 1 of 1 | 9 | $0.17, two instances; the agent also kept a version check |
| 2026-11-21 | ae969c3 | `version-check` | 1 | 1 of 1 | 9 | $0.12, two instances |
| 2026-11-21 | ae969c3 | `dibs` | 1 | 1 of 1 | 15 | $0.26, single in-memory instance (superseded) |
| 2026-11-21 | ae969c3 | `lock-column` | 1 | 1 of 1 | 8 | $0.12, single in-memory instance (superseded) |
| 2026-11-21 | ae969c3 | `version-check` | 1 | 1 of 1 | 5 | $0.08, single in-memory instance (superseded) |

Single runs, so they show the pipeline works and roughly what an integration costs, not a rate. The cost is Claude Code's own estimate of the agent's token use at API prices (what you pay if you use an API key; on a subscription it is usage). `run.sh` prints `cost_usd` from now on. Add a row per arm per release. A drop in the `dibs` row is a regression.
