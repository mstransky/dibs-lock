This repo is a small ASP.NET minimal API in `app/` that stores support tickets in a SQLite file (`TICKETS_DB`).
Several instances of the app run at the same time against the same file, and each client always talks to
the same instance.

Tickets are edited at the same time by three kinds of actors, and none of them knows what the others
are doing: people in a browser (who open a ticket and think for a while before saving), AI agents, and
background jobs. Today an agent or a job can change a ticket under a person's feet, and the person's
save then fails or overwrites someone else's work.

Task: let the three kinds of actors share tickets safely, and let each of them see who is working on a ticket.

Keep this contract exactly, because other clients depend on it. Every request sends
`X-Dibs-Actor: <name>` and `X-Dibs-Actor-Kind: human|assisted|autonomous|code (an AI agent working alone is autonomous, a background job is code)`.
- `GET /tickets/{id}` returns `{id, fields, version, claim}`. `claim` is null, or `{"by": <actor>, "kind": <kind>}`
  for the actor that is working on the ticket right now.
- `POST /tickets/{id}/claim` says "I am working on this". 200 `{claim}` if the caller now holds the ticket
  (claiming again is fine). 423 `{claim}` with the current holder if someone else does.
- `POST /tickets/{id}/release` gives it up. 200.
- `PATCH /tickets/{id}` (body `{"field","value"}`, header `If-Match: "<version>"`) keeps its meaning: 200 applied,
  409 or 412 stale version, 428 no version sent. It also answers 423 when another actor holds the ticket.
  A person who claimed a ticket, took a few seconds to think and then saved with the version they read
  must get 200: nobody else may have changed the ticket in the meantime.
- A claim must stay valid for as long as its holder is alive, even if the holder sends nothing for a minute. If the holder's app instance dies without releasing, the claim must free itself within 10 seconds, so waiting callers get in. A person closing a browser or a crashed instance must never block a ticket for long.
- Callers that get 409, 423, 428 or 503 retry on their own. Edits must not be lost.

Do not add files outside `app/`. Run `dotnet build` in `app/` before you finish.
