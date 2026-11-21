---
name: dibs-integrate
description: Wire Dibs (ownership + FIFO queue for records edited by humans, agents and jobs) into an existing app. Use when asked to add record locking, edit presence, "who is editing this", queued writes, or Dibs to a codebase.
---

# Integrate Dibs

Follow `docs/integrate.md` in the Dibs repo, in order. This file is the short
version for an agent working in the *integrating* repo.

## Non-negotiable
- Never remove or weaken the app's optimistic version check (`row_version`,
  ETag/`If-Match`). Dibs orders work; the check is correctness (ADR 0003).
- If Dibs is unreachable, governed writes fail closed (503). Reads keep working.

## Steps
1. **Key map.** List every write path (UI, API, agent tools, jobs, imports).
   For each, name the version it checks: that root is the key, `type/id`
   (tenant prefix if needed). Write the table into the repo. Rules: `docs/scoping.md`.
2. **Dev server.** `dibsd --dev` prints `dibsd: listening on 127.0.0.1:PORT`.
   Tests start one per run. Verify with `dibs --addr ... ping`.
3. **Wrap writes.** `hold(key, window)` around the write, then report
   `{new version, fields}`. Stop when the lease is lost. No SDK for the
   language? Use `dibs acquire KEY --hold --version V -- CMD` or the NDJSON
   protocol (`docs/protocol.md`).
4. **Presence.** On view screens `observe(key, fields)`; relay events through
   the backend, never browser-to-Dibs. On a gap, re-read from the database.
5. **Bulk/read/create paths.** Bulk: `status_many`, skip held keys. Create:
   mint the ID first, then hold. Append-only: nothing.
6. **Tests** against `dibsd --dev [--manual-clock]`: two writers queue; expired
   lease's late write is rejected by the version check; a Dibs-bypassing write
   is rejected; Dibs down gives 503; viewer sees `changed`.

## Done when
Every write path is in the key map, each governed one is wrapped, the five
tests pass, and `dibs watch KEY` shows the events your UI reacts to.

## Debugging
`dibs status KEY`, `dibs watch KEY`, `dibs --json ...`. Exit codes: 1 server
error, 3 Dibs unreachable, 70 lease lost, 75 wait timed out.
