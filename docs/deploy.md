# Deployment (Linux and Windows Server)

`dibsd` is a single native binary with no runtime dependencies. It runs
next to the backend on the same OS family, on its own host, or in a
container.

## Builds

| Target | Use |
|---|---|
| `x86_64-unknown-linux-musl` | Static Linux binary. Any distro, and `scratch`/distroless images |
| `aarch64-unknown-linux-musl` | ARM servers |
| `x86_64-pc-windows-msvc` | Windows Server 2019+ |

`.gitlab-ci.yml` builds the Linux x86_64 and aarch64 musl binaries on every tag (aarch64 cross-built with zig and
checked once under emulation: `dibs ping` answers) and publishes the container image (`Dockerfile.release`) to the
project's registry for both platforms, as one tag that points at an amd64 and an arm64 image (each is built by kaniko
from its own binaries, with no RUN step, so the arm64 one needs no emulation). A tag also builds the Windows binaries
(`dibsd`, `dibs`, `dibsd-service`) into one zip on GitLab's Windows runner and runs the service smoke test there. Every push runs fmt, clippy (`-D warnings`),
the tests and the conformance scenarios on Linux (Rust 1.88, the minimum
`openraft` needs) and, started by hand, the same tests on Windows and on 64-bit ARM (both allowed to fail until the first
pipeline shows the runner setup works). A schedule adds the benchmark and
`cargo audit`. The pipeline has not run on a real runner yet.

## Configuration

`dibsd` is configured **only by command-line flags**. It reads no environment variables and has no config file of its
own. Two flags point at files with their own content: `--auth-file` (secrets, names and key prefixes, see
[security.md](security.md)) and `--policy` (per-prefix policies as JSON). Flags go where your platform starts the
process: the `ExecStart` line of the systemd unit, the arguments after the image name in Docker, `extraArgs` in the
Helm values, or the service's binary path on Windows.

```sh
dibsd --listen 0.0.0.0:7878 --data /var/lib/dibs --admin-listen 127.0.0.1:9090 \
      --auth-file /etc/dibs/auth --refuse-behind delete          # systemd, Docker: same flags
```

```yaml
# Helm values.yaml
extraArgs: ["--auth-file", "/etc/dibs/auth", "--refuse-behind", "delete"]
```

`dibsd --help` prints the list below in short form. Every flag takes a value unless it says "switch". A wrong or unknown
flag stops the start with a message. In a cluster, give every node the same queue, limit and policy flags, since they
decide how the shared state behaves.

| Group | Flag | Default | What it does |
|---|---|---|---|
| Listening | `--listen ADDR` | `127.0.0.1:7878` | Client port. Use `0.0.0.0:7878` to accept other hosts (then also set `--auth-file` and TLS). |
| | `--admin-listen ADDR` | off | Metrics, `/healthz` and debug pages. Keep it on localhost or a private network. |
| | `--audit-log FILE\|-` | off | One line per decision, to a file or to stdout (`-`). |
| Storage | `--data DIR` | none (memory only) | Snapshots, and the Raft log in a cluster. |
| | `--snapshot-ms N`, `--snapshot-every N` | 1000, 5000 | How often a single node writes a snapshot, by time and by number of changes. |
| | `--no-flush` (switch) | off | Cluster only: skip the disk flush for speed; risks the newest claims on a crash, and after a power cut a token that was handed out can be handed out again. |
| Time | `--tick-ms N` | 50 | How often leases and waits are checked. |
| Queue rules | `--cutin-cap-ms N` | 2000 | How long short jobs may cut in ahead of a key's line. |
| | `--age-to-high-ms N` | 300000 | A normal waiter counts as high urgency after this long; 0 = never. |
| | `--max-queue N` | 1024 | Longest line per key. |
| | `--refuse-behind WORD,...` | none | Refuse new requests behind a claim that declared one of these intents, such as `delete`. |
| | `--policy FILE` | none | JSON `{prefix: {cutin_cap_ms, age_to_high_ms, refuse_behind, reserve_max_total_ms}}` that overrides the above per key prefix. |
| | `--reserve-max-ms N`, `--reserve-max-total-ms N` | 43200000, 604800000 | Longest single offline reservation grant, and longest total from the first grant (ADR 0012). |
| | `--request-ttl-ms N`, `--request-gap-ms N` | 600000, 30000 | How long a waiter's request for a turn stays open, and the least time before the same claim asks again (ADR 0013). |
| | `--max-window-ms N`, `--outcome-ttl-ms N` | 86400000 each | Longest lease a client may ask for; how long an idempotency answer is kept. |
| Events | `--event-queue-max N` | 20 | Entries in a `queue_changed` event. |
| | `--change-log-len N`, `--change-log-ttl-ms N` | 64, 600000 | How many changes per key, and for how long, a reconnecting watcher can replay. |
| Limits | `--max-*`, `--idle-timeout-ms`, `--first-request-timeout-ms`, `--request-burst` | see [protocol.md](protocol.md#limits) | Size, count, connection and rate caps. |
| Security | `--auth-file FILE` | off | Who may connect, which key prefixes they may use, and the `+reserve` / `+break` capabilities. |
| | `--tls-cert FILE --tls-key FILE [--tls-client-ca FILE]` | off | TLS, and client certificates. `--tls-reload-secs N` (30) re-reads them. |
| Cluster | `--node-id N --peers ID=PEER@CLIENT,...` | none | Run as a Raft node (needs `--data`). See HA below. |
| | `--peer-secret-file FILE`, `--peer-tls-cert/--peer-tls-key/--peer-tls-ca` | off | Authenticate and encrypt traffic between nodes. |
| Development | `--dev`, `--manual-clock` (switches) | off | In-memory test server on a random port; never for production. |

A change to a flag needs a restart. Per-prefix policies can also be changed while running with the `set_policy` request.

## Container

The repo's `Dockerfile` builds a static musl `dibsd` and the `dibs` CLI into a
`FROM scratch` image, running as a non-root user, listening on 7878 with
`/data` as a volume (snapshots) and the monitoring listener on 9090 (not
published unless you ask):

```sh
docker build -t dibs .
docker run -d --name dibs -p 7878:7878 -v dibs-data:/data dibs
docker exec dibs dibs ping
```

Pass flags after the image name to change anything, e.g.
`docker run ... dibs --listen 0.0.0.0:7878 --data /data --audit-log - --max-queue 50`
(the arguments replace the defaults, so repeat `--listen` and `--data`).
A cluster node needs `--node-id`, `--peers` and its own volume; see HA below.
Port 7878 is open unless you pass `--auth-file` and the `--tls-*` flags; see [security.md](security.md).

## Linux: systemd

The unit is `deploy/systemd/dibsd.service` (sandboxed, `DynamicUser`, the admin port on localhost):

```sh
sudo cp deploy/systemd/dibsd.service /etc/systemd/system/
sudo systemctl daemon-reload && sudo systemctl enable --now dibsd
```

## Monitoring and Kubernetes

- `deploy/prometheus/dibs-alerts.yml`: alert rules (down, no leader, follower behind, deep queue, expiries, late ticks, snapshots, refused clients, auth failures, TLS reload). Tune the thresholds.
- `deploy/grafana/dibs-dashboard.json`: a 16-panel dashboard over `/metrics`. Import it and pick your Prometheus.
- `deploy/helm/dibs`: a single-node StatefulSet with a volume, probes on `/healthz` and `/readyz`, and an optional ServiceMonitor (`helm install dibs deploy/helm/dibs`). A three-node chart needs a distinct `--node-id` per pod, which the shell-less image cannot derive yet, so use the Compose or systemd layouts for HA for now. The image tag it names is published once the container job exists. Tried on a k3s cluster (arm64, 2026-11-29) with the image built from `Dockerfile.release`: the pod becomes ready, a claim made through the Service survives deleting the pod (the volume is written as uid 65532), restarts stay at 0 and the pod uses about 2 millicores idle. That run found and fixed a bug: the chart passed `--listen=ADDR`, which `dibsd` does not accept, so the pod crash-looped.
- `deploy/systemd/dibsd.service`: tried on Ubuntu 24.04 (arm64): `kill -9` restarts it in about a second, it runs as a dynamic user with its own state directory, and `systemd-analyze security` scores it 2.2 (OK). A single node loses up to one `--snapshot-ms` of changes on a crash, as everywhere else (a graceful stop and restart keeps every claim).

## Windows Server: Windows Service

A plain console program can't answer the Service Control Manager, and `dibsd` forbids the unsafe code a service
entry point needs. So the release carries a small wrapper, `dibsd-service.exe` (about 300 KB), which goes in the same
folder as `dibsd.exe`. Open PowerShell as Administrator:

```powershell
.\dibsd-service.exe install --name dibsd -- --listen 0.0.0.0:7878 --data C:\ProgramData\Dibs
Start-Service dibsd
```

- Everything after `--` is passed to `dibsd.exe` unchanged. Relative file paths (`--data`, `--tls-cert`,
  `--auth-file` and the other file flags) are made absolute at install, because a service starts in `System32`.
- It starts at boot and restarts after a crash or a non-zero exit (after 5 s, 5 s, then 30 s; the count resets after
  a day). It runs `dibsd.exe` as a child process, so a stop is a hard kill, like a crash: a single node can lose up to
  one `--snapshot-ms` of changes, a cluster node catches up from the others.
- It runs as LocalSystem. To use another account, `sc.exe config dibsd obj= "NT AUTHORITY\LocalService"` and give it
  write access to the data directory.
- What `dibsd` prints goes to `%ProgramData%\dibs\dibsd.log` (change it with `--log FILE` before the `--`). It does not
  write to the Windows Event Log.
- Remove it with `.\dibsd-service.exe uninstall --name dibsd`.
- Firewall: open TCP 7878 for the backend hosts only.
- `scripts\windows-service-smoke.ps1` (as Administrator) installs a throwaway service and checks start, a claim kept
  across stop and start, restart after the process is killed, and removal.

## Network and security

- Only backends connect. Browsers and end-user clients never do; they go
  through the app's backend (and its WebSocket for live updates).
- Use `--auth-file` (a secret per client) and TLS (`--tls-cert`, `--tls-key`) on any network you do not fully
  control; see [security.md](security.md). Without them, keep it on a private network segment.

## HA (milestone 3)

Run 3 nodes (tolerates 1 failure) or 5 (tolerates 2), each with its own
local data directory. Keep all nodes on the same OS family and version.
Clients get the full endpoint list.

Every node gets the same `--peers` (`ID=PEER_ADDR@CLIENT_ADDR`: the address other nodes use, then the address clients
use), and its own `--node-id` and `--data`. Three hosts, run on each with its own id:

```sh
dibsd --node-id 1 --data /var/lib/dibs \
      --peers 1=10.0.0.1:7979@10.0.0.1:7878,2=10.0.0.2:7979@10.0.0.2:7878,3=10.0.0.3:7979@10.0.0.3:7878
```

The client address is the one in `--peers`, so `--listen` is not needed. Add `--auth-file` and `--tls-cert`/`--tls-key`
for clients, and `--peer-secret-file` or `--peer-tls-*` between nodes ([security.md](security.md)). Under systemd or a
container runtime, repeat the same flags in the unit or `command:`.

### Upgrading a cluster

Upgrade one node at a time (stop, replace the binary, start, wait until it has caught up), the followers first and the
leader last. A release that adds a command to the replicated log must not send it to a node that cannot read it, so the
leader asks every member first and proposes the command only when all of them say they can apply it. Until the last node
is upgraded the new op answers `bad_request` ("not available yet") and nothing new is written. There is nothing to
enable.

Going back is the risky direction. An entry from a newer release stays in the log until a snapshot has covered it and
the log before it is purged (up to 1,000 entries are kept after a snapshot). This release refuses to start on a complete
log line it cannot read when that line is JSON or valid records follow it, and says so; an older release cuts such a line off as if it were a crash tear. To go back:

1. Stop using the new op (for `acquire_many`, clients fall back to `holdAll`, or start the nodes with
   `--disable-acquire-many`).
2. Keep the cluster running until Raft has taken a snapshot past the last use and purged the log before it.
3. Then downgrade node by node.

### Keep the nodes alike

Two things must be the same on every node, and the nodes now check each other every 2 s and report, never refuse:

- **Engine settings** (`--max-records`, the key, queue and window limits and the like). Every node applies the same log
  with its own flags, so a set one node refuses and another takes leaves them with different state. Start every node
  with identical flags. `dibs_peer_config_mismatches` is the number of other nodes that report different settings; alert
  on it being above 0, and the node logs a line when it changes.
- **Clocks.** The leader stamps the time on each entry. After a failover to a node whose clock is ahead, plain leases
  end early by the difference. Run NTP or chrony on every node. `dibs_peer_clock_skew_ms` is the largest difference to
  another node; alert above a second (the node also logs when it passes one).

A node that does not report (an older build) counts as neither.

A node whose disk fails (full, read-only, fsync error) does not stay up half
working: it writes a message to stderr and exits with code 2, and the other
nodes elect a leader and go on. Run it under a supervisor (systemd
`Restart=on-failure`, the Windows Service recovery actions, the container
restart policy); on start it drops a torn last record from the journal. Free
the disk first, or it will stop again. A single node (`--data` without
`--peers`) that cannot write its snapshot counts `dibs_snapshot_failures_total`,
keeps the last good snapshot, retries on the next interval and keeps serving;
alert on that counter.

Peer connections that go quiet are closed after 60 s, and a peer that stops
reading its answers is cut off after 2 s. A node that dies without closing its
connection (power loss, a dropped route) therefore leaves nothing behind on the
others; when it returns it reconnects.
A peer message may be up to 4 MiB (a snapshot goes in chunks of 256 KiB, hex encoded, and the
receiver gathers up to 4 GiB of them) and the shared-secret line 4 KiB; a longer line closes
the connection.
