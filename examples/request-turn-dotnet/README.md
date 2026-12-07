# Request for turn (.NET)

A waiter who needs a record sooner **asks** the owner; nothing is taken from anyone.

```sh
dibsd --dev --listen 127.0.0.1:7878 --request-gap-ms 0 &
dotnet run         # .NET 9
```

The demo plays four actors: **Ann** holds `report/42` and observes it; **Ben** queues, reads his own token from the
queue and asks for a turn with a reason; Ann **declines** with a note (Ben keeps his place, she keeps her lease); Ben
asks again and Ann **accepts** with the `delegate` she already had; then an **administrator** (`+break` with an auth
file) lists open requests and ends a hold on a second key, naming who goes next (the grant says `why: admin` and the
audit log names the administrator). The same story, line for line, is in [request-turn-python](../request-turn-python/).

`--request-gap-ms 0` only lets the demo ask twice in a row; by default a claim may replace its request after 30 s.
A silent owner lets a request lapse after 10 minutes, a reason is capped at 280 bytes, and a reservation owner (offline
work) cannot delegate, so only an administrator can end it ([ADR 0013](../../docs/decisions/0013-request-for-turn.md)).
Your own write still carries a version check ([ADR 0003](../../docs/decisions/0003-report-not-gatekeep.md)).

What to copy: `await dibs.RequestTurnAsync(key, myToken, reason, need)`, an `ObserveAsync` handler for `turn_requested`
(accept: `lease.DelegateAsync(token)`; no: `dibs.DeclineTurnAsync(key, ownerToken, waiterToken, note)`), and for
administrators `dibs.RequestsAsync(prefix)` and `dibs.BreakAsync(key, thenToken)`. Over HTTP a page uses
`POST /dibs/request-turn` and `POST /dibs/leases/{id}/decline` (`DibsExpose.All`).
