# Agentic coding

Notes for building Dibs with coding agents, and for agents that wire Dibs
into an app.

## Building Dibs with agents

**Work items**
- Every roadmap item is sized for one agent, and ends with a **Done when**
  check the agent can run itself. Give the item text verbatim to the agent.
- A Done when check includes an **end-to-end check against a running
  `dibsd`**, not only unit tests. Wire-level wiring compiles fine and is
  still wrong.

**Design before code**
- A change to a rule in `docs/design.md` or to an ADR is design work. Grill
  it first (`/grilling`, a cheaper model is fine), write or amend the ADR,
  and only then hand out code.
- Every new protocol op needs a reason in an ADR. Keep the protocol small.

**Running agents**
- Run agents in parallel only when they touch different files. Items that
  change `dibs-core/src/lib.rs`, `tests.rs` or `docs/protocol.md` run one
  after another (or in separate worktrees, merged by the lead).
- Delegated agents don't commit. The lead reviews the diff, runs
  `cargo fmt`, `cargo clippy --all-targets` and `cargo test`, does its own
  end-to-end probe, then commits.

**Brief for a delegated agent**
1. Read `CLAUDE.md`, `README.md`, `docs/design.md`, `docs/protocol.md`,
   `docs/decisions/`.
2. Implement roadmap item X exactly; state which uncommitted work to build
   on.
3. Keep `dibs-core` pure (ADR 0001). Write tests in `src/tests.rs` in the
   existing style. Update `docs/protocol.md` in the same change.
4. Run fmt, clippy (0 warnings), test and an end-to-end script. Don't commit.
5. Report the files changed, design choices, test counts and e2e output.

**Review checklist for the lead**
- Old snapshots still load (`#[serde(default)]` on new state).
- Reply written before the events it caused.
- No clock or I/O in the core.
- The docs match the code.
- Help/usage text is intact. A delegated change once broke it, and only a
  review caught it.

## SDKs built by agents

The conformance fixtures ([testing.md](testing.md)) are the spec. An agent
building the .NET or Java SDK needs [sdk-spec.md](sdk-spec.md), the
fixtures and `dibsd --dev --manual-clock`. Nothing else. Its loop:
implement, run fixtures, fix, until they all pass. Then build the sample
app.

## Integrating Dibs into an app with an agent

An agent that adds Dibs to an existing backend follows these steps. They
ship as `skills/dibs-integrate/SKILL.md`.

1. **Scope.** Build the write path table and key map ([scoping.md](scoping.md)).
   Stop and ask the human about any path with no version check.
2. **Declare.** Add `[DibsScope]`/`@DibsScope` on roots, `[DibsRoot]`/`@DibsRoot`
   on children, and `Exempt` on append-only rows. Add the scoping test.
3. **Version bump.** Register the root-version interceptor (EF Core) or
   listener (JPA). Prove it with a test that changes a child row only.
4. **Wrap writes.** Interactive edits use `hold` for the edit session.
   Commands and jobs use `hold` with `class: short` around the
   read-check-write. Bulk paths use `statusMany` and skip held keys.
5. **Observe.** Edit and view screens call `observe` through the backend
   and push events to the browser over the app's existing live channel.
6. **Test.** Add the six app scenarios from testing.md, using
   `DibsTestServer`.
7. **Deploy.** Add the service definition for the target OS
   ([deploy.md](deploy.md)).

Rules for the integrating agent:
- Never remove or weaken a version check to "simplify" because Dibs is
  present (ADR 0003).
- Never build key strings at call sites. Use the resolver.
- Fail closed only for governed writes. Reads never depend on Dibs.
