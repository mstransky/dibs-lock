# Going public: settings and launch text

Text to paste when the project goes public. Nothing here has been posted or set. The checklist is in
[roadmap.md](roadmap.md) ("Before going public"). Numbers always go with their hardware and spread
([performance.md](performance.md)).

## GitLab project settings

**Description** (GitLab allows up to 250 characters):

> Who is editing this record, who is next, and did it change while I was watching? Small HA lock-and-FIFO-queue server for humans, AI agents and jobs. Rust, Raft, SDKs for .NET, Java, Python, TypeScript. Your version check stays the guarantee.

**Topics:** `distributed-lock`, `lock`, `lease`, `queue`, `fifo`, `raft`, `rust`, `coordination`, `concurrency`,
`optimistic-locking`, `ai-agents`, `multi-agent`, `collaborative-editing`, `presence`, `dotnet`, `java`, `python`,
`typescript`.

**Settings:** Issues on, Wiki off (the docs live in the repo), protect `main`, container registry on, Pages on.
Pipeline schedules: `bench`, `audit`, `soak` and `fuzz` run only from a schedule (weekly is enough).

## Mirror

A push mirror to a read-only copy gets the project found by search and by lists that look there first. Put
"Development happens on GitLab: <canonical URL>" at the top of the mirror's description, send issues to GitLab, and
keep `repository` in the package manifests pointing at GitLab.

**Status (2026-12-01):** the push mirror is set up and syncing to a **private** GitHub repo (fine-grained token, contents
write on that one repo only, one-year expiry: renew before it ends, an expired token stops the sync silently except for
a red error on the mirror row). On launch day: make GitLab public first, then GitHub (Settings, Danger zone, Change
visibility), then add the "Development happens on GitLab" line to the GitHub description and turn its Issues off.

## Launch post (draft)

**Title:** Dibs: who is editing this record, who is next, and did it change while I was watching?

> Two people, or a person and an agent, open the same record. One saves, the other saves over it. A version check
> catches the second write, but only after the work is done, and nobody knew who was in there or who was next.
>
> Dibs is a small server that answers: who owns this record right now, who is waiting and in what order, and did it
> change while I was watching? An actor calls dibs on a key and becomes the owner (a renewable lease) or joins a FIFO
> queue. When the owner finishes, the next one is told. Viewers say they are looking without blocking anyone, and get
> an event when the owner saves a change.
>
> What it is not: it does not make writes correct. Your database's version check stays mandatory; Dibs only orders the
> work and tells people what is going on ([ADR 0003](decisions/0003-report-not-gatekeep.md)). If one app on one
> Postgres is all you have, an advisory lock may be enough; see [compare.md](compare.md) for when to stay with
> Redis, Postgres or etcd.
>
> Try it in five minutes: [quickstart.md](quickstart.md). The runnable demo has two agents editing one file: without
> Dibs one edit is lost, with Dibs both survive.
>
> State of the project: young, one maintainer, no production use, no external security review yet (an AI-assisted audit found and fixed four issues; see docs/security.md). Tested with a
> deterministic core, fault injection and a soak run: two 24-hour three-node runs with kills, link cuts and slow disks on a laptop (Core i7-1185G7): the first ended with one unexplained "two owners" violation, the rerun passed with 30 million cycles, 1,312 kills and no violation.
> Feedback I would value: the wire protocol, the queue rules, and the agent kit.

**Where, spread over about two weeks, one post each, after the release page and the quick start work for someone
other than the author:** Show HN (`Show HN: Dibs - who is editing this record, who is next (Rust, Raft)`, a weekday
morning, stay for the comments), r/rust, This Week in Rust, the Rust users forum, and agent-builder communities (lead
with the demo, not the product). Read each place's self-promotion rules first.

**Do not:** say "production-ready", "battle-tested", "Jepsen-tested" or "faster than Redis"; claim MCP support; say
agents do better with Dibs (the evaluation in [agent-eval.md](agent-eval.md) did not show that); ask for upvotes; post to
many channels on one day. When someone says "just use Postgres" or "that is not Redlock", link the comparison page and
agree where they are right.
