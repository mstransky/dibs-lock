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
- Planned for v1: an auth token on connect, and optional TLS. Until then,
  keep it on a private network segment.

## HA (milestone 3)

Run 3 nodes (tolerates 1 failure) or 5 (tolerates 2), each with its own
local data directory. Keep all nodes on the same OS family and version.
Clients get the full endpoint list.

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
