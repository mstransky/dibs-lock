# Dibs

**Who is editing this record, who is next, and did it change while I was watching?**

Dibs is a small, fast, in-memory service for records that humans, AI agents and background jobs edit. A caller either
owns a record (a renewable lease) or waits in a first-come queue; viewers can watch without blocking anyone. Your
database's version check stays the guarantee that a write is correct
([ADR 0003](decisions/0003-report-not-gatekeep.md)).

[How Dibs works (animated)](how-dibs-works.html){ .md-button .md-button--primary }
[A day with Dibs (story)](a-day-with-dibs.html){ .md-button }
[Quick start (5 minutes)](quickstart.md){ .md-button }

## Where to go

| I want to... | Read |
|---|---|
| Try it in five minutes | [Quick start](quickstart.md) |
| See how it works, with animation | [How Dibs works](how-dibs-works.html), or follow one record through a day in [A day with Dibs](a-day-with-dibs.html) |
| Decide whether I need it at all | [Dibs or a lock column?](vs-soft-lock.md), [alternatives](compare.md) |
| Use it from TypeScript, Python, Java or C# | [SDKs](sdks.md) |
| Add it to a web app | [Integrate](integrate.md) |
| Run it for real (single node, cluster, TLS) | [Deploy](deploy.md) and [security](security.md) |
| Use it with AI agents | [Dibs for AI agents](for-agents.md) |
| Write my own client | [Wire protocol](protocol.md) and [SDK spec](sdk-spec.md) |
| Know why it is built this way | [Design rules](design.md) and [decisions](decisions/0001-rust-core-deterministic-state-machine.md) |
| See what was measured | [Performance](performance.md) and [testing](testing.md) |

## Examples

Runnable examples live in the repository:

- [Two agents editing one file](https://gitlab.com/mstransky/dibs-lock/-/tree/main/examples/two-agents-python): without
  Dibs one edit is lost, with Dibs both survive (Python, standard library only).
- [Hello Dibs, .NET](https://gitlab.com/mstransky/dibs-lock/-/tree/main/examples/hello-dibs-dotnet): a small web
  page with a browser.
- [Notes sidecar, React and TypeScript](https://gitlab.com/mstransky/dibs-lock/-/tree/main/examples/notes-sidecar-react-ts)
- [Notes API, Spring](https://gitlab.com/mstransky/dibs-lock/-/tree/main/examples/notes-api-spring) and
  [Notes API, .NET](https://gitlab.com/mstransky/dibs-lock/-/tree/main/examples/notes-api-dotnet)
- [All examples](https://gitlab.com/mstransky/dibs-lock/-/tree/main/examples)

## Honest status

Dibs is young and maintained by one person. There is no production use and no external security review yet. See the
[roadmap](roadmap.md) for what is missing, and [performance](performance.md) for numbers with their hardware and
spread.
