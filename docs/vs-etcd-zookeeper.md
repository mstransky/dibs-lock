# Dibs or etcd / ZooKeeper?

etcd and ZooKeeper are mature, replicated stores with lock recipes that already give you a lease, a fair order and high
availability. If you run one of them and a lock recipe covers your case, use it. Dibs is not a replacement for them.
Their behaviour is as documented by their projects; check the linked pages before you rely on a detail.

Either way, keep your version check (`WHERE id=? AND row_version=?`, ETag / `If-Match`). Neither their locks nor Dibs
make a write correct; the version check does ([ADR 0003](decisions/0003-report-not-gatekeep.md)).

## Stay with etcd or ZooKeeper if all of these are true

- You already operate the cluster, and your teams know it.
- You only need an ordered mutex, not a view of who holds what and who is waiting.
- The lock recipe exists in your language (for example [etcd's `concurrency` package](https://pkg.go.dev/go.etcd.io/etcd/client/v3/concurrency)
  or [ZooKeeper's lock recipe](https://zookeeper.apache.org/doc/current/recipes.html#sc_recipes_Locks), which Apache Curator provides for Java).
- Waiters are fine finding out they hold the lock by watching a key.

These systems give you a session or lease, a first-come order and replication, and they have far more production time
behind them than Dibs.

## Move to Dibs when any of these hurt

| Symptom with a general lock recipe | What Dibs does |
|---|---|
| The lock says "taken" but not by whom, as what, or for how long | Reads report the owner, its kind (human, agent, job), the lease end and the queue depth |
| You want presence: who is looking at a record, not only who is editing it | Viewers with a lease, and field-level change events |
| A short fix waits behind a long edit | Short-job cut-in on release, within a per-key budget; urgency and aging in the queue |
| Callers need an explanation ("why am I third?", "who jumped ahead?") | Every reorder is explained in the reply and in the event |
| You do not want each service to write its own recipe and error handling | One protocol and one-line guards in .NET, Java, Python and TypeScript |

## What you give up

- **Maturity and ecosystem.** Dibs is young: no production use and no external security review yet, and a maintainer team of one.
- **A second coordination system** if you already have etcd or ZooKeeper. Weigh that against the table above.
- **Generality.** etcd and ZooKeeper store configuration, elect leaders and more. Dibs only does ownership and queues for
  records, so it does less.

## Operations, honestly

Both options need a small cluster to be highly available (three nodes survive one failure). Dibs is one static binary,
and a three-node cluster is documented in [deploy.md](deploy.md) and measured in [performance.md](performance.md). But
etcd is also a single binary, so do not choose Dibs for operational weight alone. Choose it for what it reports and
orders around the lock.

## Try it without committing

Run Dibs in shadow mode beside your existing lock: your handlers behave as before and Dibs only counts what it would
have queued or refused ([integrate.md](integrate.md), "Tune it").
