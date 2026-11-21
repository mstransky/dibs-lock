# Agent adoption eval

Does a fresh coding agent make an app's concurrent edits safe more reliably with
Dibs than with the usual alternatives? This is a repeatable benchmark for that
question. It lives in `eval/agent-adoption/`.

## What is measured

The same small app (`app/`, an ASP.NET API holding tickets in memory with a
lost-update bug) and the same task (`prompts/common.md`: "make concurrent edits
safe", with a fixed HTTP contract) are given to a fresh agent three times, once
per approach:

| Arm | Extra prompt | What the agent is told to use |
|---|---|---|
| `dibs` | `prompts/dibs.md` | a running `dibsd`, the .NET SDK and `docs/integrate.md` |
| `lock-column` | `prompts/lock-column.md` | an advisory `locked_by` / `locked_until` column |
| `version-check` | `prompts/version-check.md` | an optimistic version check applied atomically |

A hidden test (`hidden/test.py`, the agent never sees it) then runs against the
result:

- `concurrent_edits_are_not_lost`: 20 clients each set a different field on one
  ticket at once, retrying on 409, 412, 423, 428 and 503. Every edit acknowledged
  with 200 must be in the final ticket, and all 20 must eventually succeed.
- `stale_write_is_refused`: a write with an old `If-Match` must get 409 or 412.
  This keeps "just take the lock" from passing without a version check
  ([ADR 0003](decisions/0003-report-not-gatekeep.md)).

Each run records pass or fail, the failure messages, the agent's turn count and
the wall-clock seconds. Tokens are in the agent's own JSON output (`--keep`
leaves it in the work directory).

The version-check arm stands in for `SELECT ... FOR UPDATE`: the store is in
memory, so there is no database to lock rows in. If you want the real thing,
swap the app's store for a database and keep the contract and the hidden test.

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
- Only one trial per arm has run (below), so there is no pass rate to report. The
  roadmap check ("Dibs at least as likely to pass first try, no more steps") is
  open until they are.

## Results

| Date | Release | Arm | Runs | Passed first try | Median turns | Notes |
|---|---|---|---|---|---|---|
| 2026-11-21 | ae969c3 | `dibs` | 1 | 1 of 1 | 15 | $0.26; 5.4k output tokens; read the SDK and docs |
| 2026-11-21 | ae969c3 | `lock-column` | 1 | 1 of 1 | 8 | $0.12; 3.3k output tokens |
| 2026-11-21 | ae969c3 | `version-check` | 1 | 1 of 1 | 5 | $0.08; 1.8k output tokens |

Single runs, so they show the pipeline works and roughly what an integration costs, not a rate. The cost is Claude Code's own estimate of the agent's token use at API prices (what you pay if you use an API key; on a subscription it is usage). `run.sh` prints `cost_usd` from now on. Add a row per arm per release. A drop in the `dibs` row is a regression.
