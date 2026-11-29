# Dibs or a Redis lock?

If you already run Redis and you need mutual exclusion for a few seconds, a Redis lock is usually the right answer.
This page helps you see when it stops being enough. Details of Redis and its libraries are as documented by their
authors; check the linked pages before you rely on one.

Either way, keep your version check (`WHERE id=? AND row_version=?`, ETag / `If-Match`). Neither a Redis lock nor Dibs
makes a write correct; the version check does ([ADR 0003](decisions/0003-report-not-gatekeep.md)).

## Stay with Redis if all of these are true

- You only need "one at a time", not "in what order" or "who is next".
- A caller that finds the lock taken can fail or retry later without harm.
- Holds are short, and a lock that expires on its own is fine.
- You already operate Redis, and nobody needs to see who holds a record or who waits.

`SET key value NX PX <ms>` plus a safe release (compare the value, then delete) is two commands and no new service
([Redis documentation on distributed locks](https://redis.io/docs/latest/develop/clients/patterns/distributed-locks/)).

## Move to Dibs when any of these hurt

| Symptom with a Redis lock | What Dibs does |
|---|---|
| Waiters poll or sleep and retry, and an unlucky caller starves | A first-come-first-served queue: waiters are told, over the same connection, when it is their turn |
| "Locked" with no reason | Reads report the owner, its kind (human, agent, job), the lease end and the queue depth |
| A person's long edit loses to a job that retried more often | Order comes from the queue; the owner keeps the record while it renews |
| A short fix waits behind a long edit | Short-job cut-in on release, within a per-key budget |
| Each service builds its own lock-and-retry code | One protocol and one-line guards in .NET, Java, Python and TypeScript |

## What you give up

- **Another service to run.** One static binary, or a three-node Raft cluster ([deploy.md](deploy.md)). If Redis is
  already there and the table above does not hurt, that is a reason to stay.
- **Maturity.** Redis and its client libraries have years of use. Dibs is young: no production use and no external
  security review yet.
- **Generality.** Dibs only does ownership and queues for named records. It is not a cache, a store or a message bus.

## About the safety debate

A lock with a lease can expire while its holder is paused, and a second holder then writes at the same time. This is
the heart of the long discussion about Redlock ([Martin Kleppmann's "How to do distributed locking"](https://martin.kleppmann.com/2016/02/08/how-to-do-distributed-locking.html)
and the replies to it). The usual remedy is a fencing token or a version check at the database. Dibs does not claim to
solve this for you: the lease says who should be working, and your write is still checked against the record's
version ([design.md](design.md) and ADR 0003).

## Fair locks in Redis libraries

Some client libraries add a fair lock on top of Redis (for example Redisson's `RFairLock` for Java). If one of those
gives you the order you need on your stack, it is a good option. Check what it gives you for visibility (who holds it,
who waits) and for other languages.

## Try it without committing

Run Dibs in shadow mode beside your Redis lock: your handlers behave as before and Dibs only counts what it would have
queued or refused ([integrate.md](integrate.md), "Tune it").
