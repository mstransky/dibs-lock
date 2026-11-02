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

CI builds all three on every tag and runs the conformance suite on Linux and
Windows runners. Container image: `FROM scratch`, the musl binary, listening
on port 7878, with `/data` as a volume.

## Linux: systemd

```ini
[Unit]
Description=Dibs coordination service
After=network-online.target

[Service]
ExecStart=/usr/local/bin/dibsd --listen 0.0.0.0:7878 --data /var/lib/dibs
DynamicUser=yes
StateDirectory=dibs
Restart=always

[Install]
WantedBy=multi-user.target
```

## Windows Server: Windows Service

A plain console binary can't answer the Service Control Manager, so
`dibsd` needs service mode (roadmap M4, using the `windows-service` crate):

```powershell
dibsd.exe service install --listen 0.0.0.0:7878 --data C:\ProgramData\Dibs
Start-Service dibsd
```

- Runs as `NT SERVICE\dibsd` (virtual account), with write access only to
  the data directory.
- Logs to the Windows Event Log in service mode, and to stdout otherwise.
- Firewall: open TCP 7878 for the backend hosts only.

Until service mode lands, run it under any service wrapper.

## Network and security

- Only backends connect. Browsers and end-user clients never do; they go
  through the app's backend (and its WebSocket for live updates).
- Planned for v1: an auth token on connect, and optional TLS. Until then,
  keep it on a private network segment.

## HA (milestone 2)

Run 3 nodes (tolerates 1 failure) or 5 (tolerates 2), each with its own
local data directory. Keep all nodes on the same OS family and version.
Clients get the full endpoint list.
