# Performance baseline

`cargo run --release -p dibs-bench -- target/release/dibsd` starts a `dibsd --dev` on a free loopback port, runs each
scenario for 2 s per client count and prints p50/p99/p999 per op (`--clients 1,20,200`, `--secs N`, `--json FILE`;
`--addr HOST:PORT` benchmarks a server that is already running). The client and the server share one machine, so
the numbers include the client's own cost; read them as a floor for the client and a ceiling for the server.

Scenarios: `ping` (the round trip of the smallest request), `many-keys` (each client cycles acquire, release on its own
key) and `hot-key` (all clients cycle on one key; a queued client waits for `granted`, acknowledges it with `renew`
(rule 5) and releases; `grant wait` is acquire sent until granted received, queueing included).

## Baseline: single node, loopback, release build, Windows laptop (latencies in microseconds)

Machine: Intel Core i7-1185G7 (4 cores, 8 threads, 3.0 GHz), 32 GB RAM, 1 TB Samsung NVMe SSD (NTFS), Windows 11 Pro. Server and load generator share it.

| scenario | clients | op | ops/s | p50 | p99 | p999 |
|---|---:|---|---:|---:|---:|---:|
| ping | 1 | ping | 15,295 | 58 | 214 | 384 |
| ping | 20 | ping | 56,130 | 322 | 904 | 1,282 |
| ping | 200 | ping | 49,352 | 3,901 | 8,436 | 10,345 |
| many-keys | 1 | acquire | 6,931 | 64 | 228 | 366 |
| many-keys | 1 | release | 6,931 | 59 | 226 | 366 |
| many-keys | 20 | acquire | 19,761 | 442 | 1,303 | 10,449 |
| many-keys | 20 | release | 19,761 | 441 | 1,279 | 12,011 |
| many-keys | 200 | acquire | 17,246 | 5,535 | 12,421 | 15,992 |
| many-keys | 200 | release | 17,246 | 5,550 | 12,392 | 15,936 |
| hot-key | 1 | acquire | 6,360 | 70 | 251 | 405 |
| hot-key | 20 | grant wait | 1,313 | 14,244 | 21,318 | 25,305 |
| hot-key | 20 | release | 1,313 | 322 | 1,005 | 1,641 |
| hot-key | 200 | grant wait | 79 | 2,451,709 | 2,813,981 | 2,815,344 |
| hot-key | 200 | release | 79 | 533 | 58,316 | 95,990 |

What this says:

- **Uncontended is fast.** A single client does an acquire/release cycle in about 125 µs, and many keys scale to about
  17-20k cycles/s with 20-200 clients.
- **One hot key does not scale with the number of waiters.** A hand-off is release, grant, acknowledge, so 3 round
  trips: 6,360 cycles/s with one client, 1,313 with 20 and 79 with 200 (about 12 ms per hand-off).
- **The cause is event fan-out.** Every hand-off sends `ended`, `granted` and `queue_changed` to every waiter, and a
  `queue_changed` carries the whole promotion-order queue. With N waiters that is O(N) events of O(N) size per
  hand-off (the bench counts about 79 events received per cycle at 20 clients and about 410-650 at 200).

## Queue events only inside the cut (hot key, ADR 0010)

`queue_changed` now goes only to the waiters inside the first 20 (default `--event-queue-max`), plus those that just
left it. Release build, same laptop:

| clients | cycles/s before | cycles/s after | events per cycle before | after |
|---:|---:|---:|---:|---:|
| 20 | 1,313 | 1,669 | 40.9 | 40.9 |
| 200 | 79 | 1,395 | 264 to 410 | 41.9 |

The table below is the earlier cap-only measurement.

## `--event-queue-max` (hot key, 200 clients)

| cap | cycles/s | release p99 (µs) | events per cycle |
|---|---:|---:|---:|
| none (baseline) | 79-90 | 58,316 | 407-426 |
| 100 (default) | 108 | 14,804 | 532 |
| 20 | 273 | 6,291 | 608 |

Capping the `queue` array in `queue_changed` (`depth` stays the full count) helps in proportion to how much it cuts.
With 20 clients it changes nothing, as the line is shorter than the cap. The events per cycle do not fall: the
remaining cost is that every hand-off still sends `ended`, `granted` and `queue_changed` to every waiter.
Runs vary by about 30% on a laptop, so read these as an order of magnitude.

## `granted`, `reverted` and `ended` only to the token's owner and to watchers

Events per cycle fell by half (20 clients 78.7 to 40.9, 200 clients 532 to 264, default cap) but throughput moved
little (20 clients about 1,470 to 1,600 cycles/s; 200 clients about 107). What is left is `queue_changed`, sent to
every waiter on every hand-off, which is the same O(N) fan-out that a waiter needs to learn its new position.
Cutting it further means a waiter would no longer get a push for every move of the line, so it is a separate
decision.

## Three nodes (`--cluster 3`), loopback, same laptop

Every write is a Raft entry, replicated to a quorum before the reply. Cycles per second for `many-keys` (acquire then
release, own key) and p50 of one acquire:

| nodes | clients | cycles/s | acquire p50 (µs) | release p50 (µs) |
|---|---:|---:|---:|---:|
| 1 (no log) | 1 | 6,931 | 64 | 59 |
| 3, fsync | 1 | 91 | 5,228 | 5,297 |
| 3, fsync | 20 | 1,218 | 7,878 | 7,972 |
| 3, fsync | 200 | 7,522 | 12,485 | 12,169 |
| 3, `--no-flush` | 1 | 1,573 | 302 | 292 |
| 3, `--no-flush` | 20 | 10,708 | 804 | 796 |
| 3, `--no-flush` | 200 | 15,142 | 5,331 | 5,332 |

- **A durable write costs one disk flush, about 5 ms here.** One client doing acquire then release gets 91 cycles/s.
  That is the price of not losing an acknowledged claim when a node dies.
- **Concurrent writes share a flush.** 200 clients reach 7.5k cycles/s, half of the no-flush rate, with p50 at 12 ms.
  The log batches entries that arrive together.
- **`--no-flush` removes the disk but keeps replication:** 0.3 ms per write. It trades durability on a power loss of
  a quorum at the same time for speed (ADR 0008).
- **Reads (`ping`) are unchanged** (18-19k/s for one client): they are answered by the node, not replicated.
- The hot key on 3 nodes shows the same fan-out as on one node, plus the flush on every hand-off.

## Regression gate

`dibs-bench ... --json base.json` writes the rows; `dibs-bench ... --check base.json [--tolerance 0.2]` runs again,
prints `REGRESSION ...` for each row whose ops/s fell, or whose p50 rose, by more than the tolerance, and exits 1.
A baseline from another machine means nothing, so a CI job builds the target branch and the change, runs both on the
same runner and checks the second against the first. Use `--clients 1,20` for the gate: 200 clients on one hot
key varies by 30% from run to run.

## Pauses with many held keys (`dibs-bench --core 1000,10000,100000,1000000`)

The engine alone, no network: `keys` live claims, a tenth of them with two waiters. The tick, the `clone` that the
snapshot task takes, and the serialization all run under the hub lock or the snapshot task, so they are pauses.
Milliseconds, release build.

| keys | tick, before | tick, now | cleanup sweep | `clone` (snapshot start) | serialize (off the lock) | snapshot size |
|---:|---:|---:|---:|---:|---:|---:|
| 1,000 | 0.06 | 0.06 | 0.3 | 0.0 | 0.5 | 0.3 MB |
| 10,000 | 1.0 | 0.00 | 0.9 | 0.0 | 5.5 | 3.2 MB |
| 100,000 | 20.4 | 0.00 | 16.8 | 0.5 | 89 | 32 MB |
| 1,000,000 | 225 | 0.00 | 167 | 13.5 | 1,049 | 326 MB |

- **The tick walked every record on every tick** (every 50 ms): at 100,000 claims that was 20 ms of each 50 ms with
  the lock held, and at 1,000,000 it could not keep up. Now the engine keeps `next_due`, a lower bound on the next
  lease or viewer expiry (derived from replies and `granted`/`reverted` events, not saved, 0 after a load so the first
  tick scans once: 2.7 ms at 100,000), and a tick before it does nothing.
- **The cleanup sweep** (aging notices, idle records, old outcomes, old streams) still walks everything, so above
  2,000 records it runs at most once per second: a pause of 17 ms once a second at 100,000 claims.
- **Expiry burst:** a tick that ends every lease at once (after a long stall) takes 150 ms at 100,000 claims and
  emits 130,000 events.
- **The snapshot's `clone`** held the lock for 35 ms at 100,000 claims (399 ms at 1,000,000), once per snapshot
  interval while the state changed. Records are now held in an `Arc` and a write copies only the record it changes
  (`Arc::make_mut`), so the clone copied pointers: 17.8 ms and 190 ms. Serializing happens off the lock. What was left
  was walking the map (a key `String` and a reference count per record, a cache miss each). The records are now split
  into 256 shards (`dibs-core/src/records.rs`, fixed FNV-1a hash, so every node lays them out alike) and a snapshot
  shares the shards whole: **0.5 ms at 100,000 claims and 13.5 ms at 1,000,000** (the table above). A write during a
  snapshot copies the one shard it lands in, once. Serializing is a little slower (shard order, 1,049 ms against 830 at
  1,000,000; off the lock). Hot path unchanged (`--clients 1,20`: 7,819 and 20,313 cycles/s
  many-keys, 1,615 hot key, against 6,931, 19,761 and 1,669 before; with shards 8,414, 21,639 and 1,597; run to run variation is larger than that). Memory
  during a snapshot also falls: only records written since are duplicated.

## 2,000 clients (single node, same laptop, release build)

`dibs-bench target/release/dibsd --clients 2000 --secs 6 --server-arg --max-queue --server-arg 5000`

| scenario | cycles/s | acquire p50 | release p50 | p99 |
|---|---:|---:|---:|---:|
| many-keys (every client on its own key) | 14,286 | 62.7 ms | 63.2 ms | 165 ms |
| hot-key (all on one key, 41.6 events per cycle) | 660 | 1.1 ms | 0.45 ms | 884 ms (acquire) |

- Many keys: the server is the bottleneck (a ping alone is 42,000/s), so a closed loop of 2,000 clients waits about
  2,000 / 14,286 s = 140 ms per cycle; the p50 above is half of it per request. This is queueing, not a slow request.
- Hot key: a hand-off still costs three round trips, so one key tops out at hundreds of cycles per second however many
  wait. The fan-out cut (ADR 0010) keeps events per cycle at about 42 whatever the queue length.
- With the default `--max-queue 1024`, the 2,000-client hot-key run refuses most acquires (`queue_full`) and the bench
  says the run is not clean. That is the designed limit, not a fault.

## Three real nodes (Hetzner, fsn1, private network)

Three `dibsd` nodes (cpx22: 2 vCPU AMD, 4 GB, local NVMe-backed disk, Ubuntu 24.04) on a private network, round trip
0.3-4.9 ms (average 1.3 ms), and one load generator (cpx32, 4 vCPU) running `dibs-bench --addr` against the leader. Default
settings (fsync on, `--snapshot-every 5000`). Release build of this commit's parent.

| scenario | clients | cycles/s | acquire p50 (ms) | release p50 (ms) |
|---|---:|---:|---:|---:|
| ping (leader) | 1 / 20 / 200 | 4,960 / 78,288 / 119,248 | 0.19 / 0.24 / 1.48 | |
| many-keys | 1 | 151 | 3.2 | 3.2 |
| many-keys | 20 | 1,862 | 5.3 | 5.3 |
| many-keys | 200 | 12,094 | 7.9 | 7.9 |
| hot-key | 1 | 161 | 3.1 | 3.1 |
| hot-key | 20 | 143 | 3.8 (grant wait 136 ms) | 3.1 |
| hot-key | 200 | 136 | 4.5 (grant wait 1.47 s) | 3.2 |

A durable write costs about 3 ms (one fsync plus a round trip to a follower), against 5 ms on the laptop's SSD. Many keys
reach 12k cycles/s with 200 clients. A hot key stays at about 140 hand-offs/s (three round trips of 3 ms plus the
fan-out); the events per cycle stay at 40.

**Resources while that ran** (49 s: ping, many-keys, hot-key at 1, 20, 200 clients; percent of one core):

| node | idle CPU | busy CPU avg / max | RSS idle / max | disk written avg / max | data dir |
|---|---:|---:|---:|---:|---:|
| leader | 1% | 60% / 179% | 31.6 / 40.9 MB | 2.2 / 13 MB/s | 1 MB |
| follower | 1% | 11% / 31% | 31.4 / 36.9 MB | 1.9 / 11 MB/s | 1 MB |

The leader peaks at 179% only in the ping runs (200 clients, 119k requests/s); with writes it stays around 20-60%.
A follower costs about a fifth of the leader's CPU. Idle: 1% CPU, 31 MB, 21 KB/s of disk writes.

**Memory and disk with many held claims** (single `acquire` each, unique key, 1 h lease, loaded through one connection
at a time; `ps` RSS after the load settled, same on all three nodes within 5%):

| claims held | RSS (leader) | RSS peak (HWM) | snapshot on disk | `raft.log` | data dir |
|---:|---:|---:|---:|---:|---:|
| 0 | 40 MB | 41 MB | 0.1 MB | 0.1 MB | 2 MB |
| about 20,000 | 65 MB | 70 MB | 5.4 MB | 1.3 MB | 7 MB |
| about 120,000 | 202 MB | 269 MB | 36 MB | 1.2 MB | 36 MB |
| about 320,000 | 386 MB | 570 MB | 97 MB | 1.3 MB | 95 MB |
| about 820,000 | 590 MB | 903 MB | 165 MB | 0.5 MB | 158 MB |

Roughly 0.7 KB of RAM per claim (0.45 KB at 820k), and 0.2 KB of snapshot. The peak is 1.5 times the steady value: while
a snapshot is written, the serialized text is held next to the state. Writing about 125 MB/s on average while loading
(peaks of 250 MB/s) is the snapshot being rewritten whole every 5,000 entries; at 16k claims/s that is a snapshot
every 0.3 s of a 100 MB state. CPU while loading: leader 83% avg (95% max) of one core, followers 60%.

**Finding, and the fix: the leader stalled under a large state.** On the first run, with 500k+ claims held and the load
generator writing, a probe pinging every 5 ms saw one 814 ms stall on the leader, and a write got `not_leader` with
`leader: null` (twice, in two runs; the cluster recovered each time). The election timeout is 400-800 ms. The cause:
`build_snapshot` held the state-machine lock while it serialized the whole state, copied the bytes and wrote and fsynced
the file, on a runtime thread, so every `apply` and every read waited as long as the state was big. It now takes only
the cheap engine clone under the lock and does the rest on a blocking thread (`dibs-raft/src/state_machine.rs`; a
late builder never replaces a newer snapshot file). Same test again on a rebuilt cluster, writes arriving the whole
time: 1.3 million claims held (leader 1.46 GB RSS, 2.2 GB peak, 382 MB of data), no `not_leader`, no leader change, and
a worst stall of 172 ms (p99 2.3 ms, 9 of 6,966 probes over 40 ms, none over 400 ms). What remains is the engine clone
under the lock (190 ms at 1,000,000 claims, see the pause table).

## Three real nodes, `--no-flush`, and durable again (same servers)

`--no-flush` skips the fsync on the Raft log (ADR 0008); replication to a quorum stays. Same three cpx22 nodes and
load generator, 5 s per client count. The durable column is a second run on the rebuilt cluster (a different leader
host: run to run and host to host the numbers vary by about 30%).

| scenario | clients | durable cycles/s | durable p50 (ms) | `--no-flush` cycles/s | `--no-flush` p50 (ms) |
|---|---:|---:|---:|---:|---:|
| many-keys | 1 | 151-218 | 2.3-3.2 | 984 | 0.50 |
| many-keys | 20 | 1,862-2,710 | 3.5-5.3 | 12,318 | 0.78 |
| many-keys | 200 | 12,094-14,505 | 6.6-7.9 | 22,561 | 4.2 |
| hot-key | 1 | 161-206 | 2.4-3.1 | 913 | 0.54 |
| hot-key | 20 | 143-186 | | 721 | |
| hot-key | 200 | 136-164 | | 669 | |

Resources while the `--no-flush` run went (45 s, percent of one core): leader 106% average (183% max, in the ping
runs), followers 14% and 29%; RSS 37-40 MB; disk writes about 3.2 MB/s on each node (17 MB/s peak), more than the durable
run's 2 MB/s only because it does more writes. `--no-flush` is 4-6 times faster on one client and 1.5-1.8 times on
200, and it costs a quorum power loss at the same moment (ADR 0008).

## Three arm64 nodes (Hetzner CAX, fsn1, private network), and a leader kill

Three `dibsd` nodes (cax11: 2 vCPU Ampere arm64, 4 GB, Ubuntu 24.04) and one load generator (cax21, 4 vCPU) running
`dibs-bench --addr` against the leader, 5 s per client count. Native builds on the load generator: the glibc `dibsd` is
3.74 MB and the static musl one (`aarch64-unknown-linux-musl`) 3.81 MB. The whole test suite passes on arm64 (the storm
test needs `ulimit -n` above the default 1024 on the client side).

| scenario | clients | durable cycles/s | durable p50 (ms) | `--no-flush` cycles/s | `--no-flush` p50 (ms) |
|---|---:|---:|---:|---:|---:|
| many-keys | 1 | 96 | 5.0 | 457 | 1.0 |
| many-keys | 20 | 1,253 | 8.0 | 6,451 | 1.5 |
| many-keys | 200 | 7,596 | 12.8 | 16,625 | 5.6 |
| hot-key | 1 | 101 | 4.8 | 463 | 1.0 |
| hot-key | 20 | 88 (grant wait 217 ms) | 6.3 | 391 (grant wait 48 ms) | 1.2 |
| hot-key | 200 | 91 (grant wait 2.2 s) | 6.8 | 381 (grant wait 0.52 s) | 1.3 |

Durable writes are slower than on the x86 nodes above (about 5 ms against 3 ms: the cax11 disk fsyncs slower, and the
arm cores are slower per thread); `--no-flush` is within a factor of 1.4-2 of them. Ping: 3.8k / 58k / 70k requests/s.

**Resources** (percent of one core; the two runs together): the leader averages 57% while busy (171% max, in the ping
runs), followers 13-17%; `--no-flush` leader 92% / 177%, followers 33-39%. RSS 36-43 MB on every node, disk writes below
1.5 MB/s on average and 13 MB/s at peak, 1-2 MB of data, idle CPU about 1%.

**Leader kill under load** (durable, three nodes, 20 clients cycling on the leader, and a writer doing one unique
`acquire` after another, rotating to the next node on any error; the leader is killed with `kill -9`). The longest gap
between two accepted writes, in three runs: **1.31 s, 1.54 s and 2.34 s**. Election timeout is 400-800 ms, so the rest is
detection, the vote round, and the writer's own reconnect and rotation (it tries the dead node first, 20 ms per try, and
it takes 1 s to time out a half-open connection). The failed attempts were `not_leader` and connection errors; no write
that was acknowledged was lost (the writer only counts replies). The killed node came back and rejoined each time.

## Second round on arm64: stall, leader kill, one node, 2,000 clients (2026-11-29)

Three Hetzner cax11 nodes (2 vCPU arm64, 4 GB) for the cluster, one cax21 as load generator, a private network,
static musl binaries built from the repo at that commit. The numbers vary run to run by about 30%.

| check | result |
|---|---|
| Leader stall with the sharded records, 1.32 million claims held, six writers (about 18k claims/s) and a probe pinging every 5 ms | worst stall 130 ms, none over 400 ms, no leader change; p50 0.7 ms, p99 30 ms (the probe shares a 2-core box with the writers, so the p99 is partly the client). Each node: 1.34 GB RSS (1.38 GB peak), 439 MB of data on disk |
| `kill -9` of the leader holding those 1.3 million claims, a client writing and rotating nodes | 6,908 writes ok, 59 failed (`not_leader`, connection reset or refused), longest gap 1.43 s, the second longest 0.19 s; the killed node rejoined and caught up |
| One durable node (`--data`, no peers), 1 client | 4,076 pings/s, p50 218 us |
| One node, 20 clients | 52,617 pings/s, p50 362 us |
| One node, 500 / 1,000 / 2,000 clients | 64,539 / 72,220 / 69,271 pings/s; p50 6.8 / 10.0 / 11.4 ms, p99 20 / 49 / 104 ms |
| Open loop, 2,000 durable acquires/s on one connection (latency counted from the scheduled send time) | p50 1.0 ms, p99 4.5 ms, p999 7.0 ms, max 8 ms |
| One node under 2,000 clients | 141% of one core on average, 79 MB peak RSS, 772 KB on disk |
| Container image, arm64, `FROM scratch` | 8.7 MB; 0.5 MB of memory and 0.2% CPU idle |

**Finding, and the fix: 2,000 clients connecting at once were dropped.** The first 2,000-client run failed to connect
(`TcpExtListenOverflows` rose by about 18,000): the accept queue was tokio's default of 1,024 and the clients all
connected in the same instant. `dibsd` now listens with a queue of 4,096 (the kernel still caps it at `somaxconn`,
4,096 on the test hosts); the same run then connected all 2,000 with no overflow. Startup only, so the request path is
unchanged. The load generator also needs `ulimit -n` raised, as does `dibsd` (the systemd unit sets 65,536).

**Soak, one hour (a start on the multi-day run).** `dibs-soak` with a three-node cluster on one cax11 (partitions,
slow disks, a node killed every 60 s and down 5 s, 16 workers, 50 keys): 2.2 million cycles, 55 kills, 2,104
reconnects, no violation. Each node held about 90 MB RSS from the first sample to the last (no growth), used 7-10% of a
core, and its data directory stayed between 0.2 and 2 MB.

**Soak, 24 hours, three nodes on the laptop (2026-11-29 23:40 to 2026-11-30 23:40): FAILED, one violation.**
`dibs-soak --cluster 3 --secs 86400 --kill-every 60 --down-secs 5 --partition-every 10 --cut-secs 4 --slow-disks` with a
fault-injection build, 16 workers and 50 keys, on the Core i7-1185G7 laptop above (three nodes, the load generator and
whatever else Windows ran share it). 30.8 million cycles, 1,316 kills, 7,901 link cuts, 52,692 reconnects. Memory
stayed flat (about 113 MB per node, middle and last third 117.0 and 116.6 MB) and the data directory stayed between 0.2
and 0.5 MB. **One check failed: "two owners of soak/hot" at about 23 h 10 min, token 29,793,119.** The tool did not print
how long the first owner had been inside, so the cause is not known. A pause of the whole machine longer than the 2 s
lease would look exactly like this (the lease runs out as designed while the worker is stopped); Windows installed a
Defender definition update from 22:48 to 22:50 that night, but nothing shows a pause, so that is a guess, not a finding.
It could also be a real bug on a leader change. It counts as a failure until a rerun says otherwise. `dibs-soak` now
prints how long the first owner had been inside, and counts a takeover after more than the lease as a "worker stall"
instead of a violation (a shorter time is still a violation).

**Soak, 24 hours, rerun (2026-12-01 07:12 to 2026-12-02 07:12): passed.** The same command, build and laptop as the
failed run. 30,060,979 cycles, 1,312 kills, 7,904 link cuts, 50,207 reconnects, **0 violations and 0 worker stalls**.
Memory stayed flat (middle third 117.5 MB, last third 119.0 MB, a few readings dipped to about 76 MB, not explained); the data directory stayed between 0.2 and 0.5 MB (middle third 313 KB, last third 343 KB); the nodes
installed 2, 5 and 4 snapshots since their last start. What this shows: one 24-hour run of this load did not break
the rules. What it does not show: why the first run failed. With no record of the first owner's time inside, a
machine stall and a bug on a leader change cannot be told apart, and one clean rerun does not rule the bug out. Longer
runs, and runs that report a stall as a stall, are the way to learn more; so far that is two runs, one failed and one
passed, on one laptop.

Not done in this round: the open-loop test was a Python generator that holds about 2,000 requests/s. `dibs-bench`
now has an open-loop mode for higher rates (next section).

## Open loop: `dibs-bench --open-rate N` (2026-11-29)

The closed loops above slow down when the server does, which hides queueing. `--open-rate N` sends N requests a second
in total over `--clients` connections on a fixed schedule and measures latency from the moment each request was *due*.
Scenarios: `ping`, and an acquire followed by a release on each connection's own key (one cycle = two requests). The
`behind ms` column is the worst time a sender ran late against its own schedule: when it is large, the generator, not
the server, is the limit.

Laptop run (Windows 11, 8 logical cores, `dibsd --dev` and the generator on the same machine, 8 connections, 4 s each).
This shows the tool works, not what a server can do:

| Target per second | ping p50 | ping p99 | cycle p50 | cycle p99 |
|---|---|---|---|---|
| 5,000 | 0.11 ms | 34 ms | 0.30 ms | 26 ms |
| 20,000 | 0.10 ms | 29 ms | 0.39 ms | 47 ms |
| 40,000 | 0.10 ms | 29 ms | 83 ms (saturated) | 968 ms |

The p99 and later columns here are dominated by stalls of about 60-90 ms in the generator itself (`behind ms`), because
eight spinning sender threads share the machine with the server; read the p50. Cycles saturate between 20,000 and
40,000 a second on this laptop (40,000-80,000 requests a second in a durable-free dev server). A figure for the real
servers needs the generator on a separate host, as in the rounds above.

## 0.5.0 review fixes, A/B on x86 (Hetzner ccx13, 2026-12-10)

One Hetzner ccx13 (2 dedicated vCPU AMD EPYC-Milan, 7.7 GB, Ubuntu 24.04, x86_64), one `dibsd --dev` per run on loopback,
release builds, three rounds alternating the base (`54a30f2`, before the engine fixes) and the new commit (`a3c679e`).
`dibs-bench target/release/dibsd --clients 1,20 --secs 2` and `dibs-bench --core 1000,100000`. The change under test:
a request for turn lapses at its own time (`next_due` is lowered) and `apply` uses the clamped clock. Mean of three rounds:

| scenario | base ops/s | new ops/s | change | p50 base, new (us) |
|---|---:|---:|---:|---:|
| ping, 1 client | 26,291 | 26,246 | -0.2% | 36, 36 |
| ping, 20 clients | 74,932 | 76,819 | +2.5% | 242, 243 |
| many-keys acquire, 1 client | 11,689 | 11,602 | -0.7% | 41, 41 |
| many-keys acquire, 20 clients | 30,903 | 30,456 | -1.4% | 314, 318 |
| hot-key acquire, 1 client | 11,604 | 11,831 | +2.0% | 41, 41 |
| hot-key acquire, 20 clients | 1,193 | 1,192 | 0.0% | 527, 514 |

The engine alone, 100,000 held keys: tick plus expire 176 ms on the base and 178 ms on the new commit (+0.8%), serialize
about 75 ms on both, snapshot 32.2 MB on both. The largest change is -1.4% in ops/s and +1.4% in p50, inside the base's own
spread between rounds (many-keys, 20 clients: 29,781 to 31,564 ops/s). The same A/B on the Windows laptop agrees. One new
run showed a hot-key grant-wait p99 of 30 ms against about 17 ms in the other five; it did not repeat. These are
x86 numbers from one box; the arm64 tables above are another machine and are not comparable.

## 0.5.0 against 0.6 (Windows laptop, 2026-12-14)

The tag `v0.5.0` (`68f8e77`) and 0.6 (`d1327a1`: `acquire_many` with its cluster check, the guarded `break`, the
peer settings and clock report, `last_sweep` in snapshots) built as release in separate target directories and run
alternately on the same Windows laptop with nothing else running: two rounds each of
`dibs-bench dibsd --clients 1,20 --secs 3` and `dibs-bench --core 1000,100000`. Mean of two rounds, acquire reply:

| scenario | 0.5.0 ops/s | 0.6 ops/s | change | p50 0.5.0, 0.6 (us) |
|---|---:|---:|---:|---:|
| many-keys, 1 client | 8,173 | 8,275 | +1.3% | 54, 52 |
| many-keys, 20 clients | 21,241 | 23,960 | +12.8% | 424, 387 |
| hot-key, 1 client | 7,743 | 8,378 | +8.2% | 55, 50 |
| hot-key, 20 clients | 1,664 | 1,705 | +2.5% | 331, 321 |

The engine alone: 1,000 keys tick plus expire 1.5 ms on both builds (1.5 and 1.6 against 1.8 and 1.3). With 100,000 held
keys tick plus expire was 167 ms on 0.5.0 (166 and 167) and 182 ms on 0.6 (167 and 197); serialize 102 ms and 115 ms; the snapshot
is 32.2 MB on both. The 100,000-key figures vary by about 40% between identical runs (93 to 141 ms serialize in earlier
runs of the same code), so that difference is noise, not a cost of 0.6. `dibsd.exe` grew from 4,139,520 to 4,213,760
bytes (+1.8%); no dependency was added, only versions in the lock file moved.

Read it as no change within the noise of two rounds. The ops/s gains (the largest is many-keys with 20 clients) are not
a claim that 0.6 is faster: the spread between rounds on this laptop is of the same size, and the code for `acquire`,
`release` and `renew` did not change in 0.6 (the server only compares the op name with two more strings per request).

## 0.5.0 against 0.6 on x86 (Hetzner ccx13, 2026-12-17)

The quiet-box check for 0.6.0. One Hetzner ccx13 (2 dedicated vCPU AMD EPYC-Milan, Ubuntu 24.04, x86_64, fsn1), one
`dibsd --dev` per run on loopback, release builds of the tag `v0.5.0` (`68f8e77`) and `2a53fc2` (0.6 with the review fixes),
three rounds alternating the two, each with its own `dibs-bench`: `dibs-bench dibsd --clients 1,20 --secs 2` and
`dibs-bench --core 1000,100000`. Median of three rounds, acquire reply (ping for the first two rows):

| scenario | 0.5.0 ops/s | 0.6 ops/s | change | p50 0.5.0, 0.6 (us) |
|---|---:|---:|---:|---:|
| ping, 1 client | 34,592 | 34,450 | -0.4% | 28, 28 |
| ping, 20 clients | 78,856 | 79,273 | +0.5% | 240, 241 |
| many-keys, 1 client | 16,037 | 16,271 | +1.5% | 31, 30 |
| many-keys, 20 clients | 34,473 | 34,758 | +0.8% | 287, 282 |
| hot-key, 1 client | 16,024 | 16,298 | +1.7% | 31, 30 |
| hot-key, 20 clients | 1,351 | 1,357 | +0.4% | 454, 446 |

The engine alone: tick plus expire 0.7 ms on both at 1,000 keys, and 174 ms (0.5.0) against 174 ms (0.6) at 100,000 held
keys; serialize 79 ms on both; the snapshot is 32.2 MB on both. Every row is within 2% and inside the spread between
rounds, so 0.6 costs nothing measurable on the request path. The absolute figures are higher than in the 2026-12-10 table (0.5.0 many-keys, 1 client: 16,037 here, 11,689 then), so a
fresh box differs from an older one; compare the two columns of one table, not tables. Not measured: a three-node cluster with `acquire_many`.

## Not measured yet

Open-loop load at tens of thousands of requests per second on separate servers (the tool exists, see above; only a
laptop run is recorded), the same pauses end to end (the pause table above is the
engine alone), and a leader kill with a client that follows the `leader` hint (the writer above rotates blindly, so its
gap is an upper bound).

## Taking several keys with `hold_all`

The SDK helper (`holdAll`, `hold_all`, `HoldAllAsync`) has two paths. Against a server without `acquire_many` (0.5 or
older, `--disable-acquire-many`, or a cluster still being upgraded) it takes the keys one by one: N acquires, N acks and N
releases. Against 0.6 it sends one `acquire_many`, then acks each grant with a `renew` (design rule 5). Python SDK, one
client, Windows laptop, release build of `ebcead5`, p50 of 15 rounds (8 on the clusters), 2026-12-17; the three nodes are
local processes with their own `--data` directories and fsync:

| server | path | N = 1 | N = 8 | N = 32 | release of N = 8 | release of N = 32 |
|---|---|---:|---:|---:|---:|---:|
| 1 node, in memory | one by one | 0.9 ms | 3.2 ms | 12.2 ms | 1.0 ms | 4.3 ms |
| 1 node, in memory | `acquire_many` | 0.7 ms | 2.2 ms | 8.4 ms | 1.1 ms | 4.2 ms |
| 3 nodes, fsync | one by one | 18.5 ms | 140 ms | 564 ms | 67 ms | 276 ms |
| 3 nodes, fsync | `acquire_many` | 17.9 ms | 78 ms | 283 ms | 65 ms | 278 ms |

`acquire_many` takes a set of 8 about 1.8 times as fast on three fsync nodes, and a set of 32 about 2 times, not "about the
cost of one hold" as ADR 0014 first hoped. The grant itself is one flushed write, but each key's ack is still a replicated
`renew` (about 9 ms on this laptop), so N acks remain. The release has the same shape: N releases, N flushed writes. A
batched ack and a batched release would be the next step (an ADR 0014 follow-up: a protocol change, so it needs the same
capability check). On one node, or without fsync, the one-by-one path was already fine and the gain is about 30%.
