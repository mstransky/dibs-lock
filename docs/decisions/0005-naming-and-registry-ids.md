---
type: decision
title: One package name, dibs-lock, on every registry
description: The product is Dibs. Every client package uses the same ID, dibs-lock, because plain "dibs" is taken on crates.io, npm and PyPI.
timestamp: 2026-10-24
---

# 0005 — Naming and registry IDs

## Status
Accepted, and confirmed by the maintainer on 2026-12-01. Availability was checked that day (see Consequences); check
again just before the first publish.

## Context
In 2026-10, `dibs` was taken on crates.io (an active Postgres toolkit), and on
npm (2015) and PyPI (2014), both abandoned. NuGet `Dibs` was free.

## Decision
| Artifact | ID |
|---|---|
| Server binary / crate | `dibsd` |
| Core crate | `dibs-core` |
| npm | `@mstransky/dibs-lock` (scoped: the registry here is GitLab's, which needs a scope) |
| NuGet | `dibs-lock` (namespace `Dibs`) |
| PyPI | `dibs-lock` (import name `dibs_lock`; a hyphen is not a valid module name) |
| Maven | groupId `io.gitlab.mstransky` (Central verifies it against the GitLab account; `dev.dibs` would need the domain dibs.dev, which is registered to someone else), artifactId `dibs-lock` |
| GitHub repo | `dibs-lock` |
| `dibs` command-line client | binary `dibs`; crate `dibs-cli` is taken on crates.io, so if it is ever published it is `dibs-lock-cli` |

## Consequences
The product name stays short. One name to search, install and cite on every platform. Only the language-level
names differ where the language forces it (C# namespace `Dibs`, Python module
`dibs_lock`). Checked on 2026-12-01: `dibs-lock`, `dibs-core`, `dibs-raft`, `dibsd` and `dibs-lock-cli` were free on crates.io, `dibs-lock`
(plain and `@mstransky`-scoped) on npm, `dibs-lock` on PyPI and NuGet. Maven Central: no artifacts under `dev.dibs` or `io.gitlab.mstransky` (2026-12-01). The Java package stays `dev.dibs`; a package need not match the group id. No crate is published by the pipeline today, so the CLI crate keeps its name until it is.
