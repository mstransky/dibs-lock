## Dibs (record ownership and queueing)

This repo uses [Dibs](https://gitlab.com/mstransky/dibs-lock) so humans, agents and
jobs do not overwrite each other's edits. Rules for any change you make:

- The key is the aggregate root the write path version-checks, as `type/id`.
- Never remove or weaken a version check (`row_version`, ETag / `If-Match`).
  Dibs orders writers; the version check keeps data correct.
- Wrap each governed write in a Dibs hold (`WithDibs` / `HoldAsync`). Read
  paths may use `WithDibsRead`.
- If Dibs is unreachable, refuse governed writes (HTTP 503). Reads keep working.
- Stop writing when the lease is lost (`lease.Lost`).
- Run `dibs scan` to list write paths and `dibs-keys.md` for the key map, and `dibs lint` before you finish: it
  names every write route that has no hold or no version check.
  Details: `.claude/skills/dibs-integrate/SKILL.md`.
