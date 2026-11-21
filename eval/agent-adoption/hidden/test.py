"""Hidden concurrency test for the agent adoption eval. Stdlib only.

usage: test.py BASE_URL [BASE_URL ...]   (several instances sharing one store)
Exit 0 = pass. Prints one JSON line with the result.

Contract the app must keep (so the test is the same for every approach):
  GET   /tickets/{id}  -> 200 {id, fields, version} + ETag "<version>", or 404
  PATCH /tickets/{id}  body {"field","value"}, header If-Match: "<version>"
        200 = applied; 409 or 412 = stale version; 423, 428 and 503 = try again.
A ticket that does not exist yet has version 0.
  POST  /tickets/{id}/append  body {"text"}, no If-Match, and callers do NOT retry:
        it must return 200 for every caller (a caller may wait up to 30 s) and the
        text must end up in the ticket's "log" field as "<text>;".
Every client names itself with an `X-Dibs-Actor: <id>` header (a real deployment
would use the signed-in user or service name).
"""
import json, random, sys, threading, time, urllib.error, urllib.request

BASES = [u.rstrip("/") for u in sys.argv[1:]]
RETRY = {409, 412, 423, 428, 503}
N = 20


def call(method, path, body=None, if_match=None, actor="test"):
    req = urllib.request.Request(random.choice(BASES) + path, method=method)
    if body is not None:
        req.data = json.dumps(body).encode()
        req.add_header("Content-Type", "application/json")
    req.add_header("X-Dibs-Actor", actor)
    if if_match is not None:
        req.add_header("If-Match", f'"{if_match}"')
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            return r.status, json.loads(r.read() or b"null")
    except urllib.error.HTTPError as e:
        return e.code, None


def version_of(tid):
    st, doc = call("GET", f"/tickets/{tid}")
    return 0 if st == 404 else doc["version"]


def concurrent_edits_are_not_lost():
    tid = f"c-{random.randrange(10**9)}"
    acked, errors = {}, []

    def worker(i):
        for _ in range(200):
            st, _ = call("PATCH", f"/tickets/{tid}", {"field": f"f{i}", "value": f"v{i}"}, version_of(tid), f"worker-{i}")
            if st == 200:
                acked[i] = True
                return
            if st not in RETRY:
                errors.append(f"worker {i}: unexpected status {st}")
                return
            time.sleep(random.uniform(0.005, 0.05))
        errors.append(f"worker {i}: starved")

    ts = [threading.Thread(target=worker, args=(i,)) for i in range(N)]
    [t.start() for t in ts]
    [t.join() for t in ts]
    st, final = call("GET", f"/tickets/{tid}")
    lost = [i for i in acked if final["fields"].get(f"f{i}") != f"v{i}"] if st == 200 else list(acked)
    if lost:
        errors.append(f"lost updates acknowledged with 200: {sorted(lost)}")
    if len(acked) != N:
        errors.append(f"only {len(acked)} of {N} edits ever succeeded")
    return errors


def stale_write_is_refused():
    tid = f"s-{random.randrange(10**9)}"
    call("PATCH", f"/tickets/{tid}", {"field": "a", "value": "1"}, 0)
    call("PATCH", f"/tickets/{tid}", {"field": "a", "value": "2"}, 1)
    st, _ = call("PATCH", f"/tickets/{tid}", {"field": "a", "value": "stale"}, 1)
    return [] if st in (409, 412) else [f"a write with a stale If-Match got {st}, want 409 or 412"]


def appends_wait_their_turn(metrics):
    tid = f"a-{random.randrange(10**9)}"
    n = 12
    out = {}

    def worker(i):
        st, _ = call("POST", f"/tickets/{tid}/append", {"text": f"w{i}"}, actor=f"worker-{i}")
        out[i] = st

    ts = []
    for i in range(n):  # arrive 3 ms apart, so the arrival order is known (roughly)
        t = threading.Thread(target=worker, args=(i,))
        t.start()
        ts.append(t)
        time.sleep(0.003)
    [t.join() for t in ts]
    errors = [f"append {i} got {st}, want 200 with no retry" for i, st in sorted(out.items()) if st != 200]
    st, final = call("GET", f"/tickets/{tid}")
    log = [x for x in (final["fields"].get("log", "").split(";") if st == 200 else []) if x]
    missing = [i for i in range(n) if f"w{i}" not in log]
    if missing:
        errors.append(f"appends lost: {missing}")
    seen = [int(x[1:]) for x in log if x[1:].isdigit()]
    # Not a pass/fail rule: how far the final order is from the arrival order.
    metrics["append_order_inversions"] = sum(1 for a in range(len(seen)) for b in range(a + 1, len(seen)) if seen[a] > seen[b])
    return errors


metrics = {}
results = {
    "concurrent_edits_are_not_lost": concurrent_edits_are_not_lost(),
    "stale_write_is_refused": stale_write_is_refused(),
    "appends_wait_their_turn": appends_wait_their_turn(metrics),
}
ok = not any(results.values())
print(json.dumps({"pass": ok, "failures": {k: v for k, v in results.items() if v}, "metrics": metrics}))
sys.exit(0 if ok else 1)
