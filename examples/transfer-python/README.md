# Several records in one task (Python)

A transfer touches two accounts, a refactor touches ten files. Taking the keys one at a time can deadlock when two callers
take them in opposite order. `hold_all` / `guard_all` take the whole set or nothing, in sorted order, and never wait. On a
0.6 server the set is one step (`acquire_many`, [ADR 0014](../../docs/decisions/0014-acquire-many.md)); on an older server the SDK takes the
keys one by one with the same result for the caller.

```sh
dibsd --dev --listen 127.0.0.1:7878 &
pip install -e ../../sdk/python
python demo.py
```

What to copy into your own code:

- `with client.guard_all(keys):` around the write. It releases what it took, also on an error.
- `except DibsBusyAll as e:` and `e.blocked`: every blocked key with its owner and the time left, so you can say who is in the way.
- A key the same actor already holds is reused and never released by the call.

The same calls exist in the other SDKs: `holdAll` (TypeScript, Java) and `HoldAllAsync` (.NET). Your save still carries a
version check ([ADR 0003](../../docs/decisions/0003-report-not-gatekeep.md)).
