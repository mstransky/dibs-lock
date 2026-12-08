# Quick start (5 minutes)

You will start a server, see two callers contend for one record, and guard one function in your own code.
Dibs orders the work; your database's version check still decides whether a write is correct
([ADR 0003](decisions/0003-report-not-gatekeep.md)).

## 1. Start a server

Pick one.

**Docker, built from this repository** (no Rust needed):

```sh
git clone https://gitlab.com/mstransky/dibs-lock.git && cd dibs-lock
docker build -t dibs .
docker run -d --name dibs -p 7878:7878 -v dibs-data:/data dibs
```

**A release binary:** download `dibsd` and `dibs` from the project's [releases](https://gitlab.com/mstransky/dibs-lock/-/releases) (binaries are attached from the release after 0.4.0; until then build from source), then
`dibsd --dev --listen 127.0.0.1:7878`.

**From source:** build both programs once with `cargo build --release -p dibsd -p dibs-cli`. The server is
`target/release/dibsd` and the command-line client is `target/release/dibs` (`.exe` on Windows). Start the server
with `target/release/dibsd --dev --listen 127.0.0.1:7878`.

`--dev` is an in-memory test server (a random port unless you pass `--listen`). It is for trying things out. For a real service see [deploy.md](deploy.md) (single node, a three-node cluster,
TLS and auth).

## 2. See the queue

`dibs` is the command-line client. With Docker it is inside the image: `docker exec dibs dibs ...`. Built from source it
is `target/release/dibs` (put that folder on your PATH, or type the path). It talks to `127.0.0.1:7878` unless you pass
`--addr HOST:PORT` or set `DIBS_ADDR`. No server yet? `dibs dev` starts a throwaway one.

```sh
dibs ping                                                            # ok now=...
dibs acquire order/42 --actor ana --kind human --no-wait             # owner ... token=1
dibs acquire order/42 --actor agent-1 --kind autonomous --no-wait    # busy (exit code 4): owner ana, queue_depth=0
dibs status order/42                                                 # order/42: held by ana (human), token 1, lease ends in ... ms
```

A plain `acquire` does not renew, so its lease lapses after the CLI's default window of 30 s (`--window MS`):
run the three commands within that time, or use `--hold`. Without `--no-wait` the second caller would wait in line and be told when it is its turn. `--hold -- COMMAND` runs a
command while owning the record and keeps the lease alive.

## 3. Guard your code: one line

Python (standard library only; `pip install dibs-lock`):

```python
import dibs_lock as dibs
dibs.connect("127.0.0.1:7878")

@dibs.held("order/{order_id}")
def save_order(order_id, changes, expected_version):
    ...   # your write, with your own version check
```

The same in other languages: [.NET, Java and TypeScript](sdks.md). Web frameworks get a route guard instead of a
decorator ([integrate.md](integrate.md)).

## 4. See it work

Run the [two-agent demo](../examples/two-agents-python/): without Dibs one edit is lost, with Dibs both survive. For the
full picture with a browser, run [hello-dibs](../examples/hello-dibs-dotnet/).

## 5. Optional: keep a key while you are away

A lease lapses without heartbeats. For work done offline (a train, a long agent task) turn the lease into a reservation:
`lease.reserve(8 * 3600)`, keep the `key` and `token`, and later `extend` and `release` them. Waiters see the time left.
It is opt-in and the server caps it. Try [offline-reservation-python](../examples/offline-reservation-python/), or
`dibs reserve KEY TOKEN --duration-ms 3600000` from the shell ([ADR 0012](decisions/0012-offline-reservations.md)).

## 6. Optional: ask the owner for a turn

If you are waiting and need the record sooner, ask: `dibs request KEY TOKEN --reason "release at five"` (your own token,
from `dibs status KEY`). The owner accepts with `dibs delegate` or declines with `dibs decline KEY OWNER_TOKEN --to TOKEN --note "after lunch"`;
a silent owner lets the request lapse after 10 minutes. In code it is `requestTurn` / `request_turn` / `RequestTurnAsync`
([ADR 0013](decisions/0013-request-for-turn.md)); a complete run is [request-turn-python](../examples/request-turn-python/).

## Before you rely on it

- Run **shadow mode** first: your handlers behave as before and Dibs counts what it would have queued or refused
  ([integrate.md](integrate.md), "Tune it").
- Dibs is young: no production use and no external security review yet. Read [vs-soft-lock.md](vs-soft-lock.md) to
  check you need it at all, and [compare.md](compare.md) for the alternatives.
