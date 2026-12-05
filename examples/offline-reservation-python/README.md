# Offline reservation (Python)

A person edits on a train, an agent runs a long task, a laptop closes for a night. A lease would lapse without
heartbeats, so the key would pass to the next waiter. A **reservation** keeps it ([ADR 0012](../../docs/decisions/0012-offline-reservations.md)):
no heartbeat, a fixed end, a server cap and a total limit, and everyone queued behind it can see the time left.

```sh
dibsd --dev --listen 127.0.0.1:7878 &
pip install -e ../../sdk/python
python demo.py
```

The demo shows the whole life of one reservation in about 50 lines: Alice reserves and "goes offline", Bob queues and
sees the time left, Alice comes back, extends, saves and releases, and Bob is granted the key.

What to copy into your own code:

- `lease.reserve(seconds)` after a normal `hold`. Store `key` and `token` next to the draft.
- `client.extend(key, token, seconds)` when the person returns, from any device of the same actor.
- `client.release(key, token, version=...)` after your own version-checked save.
- `client.reservation(key)` for the "reserved, N minutes left" message.

With an auth file the secret needs `+reserve`; an administrator with `+break` can end a reservation (`dibs break KEY`).
A reservation is never permanent: the server caps each grant (12 h) and the total from the first grant (7 days), and
`set_policy` can lower the total per key prefix. Your save still carries a version check
([ADR 0003](../../docs/decisions/0003-report-not-gatekeep.md)).
