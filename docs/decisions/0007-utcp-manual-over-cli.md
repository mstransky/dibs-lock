---
type: decision
title: Agents reach Dibs through a UTCP manual of CLI call templates
description: Publish a UTCP manual whose tools call the dibs CLI. No MCP wrapper server and no new wire protocol. A native TCP template is deferred until UTCP defines one.
timestamp: 2026-11-21
---

# 0007 — UTCP manual over the CLI

## Status
Accepted.

## Context
Agents should be able to use Dibs without an SDK. UTCP lets a provider publish
a manual of tools, each with a call template that tells the client how to
reach the service natively, with no wrapper server in between.

Checked against the UTCP specification repository (manual `utcp_version`
`1.0.1`): the call template types are `http`, `sse`, `cli`, `text` and `mcp`.
**There is no `tcp` template.** A custom `call_template_type` needs a plugin in
every client, which defeats the point. `dibsd` speaks NDJSON over TCP
([ADR 0004](0004-ndjson-tcp-protocol.md)), so a manual cannot describe it
directly.

A UTCP tool call is stateless, and a claim has a lease. The two fit together
because claims are server state, not connection state (ADR 0004), and every
call after `acquire` names its `token`.

## Decision
- Ship `utcp/dibs-manual.json`, loaded by a client through a `text` call
  template (or copied into its config). Every tool uses a `cli` call template
  that runs the `dibs` binary with `--json`. `DIBS_ADDR` selects the server.
- Tools: `dibs_acquire`, `dibs_renew`, `dibs_release`,
  `dibs_release_with_change`, `dibs_leave`, `dibs_status`, `dibs_status_many`,
  `dibs_outcome`. The agent holds the `token` between calls, renews before the
  window ends, and releases when done. A window that outlasts the agent's
  think time is the agent's choice; an unrenewed claim lapses like any other.
- `dibs_acquire` runs `acquire --wait --wait-timeout`, so a queued call
  returns only when granted (and acknowledged) or after the timeout, when it
  has already left the queue. The tool never leaves a hidden waiter behind.
- Only required inputs, no optional arguments: the spec does not say how an
  unfilled `UTCP_ARG` placeholder behaves. A variant needing optional input is
  a separate tool (`dibs_release_with_change`).
- Every string input carries a JSON Schema `pattern` that excludes shell
  metacharacters and whitespace, because `UTCP_ARG` values are substituted
  into a command line and the spec doesn't promise escaping.
- Not exposed: `watch` and `observe` (they run until stopped, which a tool
  call can't), `delegate`, `reprioritize`, `set_policy` (operator actions).
- `dibs --hold -- CMD` stays the answer for a *script* that wants the lock
  around a command. It is not a tool, since it would run arbitrary commands.
- The manual is data. A test expands every tool's command and runs it against
  `dibsd --dev`, so the manual can't drift from the CLI.

## Alternatives rejected
- **MCP server.** A second long-lived process that must hold connections and
  renew leases for stateless callers. The UTCP route needs none of that.
- **Custom `dibs_tcp` call template.** Needs a plugin in every client.
- **An HTTP front end for UTCP `http` templates.** Would add a second
  protocol to `dibsd` for one consumer. Revisit with the monitoring listener
  (roadmap M5) if agents need it.

## Consequences
- Works with any stock UTCP client that can run a local command, so the agent
  host needs `dibs` installed.
- An agent that stops renewing loses the key after its window, by design
  (rule 6). Fencing: pass `token` to anything downstream that must reject an
  older holder.
- If UTCP adds a TCP template, or a plugin appears, add a second manual that
  speaks to `dibsd` directly. Same tools, same names.

## Addendum: the `utcp-socket` plugin
The UTCP 1.x spec has no `tcp` template, but the Python plugin `utcp-socket`
(1.1.1, marked incomplete) adds `tcp` and `udp` ones. It opens one connection
per call, so a queued `acquire` would have to be polled with `status` and
`renew`, and it exists for Python only. The CLI manual stays the default. A
direct-TCP manual is optional, once the plugin matures or another language gets one.

## Addendum: checked with the real client
`utcp` 1.2.0 + `utcp-cli` + `utcp-file` loads the manual and runs acquire,
status, release with a change, outcome and idle (`utcp/check_with_client.py`).
Two client-side details: the manual's call template must set
`allowed_communication_protocols: ["cli"]`, and `${DIBS_ADDR}` is looked up as
`<manual name>_DIBS_ADDR` (for example `dibs_DIBS_ADDR`). The 1.x manual has
no `info` block, so there is none.
