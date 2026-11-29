# Dibs or a Postgres advisory lock?

If one application writes to one Postgres database and the locking is rare, advisory locks cost you nothing to add.
Start there. Postgres behaviour is as documented by the Postgres project; check the linked pages before you rely on
a detail.

Either way, keep your version check (`WHERE id=? AND row_version=?`, ETag / `If-Match`). Neither an advisory lock nor
Dibs makes a write correct; the version check does ([ADR 0003](decisions/0003-report-not-gatekeep.md)).

## Stay with advisory locks if all of these are true

- One database holds both the lock and the data, and every writer connects to it.
- A transaction-level lock (`pg_advisory_xact_lock`) fits: you lock, write and commit in one transaction.
- A blocked caller can simply wait for the database, or give up with `pg_try_advisory_lock`.
- Nobody needs to see who holds a record or how long the wait will be.

They are part of the database you already run, and they are released when the transaction or session ends, so a crashed
client cannot forget one ([explicit locking, advisory locks](https://www.postgresql.org/docs/current/explicit-locking.html#ADVISORY-LOCKS)).

## Move to Dibs when any of these hurt

| Symptom with advisory locks | What Dibs does |
|---|---|
| The hold must outlive one transaction (a person editing for minutes, an agent working in steps) | A lease renewed on one connection, independent of any database transaction or session |
| A session-level lock is lost or leaks behind a connection pool in transaction mode | The lock is not tied to a database connection |
| The lock is only a number, and `pg_locks` shows a process id rather than a person or an agent | Reads report the owner, its kind, the lease end and the queue depth |
| `pg_try_advisory_lock` in a retry loop makes agents and jobs livelock | A queue: waiters are told when it is their turn |
| Several services, some not on Postgres, need the same rule | One server and a small protocol; the lock does not live in a database |
| Lock traffic loads the main database | Locks live in memory in a separate service |

## What you give up

- **A new service to run** ([deploy.md](deploy.md)).
- **Transactional release.** An advisory lock ends with the transaction or session. A Dibs lease ends on release or when
  it lapses, so a crashed client holds a record for up to one window.
- **Maturity.** Postgres is very well tested. Dibs is young: no production use and no external security review yet.
- **Two systems to keep in step.** Dibs and your database are separate; this is why the version check at the database
  stays mandatory.

## Visibility, honestly

Postgres does show advisory locks and the sessions waiting for them in the [`pg_locks` view](https://www.postgresql.org/docs/current/view-pg-locks.html).
What it does not carry is who the caller is in your terms (a person, an agent, a job), why they hold it, or where a
waiter stands in the line. If you never need those, you do not need Dibs.

## Try it without committing

Run Dibs in shadow mode beside your advisory lock: your handlers behave as before and Dibs only counts what it would
have queued or refused ([integrate.md](integrate.md), "Tune it").
