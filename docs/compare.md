# Dibs and the alternatives

Pick the simplest thing that works. Each page says what the other option does well, when to stay with it, and what Dibs
adds. All of them keep the same rule: your write keeps its version check ([ADR 0003](decisions/0003-report-not-gatekeep.md)).

| You have | Stay with it when | Read |
|---|---|---|
| A `locked_by` / `locked_until` column | Rare conflicts, humans only, "try later" is fine | [vs-soft-lock.md](vs-soft-lock.md) |
| Redis | You only need one at a time, and a retry is harmless | [vs-redis-lock.md](vs-redis-lock.md) |
| Postgres, one app | A transaction-sized lock is enough | [vs-postgres-advisory.md](vs-postgres-advisory.md) |
| etcd or ZooKeeper | You run it already, and a lock recipe covers it | [vs-etcd-zookeeper.md](vs-etcd-zookeeper.md) |
| Something else, or a survey | | [prior-art.md](prior-art.md) |

Dibs fits when **humans, AI agents and jobs share records**, waiting is normal, and people need to see who is working and
who is next. If that is not your situation, the options above are simpler.
