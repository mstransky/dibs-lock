# Dibs for AI agents

Agents are slow, parallel and forgetful, which is the worst mix for shared records: two agents (or an agent and a
person) read the same record, think for seconds, and the later write erases the earlier one. Dibs gives such callers
an owner and a first-come queue per record, so the second one waits instead of overwriting.

## See it in a minute

[`examples/two-agents-python`](../examples/two-agents-python/) runs two simulated agents against one record, first
without and then with Dibs. No LLM is needed.

## Add it to an agent's tools

Wrap the step that changes a record, not the whole conversation:

```python
import dibs_lock as dibs
dibs.connect("127.0.0.1:7878")

with dibs.hold(f"ticket/{ticket_id}", actor="triage-agent") as lease:
    version = update_ticket(ticket_id, changes, expected_version)   # your write, with your own version check
    lease.report(version)
```

The caller waits in line if someone else has the record, and the hold is released when the block ends. Pass
`queue=False` to get an error naming the current owner instead of waiting, which suits an agent that can do other work
meanwhile. Other languages: [sdks.md](sdks.md).

## What to tell the agent

- A "busy" answer names the owner and the queue depth. It is information, not a failure: wait, or work on something else.
- Keep the version check in your write. Dibs says who should be working; it does not make an edit correct
  ([ADR 0003](decisions/0003-report-not-gatekeep.md)).
- Holds end on their own if the agent crashes, so a dead agent does not block the record for long.
- For a task that outlasts a lease, the agent can `lease.reserve(seconds)` (needs `+reserve`). It is capped by the server,
  waiters see the time left, and the agent must still `release` it ([example](../examples/offline-reservation-python/)).
- A waiting agent can `request_turn(key, token, reason=...)` when its task is urgent, and an owning agent should watch
  for `turn_requested` and either `delegate` to the asker or `decline_turn(..., note=...)`. Silence is allowed: the
  request lapses. Only an administrator (`+break`) can end someone else's hold.

## What this is not

- **No MCP server.** Dibs does not ship one and does not claim to integrate with agent frameworks beyond its SDKs
  ([ADR 0007](decisions/0007-utcp-manual-over-cli.md) explains why: a CLI-based tool manual instead).
- **Not shown to make agents better.** Our own adoption eval found that an agent given Dibs spent about two to three
  times as many turns as one given a version check, and all arms passed their one run each. Dibs fits when several
  actors share records and waiting is normal, not as a way to make an agent smarter ([agent-eval.md](agent-eval.md)).
- **Young software.** No production use and no external security review yet.
