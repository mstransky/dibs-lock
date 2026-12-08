# Dibs

**Who owns this record right now, who is waiting and in what order, and did it change while I was watching** — for
systems where humans, AI agents and background jobs edit the same data.

<p align="center"><a href="https://gitlab.com/mstransky/dibs-lock/-/pipelines"><img src="https://gitlab.com/mstransky/dibs-lock/badges/main/pipeline.svg" alt="Pipeline status"></a> <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="License: Apache-2.0"></a> <a href="https://mstransky.gitlab.io/dibs-lock/"><img src="https://img.shields.io/badge/docs-gitlab%20pages-informational" alt="Documentation"></a></p>
<p align="center"><img src="docs/img/how-dibs-works.svg" alt="Animation: Ana owns a record, an agent and a nightly job queue behind her, Ana finishes and the agent becomes the owner" width="800"></p>
<p align="center"><img src="docs/img/demo.svg" alt="Terminal recording: one caller takes a record, a second is told it is busy and by whom; two agents editing one record lose an edit without Dibs and keep both with it" width="800"></p>
<p align="center"><sub>Prefer a story? <a href="https://mstransky.gitlab.io/dibs-lock/a-day-with-dibs.html">A day with Dibs</a> follows one record through a day, in a simple, an advanced, an offline-work, a request-for-turn and an administrator-break version.</sub></p>
<p align="center"><sub>Real output from the commands in the <a href="docs/quickstart.md">quick start</a> (<code>scripts/make-demo-svg.py</code> regenerates it).</sub></p>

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
- **An honest safety model.** Fail-closed, and never the last word on correctness. Your version
  check stays mandatory, so an outage or a bypass costs a retry, never a silent overwrite, as long as every write path carries the check.
- **Offline work, when you want it (0.3).** An opt-in reservation keeps a key for someone who is away, with a server cap
  and a visible time left. Without it, nothing changes: the one-line guard is as before.
- **Ask for a turn, when you need one (0.4).** A waiter can ask the owner to go first, with a reason. The owner accepts
  (`delegate`), declines with a note, or stays silent and the request lapses. Administrators see open requests and can
  `break` any hold and name who is next. Dibs never breaks on its own.
- **Small to run and to adopt.** One static binary of about 4 MB, a three-node
  Raft cluster at about 40 MB per node, TLS, auth and metrics included, one line
  per endpoint in .NET, Java, Python and TypeScript.

On three 2-vCPU cloud servers a durable hold costs about 2-3 ms per call, and
the cluster handles 12,000-14,500 acquire-and-release cycles a second
(see [docs/performance.md](docs/performance.md), about ±30% between runs).

**Not the right choice** for one app on Postgres with low contention (use a
lock column), for locks that must guarantee correctness (use a transaction or a
fencing token), or for high-rate locking of a single key (about 150 hand-offs a
second durable). Dibs is young: no production use and no external security review yet; the longest chaos run is 24 hours on a laptop.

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
| **Dibs** | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ (Raft, 3 nodes) | ✓ |

See [docs/prior-art.md](docs/prior-art.md). Already have a `locked_by` column?
[Dibs or a lock column?](docs/vs-soft-lock.md) helps you decide; [Dibs and the alternatives](docs/compare.md) covers Redis, Postgres advisory locks and etcd/ZooKeeper. Building with AI agents? See [docs/for-agents.md](docs/for-agents.md).

## Status

Young: feature-complete for the first release, not yet used in production.

- `crates/dibs-core`: the deterministic state machine, no I/O and no clock.
- `crates/dibsd`: the server (TCP, newline-delimited JSON, TLS, auth, metrics),
  a single node or a three-node Raft cluster. Release binary about 4 MB.
- SDKs for .NET, Java, Python and TypeScript, and the `dibs` CLI.
- Tested with a randomized model, fault injection (partitions, disk faults,
  kills) and a Jepsen-style checker. Measured on a laptop and on three real
  servers: [docs/performance.md](docs/performance.md).

Not done yet: an external security review, a chaos run longer than 24 hours and a public
launch (0.4.0 is on the registries). See [docs/roadmap.md](docs/roadmap.md).

## Add it to your code

One line on the function that writes the record. Your own version check stays exactly where it is.

```python
import dibs_lock as dibs
dibs.connect("127.0.0.1:7878")

@dibs.held("order/{order_id}")           # <- the only new line: wait in line, hold the record, release on return
def save_order(order_id, changes, expected_version):
    ...                                  # your write, with your own version check (ADR 0003)
```

No handler to edit? Guard the routes instead: `app = DibsASGI(app, [("PUT", "/orders/{id}", "order/{id}")])`
(FastAPI, Flask, Django and any ASGI or WSGI app). A caller that finds the record taken gets `423` with the owner's
name and `Retry-After`, or waits in line. The same one line exists in TypeScript, Java and C#
([docs/sdks.md](docs/sdks.md)), and `dibs scan` finds the write paths in your code that could use it.

## Status: what is missing, and what comes before going public

Dibs is young and maintained by one person (replies within about a week). What is proven, and what is not:

**Missing or open**
- No production use yet, and no external security review (we will ask for one before a public release).
- No chaos run longer than 24 hours. Two 24-hour runs on a laptop: the first ended with one "two owners" violation that
  is not explained, the rerun passed with 30 million cycles and 1,312 kills ([performance.md](docs/performance.md)).
- The `v0.4.0` tag pipeline built the binaries and the container image and published the packages (PyPI, npm, NuGet, and Java in the GitLab registry). The release job that attaches the binaries to the release page has not run yet.
- Not measured yet: open loop at tens of thousands of requests a second, and a leader kill with a client that follows the hint.
- A benchmark baseline from a fixed runner. (Metrics for fail-closed time and snapshot age exist; Dibs does not count version conflicts because your database makes that check.)

**Before going public**
1. Watch the release job on the next tag (it attaches the binaries to the release page).
2. External security review and the multi-day chaos run.
3. Check every command in the docs on a clean machine.
4. Final registry names, GitLab project description, Pages and pipeline schedules.
5. Then the mirror, registries and launch posts, with numbers quoted with their hardware and spread.

The full list is in [docs/roadmap.md](docs/roadmap.md).

## Try it

New here? The [5-minute quick start](docs/quickstart.md) walks through it. One command, with a container (see [docs/deploy.md](docs/deploy.md)):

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

The idea came about while I was building a system for a collective rights management organization, where humans and AI agents edit the same records. Dibs is a separate, generic component, and none
of that system's code or data is part of it.

## License

Apache-2.0. See [LICENSE](LICENSE). Anyone may use, change and redistribute it, commercially too, as long as they keep the
licence text and say what they changed. See [CONTRIBUTING.md](CONTRIBUTING.md), the [code of conduct](CODE_OF_CONDUCT.md), the [changelog](CHANGELOG.md) and the [security policy](SECURITY.md).
