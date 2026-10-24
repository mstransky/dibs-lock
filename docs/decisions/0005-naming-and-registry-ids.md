---
type: decision
title: Product name "Dibs" with qualified registry IDs
description: The product is Dibs. Package IDs are qualified because plain "dibs" is taken on crates.io, npm and PyPI.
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
| npm | `dibs-lock` |
| NuGet | `Dibs.Client` |
| PyPI | `dibs-lock` (import name `dibs_lock`) |
| GitHub repo | `dibs-lock` |

## Consequences
The product name stays short. The package IDs are consistent and unambiguous.
