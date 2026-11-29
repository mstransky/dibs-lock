# Security policy

Dibs is young: it has had no external security review yet, and the README says so. Treat it as a service for a private
network (see `docs/security.md` for TLS, authentication, limits and the threat model).

## Reporting a vulnerability

Please do not open a public issue. Either:

- open a **confidential** issue in this project (tick "This issue is confidential"), or
- write to stransky.michal@gmail.com.

Say what you found, how to reproduce it and which version (a tag name or commit is enough). I will
answer within 7 days, say whether I can reproduce it and when a fix is likely. Reports are fixed first and described in
the changelog afterwards; credit is given if you want it.

## What counts

A way to read or change state without the right credentials, to take another actor's key, to crash or stall `dibsd`
with a small request, to corrupt a snapshot or journal, or a mistake in the TLS or auth code. Dibs never promises that a
write is correct (ADR 0003: the caller's version check stays mandatory), so "two writers raced" is not a Dibs
vulnerability unless Dibs granted the same key to both.

## Supported versions

Only the latest tag gets fixes while the project is at 0.x.
