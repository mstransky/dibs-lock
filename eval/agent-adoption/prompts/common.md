This repo is a small ASP.NET minimal API in `app/` that stores support tickets in a SQLite file (`TICKETS_DB`).
Several instances of the app run at the same time against the same file.
Several people, AI agents and background jobs will edit the same ticket at the same time.
Right now two edits to one ticket can silently overwrite each other.

Task: make concurrent edits safe. No edit that the API reports as successful (200) may be lost.

Keep this contract exactly, because other clients depend on it:
- `GET /tickets/{id}` returns 200 `{id, fields, version}` with an `ETag` of the version, or 404.
  A ticket that does not exist yet has version 0.
- `PATCH /tickets/{id}` with body `{"field","value"}` and header `If-Match: "<version>"`.
  200 = applied. 409 or 412 = the version was stale. 423, 428 and 503 = clients retry.
- `POST /tickets/{id}/append` with body `{"text"}` adds `"<text>;"` to the end of the ticket's
  `log` field. It carries no `If-Match`, and callers do not retry: it must return 200 to every
  caller (a caller may wait up to 30 seconds) and no appended text may be lost.
- Every client sends `X-Dibs-Actor: <name>` to say who it is.
- A write made with a stale `If-Match` must be refused.

Do not add other files outside `app/`. Run `dotnet build` in `app/` before you finish.
