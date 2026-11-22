# Dibs or a lock column?

Most apps start with a soft lock: a `locked_by` and `locked_until` column on the
record. For many apps that is the right answer. This page helps you decide in
five minutes, and shows how to move later without a rewrite.

Either way, keep your version check (`WHERE id=? AND row_version=?`, ETag /
`If-Match`). Neither a column nor Dibs makes a write correct; the version check
does ([ADR 0003](decisions/0003-report-not-gatekeep.md)).

## Stay with the column if all of these are true

- Only humans edit, and rarely two at once on the same record.
- When someone is blocked, "try again later" is an acceptable answer.
- Edits are short, or a stale lock expiring after a fixed time is fine.
- You do not need to show *who is waiting* or *how long it will take*.
- One database holds the lock and the record, and you do not mind a few extra
  writes per edit session (take, refresh, release).

A column is simple, has no new moving part, and survives with your database
backups. Do not add a service you do not need.

## Move to Dibs when any of these hurt

| Symptom with a column | What Dibs does |
|---|---|
| Agents or jobs retry in a loop against a held record and livelock | FIFO queue: they wait in order and are told when it is their turn |
| A human loses a long edit because a job or agent got there first | Order is decided by the queue, and the owner keeps the record while they work |
| "Locked" with no reason, and users do not know when to come back | Reads report owner, kind (human / agent / job), intent, lease end and queue depth |
| Stale locks: a crashed client holds a record until the timeout | Lease renewed by a heartbeat on one connection; it expires quickly when the client disappears |
| A short fix (a typo, a status flip) waits behind a long edit | Short-job cut-in on release, within a per-key budget |
| Lock writes load the main database | Locks live in memory in a separate service; the database sees only your real writes |
| Several apps or languages need the same rule | One server and a small wire protocol; SDKs share the semantics |
| You want a "who touched what" trail | Audit log of grants, releases, expiries and cut-ins |

## What you give up

- **A new service to run.** One static binary or a 3.6 MB container. Three nodes
  give you HA; a single node is fine to start ([deploy.md](deploy.md)).
- **State is in memory.** A single node snapshots to disk; a cluster replicates
  through Raft. Losing all nodes loses locks, never data, because your records
  stay in your database.
- **Fail closed.** If Dibs is unreachable, writes to governed records are
  refused by default, because the alternative is silent overlap. You can allow
  named actors to write anyway ([ADR 0009](decisions/0009-fail-open-per-actor.md)),
  and you can run in shadow mode to see what Dibs *would* have blocked before it
  blocks anything.
- **Auth is by shared secret.** `--auth-file` gives each client a name and key prefixes; there is no TLS yet, so keep the port on a private network.

## Try it without committing: shadow mode

Put Dibs beside your column first. In shadow mode your handlers run as before
and Dibs only counts what it would have refused or queued
([integrate.md](integrate.md), "Tune it"). If the counters stay near zero for a
few weeks, you did not need Dibs; if they do not, you have the numbers to decide.

## Migrating from a column

1. **Keep the column.** It still works and is your rollback.
2. **Start a server** and add Dibs in shadow mode on one endpoint
   ([integrate.md](integrate.md)). Watch `would_block` and `would_queue`.
3. **Enforce on that endpoint.** Take the Dibs hold first, and keep writing the
   column in the same request while you gain confidence.
4. **Switch reads.** Show owner and queue from Dibs instead of the column.
5. **Stop writing the column,** then drop it once nothing reads it.

Going back is the same steps in reverse, because the record, its version and
your version check never moved.

## Quick decision

- One human at a time, rare clashes, "try later" is fine: **column**.
- Agents or jobs in the mix, long edits, visible queues, or the lock table is
  hurting your database: **Dibs**.
- Not sure: **shadow mode** for a few weeks.
