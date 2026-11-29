# Changelog

Versions are git tags. Until 1.0 the wire protocol (`docs/protocol.md`) and the SDK APIs may still change; every change
to the protocol is listed here.

## 0.1.1 (2026-11-29)

- Container image for linux/amd64 and linux/arm64 (`FROM scratch`, about 9 MB, runs as an unprivileged user), published
  as one multi-platform tag on tags.
- Windows build and a Windows service (`dibsd-service`) that restarts `dibsd`; a smoke test runs on tags.
- Helm chart fixed: it passed `--listen=ADDR`, which `dibsd` rejects, so the pod crash-looped. Tried on k3s.
- `dibsd` listens with a queue of 4,096 connections, so 2,000 clients connecting at once are no longer dropped.
- Tests: the random-sequence model now covers delegation and viewers; an arm64 test job.
- Maven: every Java module deploys, in dependency order.
- Docs: the animated overview and an "Add it to your code" section in the README, ADR 0011 (no advisory level), and the
  second round of measurements on real servers (`docs/performance.md`: leader stall, leader kill, 2,000 clients, a
  one-hour soak).

## 0.1.0 (2026-11-28)

First tagged version: the in-memory engine with FIFO queues, delegation, viewers and urgency, `dibsd` as a single node
or a three-node Raft cluster, TLS and auth, metrics, the `dibs` command line, SDKs for .NET, Java, Python and
TypeScript, and the documentation.
