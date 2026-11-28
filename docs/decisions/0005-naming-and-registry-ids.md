---
type: decision
title: One package name, dibs-lock, on every registry
description: The product is Dibs. Every client package uses the same ID, dibs-lock, because plain "dibs" is taken on crates.io, npm and PyPI.
timestamp: 2026-10-24
---

# 0005 — Naming and registry IDs

## Status
Accepted (re-check availability before the first publish).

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
| Maven | artifactId `dibs-lock` |
| GitHub repo | `dibs-lock` |

## Consequences
The product name stays short. One name to search, install and cite on every platform. Only the language-level
names differ where the language forces it (C# namespace `Dibs`, Python module
`dibs_lock`). Re-check NuGet and Maven availability before the first publish.
