# Choosing keys (concurrency scope)

A Dibs **key** names one unit of concurrency. Getting the key wrong is the
most common integration mistake. Make it too coarse and actors wait for no
reason. Make it too fine and one write spans several keys, so the ordering
Dibs gives you no longer covers the invariant you care about.

## The rule

> **The key is whatever your version check checks.**

Every governed write already has an optimistic check
(`WHERE id = ? AND row_version = ?`, ETag, `If-Match`). The row that carries
that version is the **aggregate root**, and its identity is the key. If you
can't say which version a write checks, fix that first. Dibs can't help
until then (ADR 0003).

## Procedure

Do this once per system, and again whenever a new write path appears.

1. **List the write paths.** Include UI saves, API commands, jobs, agent tools
   and sync/import. One row per path in a table.
2. **For each path, write down the version it checks.** That row's type is
   the aggregate root. Child rows (lines, details, attachments) map to their
   root.
3. **Check the invariants.** For each business rule the path must keep
   (for example "shares sum to 100%"), every row it reads must sit under the
   same root. If not, choose one of these:
   - widen the aggregate, so the root owns those rows and bumps its version
     when they change;
   - accept that the rule is checked elsewhere (a validation job or a DB
     constraint). Cross-key transactions are a non-goal.
4. **Name the key.** Use `type/id`, with a tenant prefix when tenants share
   IDs: `t42:order/981`. Use the root's stable ID only, never a natural key
   that can change.
5. **Classify each path:**

   | Path shape | Dibs use |
   |---|---|
   | Interactive edit of one root | `hold` while editing, `observe` on view |
   | Short command on one root (API, agent tool, job step) | `hold` with `class: short` |
   | Bulk / predicate write (`UPDATE … WHERE status = …`) | No hold. `status_many` first, skip held keys, retry them next run |
   | Read-only batch / report | No hold. Optionally `status_many` to skip in-flight roots |
   | Create | Mint the ID before persisting, then `hold` the new key (stops a double submit from creating two) |
   | Append-only / immutable rows (audit, outbox, results) | None |

6. **Write the result down** as a key map in the integrating repo. SDK
   resolvers are generated from it (see below).

## Granularity smells

- **"Two people can't edit unrelated tabs of the same record."** The key is
  right, but the users want field-level coexistence. Keep the key and use
  `intent` / observer `fields` so that each side *sees* the other's changes.
  Don't split the key unless the parts have their own version and lifecycle.
- **"A job waits on a human all the time."** The job is touching a root it
  doesn't need to. Either narrow the job's write, or treat it as a bulk path
  (skip and retry).
- **"One save acquires three keys."** The aggregate boundary is wrong, or
  the save does two things. Split the save, or pick the one key whose
  invariant matters and let the version checks guard the rest.
- **Lock ordering.** If a path really must hold two keys, acquire them in
  sorted key order. Don't hold one key while waiting in another key's queue
  for longer than a short window. The SDKs do this for you: `holdAll` / `guardAll` take a set in sorted order without
  queueing and give everything back if one key is busy (`docs/sdk-spec.md`).

## In code: declare the scope once

Each SDK resolves keys from a declaration on the aggregate root, so call
sites never build key strings by hand:

```csharp
[DibsScope("order")]                    // key = "order/{Id}"
public class Order { public Guid Id; public byte[] RowVersion; ... }
[DibsRoot(typeof(Order), nameof(OrderId))]  // child row → its root
public class OrderLine { public Guid OrderId; ... }
```

```java
@DibsScope("order")                     // key = "order/{id}"
@Entity class Order { @Id UUID id; @Version long version; ... }
@DibsRoot(value = Order.class, via = "orderId")
@Entity class OrderLine { UUID orderId; ... }
```

A tenant prefix comes from a single `IDibsTenantProvider` /
`DibsTenantProvider` registered once. Tests assert that every entity is
either a root, mapped to a root, or explicitly marked `@DibsExempt`. An
unmapped entity fails the build.
