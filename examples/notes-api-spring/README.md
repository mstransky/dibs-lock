# Notes API: Spring Boot + Spring Data JPA

A small notes service with one dependency on Dibs. It shows the three things an app needs:

| You write | Where | What it does |
|---|---|---|
| `dibs.endpoint=127.0.0.1:7878` | `application.properties` | switches Dibs on |
| `@Held("note/{id}")` | `Notes.edit` | nobody else edits note `{id}` while the method runs |
| `@DibsScope("note")` on the root, `@DibsRoot` on the child's back-reference | `Note`, `Comment` | a comment raises the note's `@Version`, so an editor with a stale copy fails its check |

Your own version check stays: `Notes.edit` still compares the version the caller saw. Dibs is a place in line, never a proof
(ADR 0003).

- `edit` uses `queue = false`: a held note answers `DibsException.Busy`, which the controller turns into `423`.
- `comment` queues for up to 10 s behind the current editor instead of failing.
- Dibs unreachable: `DibsException.Unavailable`, which the controller turns into `503` (writes fail closed).

## Run the tests

```
cd sdk/java && mvn -B -q install            # the client
for m in jpa spring starter starter-test; do (cd $m && mvn -B -q install); done
cd ../../examples/notes-api-spring && mvn -B test
```

The test starts a private `dibsd` (`DibsTestServer`, from `dibs-spring-boot-starter-test`'s JUnit module) and points
`dibs.endpoint` at it. It needs `target/debug/dibsd` (run `cargo build` once) or a bundled binary.
