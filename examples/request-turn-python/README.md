# Request for turn (Python)

You are waiting for a record and it is urgent. You cannot take it, and Dibs will not break the owner's hold for you.
You can **ask**: a request with a reason and the time you need, which the owner (and everyone watching) hears at once
([ADR 0013](../../docs/decisions/0013-request-for-turn.md)). The owner accepts, declines with a note, or says nothing
and the request lapses after 10 minutes.

```sh
dibsd --dev --listen 127.0.0.1:7878 --request-gap-ms 0 &
pip install -e ../../sdk/python
python demo.py
```

`--request-gap-ms 0` only lets the demo ask twice in a row; by default a claim may replace its request after 30 s.

The demo plays three actors in about 100 lines:

1. **Ann** holds `report/42` and `observe`s it, so her screen can react.
2. **Ben** queues, reads his own token from `queue`, and calls `request_turn(key, token, reason=..., need=...)`.
   Ann's stream gets `turn_requested` with the reason.
3. Ann **declines** with `decline_turn(key, lease.token, ben_token, note="after lunch")`. Ben hears `turn_declined`
   and keeps his place; Ann keeps her lease.
4. Ben asks again and Ann **accepts** with the `delegate` she already had: `lease.delegate(ben_token)`. She is
   suspended, not expired, and gets the key back when Ben releases.
5. An **administrator** (`+break` with an auth file) lists open requests with `requests(prefix)` and ends a hold with
   `break_(key, then=token)`, naming who goes next (the grant says `why: admin`, the audit log names the
   administrator).

The same story in [TypeScript](../request-turn-typescript/) and [.NET](../request-turn-dotnet/).

What to copy into your own code:

- The waiter needs only its own token: `[w["token"] for w in client.queue(key) if w["actor"] == me]`.
- The owner side is an `observe` handler for `turn_requested` that shows a button: accept is `lease.delegate(token)`,
  no is `decline_turn(...)`. Silence is a valid answer.
- `reason` is capped at 280 bytes and one request is open per claim; a second one inside `--request-gap-ms` is
  refused with `limit_exceeded`.
- A reservation owner (offline work) cannot delegate. The request still shows the time left, and only an
  administrator can end it.
- Over HTTP a page uses `POST /dibs/request-turn` and `POST /dibs/leases/{id}/decline` (expose mode `all`);
  `break` and `requests` are not exposed.

Dibs never decides who is right: your own write still carries a version check
([ADR 0003](../../docs/decisions/0003-report-not-gatekeep.md)).
