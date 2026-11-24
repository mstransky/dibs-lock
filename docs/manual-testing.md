# Manual testing

A hands-on smoke test for a human who wants to see Dibs behave. It is not a
substitute for the automated levels in [testing.md](testing.md) (core tests,
conformance fixtures, app tests). Each scenario names the design rule it
exercises ([design.md](design.md)) and what you should see.

Allow 15 minutes for the whole page. Each scenario stands alone.

## Setup

Build once, then open three terminals (A, B, C) in the repo root.

```powershell
cargo build -p dibsd -p dibs-cli
```

Terminal A, the server. `--dev` picks a free port and keeps nothing on disk:

```powershell
target\debug\dibsd.exe --dev
# dibsd: listening on 127.0.0.1:PORT
```

Terminals B and C, the client. Point it at that port:

```powershell
$env:DIBS_ADDR = "127.0.0.1:PORT"
Set-Alias dibs target\debug\dibs.exe
dibs ping
```

Bash: `export DIBS_ADDR=127.0.0.1:PORT; alias dibs=target/debug/dibs`.

Use a fresh key per scenario (`t1/a`, `t2/a`, ...) so earlier runs don't leak
into later ones. Add `--json` to any command to see the raw reply.

Pass criteria for the whole page: every "Expect" line holds, and dibsd logs no
panic.

## 1. Single owner, FIFO queue

1. B: `dibs acquire t1/a --actor alice --window 60000`. Expect: granted, a token is printed. Note it as `TA`.
2. C: `dibs acquire t1/a --actor bob --window 60000`. Expect: *not* granted; you are queued at position 1 (the reply says who owns it).
3. B: `dibs status t1/a`. Expect: owner alice, bob waiting.
4. B: `dibs release t1/a TA`.
5. C: `dibs status t1/a`. Expect: bob is now the owner, queue empty.

Rule exercised: one owner per key, FIFO grant on release.

## 2. Waiting acquire

1. B: `dibs acquire t2/a --actor alice --window 60000` (token `TA`).
2. C: `dibs acquire t2/a --actor bob --wait --wait-timeout 30000`. Expect: it blocks.
3. B: `dibs release t2/a TA`. Expect: C unblocks with a grant, exit code 0.
4. Repeat steps 1-2 but let the timeout pass without releasing. Expect: C exits with code 75 and `dibs status t2/a` shows bob is no longer queued.

## 3. Lease expiry

1. B: `dibs acquire t3/a --actor alice --window 3000`.
2. C: `dibs acquire t3/a --actor bob --wait`. Expect: it blocks.
3. Do nothing for ~3 s. Expect: alice's lease expires and C is granted without anyone releasing.
4. B: `dibs renew t3/a <alice's token>`. Expect: an error (token no longer valid). A stale holder cannot act.

Rule exercised: leases end on their own; a dead holder never blocks the queue.

## 4. Renewal keeps ownership

1. B: `dibs acquire t4/a --actor alice --window 3000`.
2. Every 2 s for 10 s: `dibs renew t4/a <token>`. Expect: ok each time.
3. `dibs status t4/a`. Expect: still alice.

## 5. `--hold` runs a command under the lock

1. B: `dibs acquire t5/a --hold --actor alice -- powershell -c "Write-Host key=$env:DIBS_KEY token=$env:DIBS_TOKEN; Start-Sleep 20"`. Expect: key and token printed (token is the fencing token), lease renewed in the background.
2. C, while it sleeps: `dibs status t5/a`. Expect: alice owns it. A longer sleep than the window proves auto-renew.
3. Let it finish. Expect: exit code 0 and `dibs status t5/a` shows idle.
4. Kill the lock out from under it: start the same hold, stop dibsd (A, Ctrl+C) mid-sleep. Expect: exit code 70 or 3, never a silent success.

## 6. Watch and resume

1. B: `dibs watch t6/a`. Leave it running.
2. C: acquire and release the key with a change: `dibs acquire t6/a --actor bob`, then `dibs release t6/a <token> --version 1 --fields title`. Expect: B prints the acquire, grant and `changed` events live.
3. Stop the watch (Ctrl+C). In C, do three more acquire/release cycles with versions 2, 3, 4.
4. B: `dibs watch t6/a --since <seq of last event you saw>`. Expect: exactly the three missed `changed` events in order, then it keeps streaming.
5. B: `dibs watch t6/a --since 0` after many changes beyond the log length. Expect: a `gap` instead of a partial replay.

## 7. Observers (read presence)

1. B: `dibs observe t7/a --actor carol --fields title` (stays and renews).
2. C: `dibs acquire t7/a --actor bob`. Expect: B is not queued and not blocked.
3. C: `dibs status t7/a`. Expect: bob owns, carol listed as viewer.
4. C: release with `--fields title`, then again with `--fields body`. Expect: B sees `changed` for the first, not the second.
5. Stop B. Expect: the viewer disappears from `status` after its window or on `leave`.

## 8. Urgency and priority

1. B: acquire `t8/a` as alice (long window).
2. C: queue bob normally, then queue dave with `--urgency high`.
3. Release alice. Expect: dave is granted before bob (see [ADR 0006](decisions/0006-urgency-and-aging.md)); `status` explains the reorder (`why` / `bypassed_by`).

## 9. Idempotent release and `outcome`

1. Acquire `t9/a`, then release with `--idempotency-key K1 --version 1`.
2. Release again with the same key. Expect: an idempotent ok, not an error.
3. `dibs outcome K1`. Expect: the recorded result.

## 10. Persistence (not `--dev`)

1. A: stop dibsd. Start it with a data dir: `target\debug\dibsd.exe --data .\tmp-data --snapshot-ms 1000`.
2. Acquire `t10/a` with a long window, wait 2 s, kill dibsd hard (`Stop-Process`).
3. Start it again with the same `--data`. Expect: `dibs status t10/a` shows the state the last snapshot held. Anything newer than the last snapshot is gone; that is the documented single-node trade-off ([ADR 0002](decisions/0002-in-memory-state-raft-ha.md)).
4. Damage `tmp-data\dibs.snapshot.json` (cut it in half) and start again. Expect: exit code 2 with `unreadable snapshot` on stderr, not an empty server (empty would restart the fencing tokens at 1). Delete the file to start empty on purpose.
5. Delete `tmp-data` afterwards.

## 11. Fail closed

1. Stop dibsd. B: `dibs ping`. Expect: exit code 3 and a clear message, never a hang.
2. Against a three-node cluster, stop two nodes. Expect: `dibs --addr A,B,C acquire k` exits 3 within seconds, while `dibs --addr A,B,C status k` still answers. Restart them; the earlier claim is still held.
3. Run the demo ([examples/hello-dibs-dotnet](../examples/hello-dibs-dotnet/README.md)) with dibsd down. Expect: writes are refused, not silently allowed.

## 12. End-to-end demo

Run `examples\hello-dibs-dotnet\run-demo.ps1` (or `.sh`) and follow its README: two
editors race on one record; the second queues, then proceeds after the first
saves, and the version check still rejects a stale write.

## When something looks wrong

- Re-run with `--json` and keep the raw reply.
- For timing issues, use a deterministic clock instead of waiting: start
  `dibsd --dev --manual-clock` and advance time with the `advance` op
  ([protocol.md](protocol.md), "Dev and test mode"). Then turn the scenario
  into a conformance fixture so it never needs a human again.

## Later (once they exist)

- 3-node cluster: kill the leader during load, confirm a new leader within 2 s
  and no double grant (M3).
- Each SDK's sample CRUD app: edit-screen presence and `423` responses (M4).
