# Dibs

**Who owns this record right now, who is waiting, and in what order** — for
systems where humans, AI agents and background jobs edit the same data.

Dibs is a small, fast, in-memory coordination service. An actor *calls dibs*
on a record key: it either becomes the **owner** (a renewable lease) or joins
a **FIFO queue**. When the owner finishes, the next waiter is granted the key
and told so over the same connection. Short jobs may **cut in** on release,
within a per-key budget. An owner may **delegate** to a waiter and get the
key back automatically.

Dibs does **not** decide whether a write is correct. Your write path keeps its
optimistic version check (`rowVersion` / ETag / `If-Match`) — that is the
correctness guarantee. Dibs orders the work so humans don't lose their edit
to a race, and agents don't livelock retrying each other.

## Why use Dibs

Dibs is not the fastest lock, and it does not claim to be. For holds that last
seconds to minutes, a Redis lock, a Postgres advisory lock and Dibs are all fast
enough. You choose Dibs for what it does around the lock:

- **A fair queue is built in.** First come, first served, with urgency, aging
  and a budget for short jobs to cut in. Every jump is explained.
- **Everyone sees what is happening.** Presence, your place in line, and a push
  when the record is free, with catch-up after a dropped connection.
- **An honest safety model.** Advisory and fail-closed. Your version check stays
  mandatory, so an outage or a bypass costs a retry, never corrupt data.
- **Small to run and to adopt.** One static binary of about 4 MB, a three-node
  Raft cluster at about 40 MB per node, TLS, auth and metrics included, one line
  per endpoint in .NET, Java, Python and TypeScript.

On three 2-vCPU cloud servers a durable hold costs about 2-3 ms per call, and
the cluster handles 12,000-14,500 acquire-and-release cycles a second
(see [docs/performance.md](docs/performance.md), about ±30% between runs).

**Not the right choice** for one app on Postgres with low contention (use a
lock column), for locks that must guarantee correctness (use a transaction or a
fencing token), or for high-rate locking of a single key (about 150 hand-offs a
second durable). Dibs is young: no production use, external security review or
multi-day chaos run yet.

## Why not X?

Each piece exists elsewhere; the combination does not (survey 2026-10):

| | Lease | FIFO queue | Push to waiters | Short-job cut-in | Humans + agents | HA | Standalone |
|---|---|---|---|---|---|---|---|
| ZooKeeper / Curator mutex | ✓ | ✓ | watch | – | – | ✓ | heavy |
| etcd concurrency mutex | ✓ | ✓ | watch | – | – | ✓ | ✓ |
| Ably Spaces locks | presence | – | ✓ | – | humans | SaaS | SaaS |
| Directus / Payload / WordPress locks | ✓ | – | some | – | humans | – | embedded |
| LockServiceCentral, RDLM | ✓ | –/wait | – | – | – | some | ✓ |
| agenthub, Airlock (MCP) | ✓ | ✓/wait | some | – | agents | – | ✓ |
| **Dibs** | ✓ | ✓ | ✓ | ✓ | ✓ | planned (Raft) | ✓ |

See [docs/prior-art.md](docs/prior-art.md). Already have a `locked_by` column?
[Dibs or a lock column?](docs/vs-soft-lock.md) helps you decide.

## Status

Milestone 1 — **core + single node**. Working and tested:

- `crates/dibs-core` — deterministic state machine (`apply(command, now)`),
  16 unit tests. No I/O, no clock: ready to be a Raft state machine.
- `crates/dibsd` — TCP server, newline-delimited JSON, in-memory state,
  atomic snapshot to disk. Release binary ≈ 650 KB.

Next: Raft HA, more of the client SDKs (.NET, Java, Python, TypeScript exist), benchmarks —
see [docs/roadmap.md](docs/roadmap.md).

## Try it

One command, with a container (see [docs/deploy.md](docs/deploy.md)):

```sh
docker build -t dibs . && docker run -d --name dibs -p 7878:7878 -v dibs-data:/data dibs
docker exec dibs dibs ping
```

Or from source:

```sh
cargo run --release -p dibsd -- --listen 127.0.0.1:7878 --data ./data
```

```text
→ {"id":1,"op":"acquire","key":"title/42","actor":{"id":"alice","kind":"human"},"window_ms":30000}
← {"id":1,"result":"owner","token":1,"expires_at":1761314000000}
→ {"id":2,"op":"release","key":"title/42","token":1,"change":{"version":"v8","fields":["name"]},"idempotency_key":"w-77"}
← {"id":2,"result":"ok"}
```

Using it from TypeScript, Python, Java or C#: [docs/sdks.md](docs/sdks.md). Full wire format:
[docs/protocol.md](docs/protocol.md). Model and rules: [docs/design.md](docs/design.md).

## Origin

The idea came about while I was building a system for OSA, where humans and AI
agents edit the same records. Dibs is a separate, generic component, and none
of that system's code or data is part of it.

## License

Apache-2.0. See [LICENSE](LICENSE). Anyone may use, change and redistribute it, commercially too, as long as they keep the
licence text and say what they changed. See [CONTRIBUTING.md](CONTRIBUTING.md) and the [code of conduct](CODE_OF_CONDUCT.md).
