---
type: decision
title: Newline-delimited JSON over TCP as the v0 wire protocol
description: One persistent TCP connection per client that carries requests, replies and pushed events as NDJSON. It is easy to implement in any language, and a binary framing is deferred.
timestamp: 2026-10-24
---

# 0004 — NDJSON over TCP

## Status
Accepted for v0.

## Context
The protocol needs request/reply plus server push (grants and changes go to
waiters), and three SDKs to start (TypeScript, .NET, Python), with more later.
It has to be fast without a code-generation toolchain.

## Decision
- A persistent TCP connection with `TCP_NODELAY`. Each request is one JSON
  object per line, with an `id` that the reply echoes. Events carry an `event`
  field and no `id`.
- A reply is written before the events it caused. The server coalesces queued
  lines into one write.
- Subscriptions are tied to the connection. When the connection drops, the
  subscriptions go with it, but claims do not: claims end only by
  release/leave/expiry.

## Alternatives rejected
- **gRPC.** Codegen and an HTTP/2 stack in every SDK, and streaming is awkward
  for browser-adjacent use. It may be added later as a second front end.
- **HTTP + SSE/WebSocket.** Heavier per operation and needs two channels.
  WebSocket may be added later for the TypeScript browser helper (via the app backend).

## Consequences
- An SDK can be written in about 200 lines, and the protocol is debuggable with `nc`.
- JSON parsing costs microseconds, small next to the RTT. A length-prefixed
  binary framing remains an option (v1) if benchmarks show it matters.
- v1 adds: `not_leader{leader}` redirects, and an auth token on connect.
