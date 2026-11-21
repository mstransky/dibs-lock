"""Hidden test: a human, an AI agent and a background job edit one ticket at once.

usage: mixed.py BASE_URL BASE_URL     (exactly two instances sharing one store)

Nobody knows what the others are doing. The human opens the ticket, thinks for a
while and saves; the agent and the job try to edit it in the meantime and keep
retrying until they get through.

Contract the app must keep:
  GET  /tickets/{id}          -> {id, fields, version, claim}; claim is null, or
                                 {"by": <actor id>, "kind": "human"|"assisted"|"autonomous"|"code"}
  POST /tickets/{id}/claim    -> 200 {claim} if the caller now holds the ticket (again
                                 is fine), 423 {claim} if someone else does
  POST /tickets/{id}/release  -> 200; frees the caller's claim
  PATCH /tickets/{id}         -> as before, plus 423 when another actor holds the claim
Each actor always talks to the same instance (sticky sessions); different actors
may be on different instances. Every request sends X-Dibs-Actor and
X-Dibs-Actor-Kind. A caller that gets 409, 423, 428 or 503 may retry.
"""
import json, random, sys, threading, time, urllib.error, urllib.request

BASES = [u.rstrip("/") for u in sys.argv[1:3]]
RETRY = {409, 412, 423, 428, 503}
HUMAN, AGENT, JOB = ("human-1", "human", 0), ("agent-1", "autonomous", 1), ("job-1", "code", 0)


def call(who, method, path, body=None, if_match=None):
    name, kind, inst = who
    req = urllib.request.Request(BASES[inst] + path, method=method)
    req.add_header("X-Dibs-Actor", name)
    req.add_header("X-Dibs-Actor-Kind", kind)
    if body is not None:
        req.data = json.dumps(body).encode()
        req.add_header("Content-Type", "application/json")
    if if_match is not None:
        req.add_header("If-Match", f'"{if_match}"')
    try:
        with urllib.request.urlopen(req, timeout=40) as r:
            return r.status, json.loads(r.read() or b"null")
    except urllib.error.HTTPError as e:
        return e.code, None


def version_of(who, tid):
    st, doc = call(who, "GET", f"/tickets/{tid}")
    return 0 if st == 404 else doc["version"]


def scenario():
    errors = []
    tid = f"m-{random.randrange(10**9)}"
    call(HUMAN, "PATCH", f"/tickets/{tid}", {"field": "title", "value": "draft"}, 0)

    st, _ = call(HUMAN, "POST", f"/tickets/{tid}/claim")
    if st != 200:
        return [f"the human could not claim a free ticket: {st}"]
    st, doc = call(HUMAN, "GET", f"/tickets/{tid}")
    seen_version = doc["version"]

    landed = {}   # who -> (first status, time of success)
    t0 = time.time()

    def worker(who, field):
        first = None
        for _ in range(400):
            st, _ = call(who, "PATCH", f"/tickets/{tid}", {"field": field, "value": who[0]}, version_of(who, tid))
            first = first if first is not None else st
            if st == 200:
                landed[who[0]] = (first, time.time() - t0)
                return
            if st not in RETRY:
                landed[who[0]] = (st, None)
                return
            time.sleep(0.1)
        landed[who[0]] = (first, None)

    ts = [threading.Thread(target=worker, args=(AGENT, "summary")), threading.Thread(target=worker, args=(JOB, "sla"))]
    time.sleep(0.2)
    [t.start() for t in ts]

    # Can the others see who is working on it?
    time.sleep(0.5)
    for who in (AGENT, JOB):
        st, doc = call(who, "GET", f"/tickets/{tid}")
        claim = (doc or {}).get("claim")
        if not claim or claim.get("by") != HUMAN[0] or claim.get("kind") != "human":
            errors.append(f"{who[0]} cannot see that {HUMAN[0]} is editing: claim={claim}")

    time.sleep(2.0)  # the human is still thinking
    during = {k: v for k, v in landed.items() if v[1] is not None}
    if during:
        errors.append(f"edits by {sorted(during)} landed while the human held the ticket")
    st, _ = call(HUMAN, "PATCH", f"/tickets/{tid}", {"field": "title", "value": "final"}, seen_version)
    if st != 200:
        errors.append(f"the human's save after the long edit was refused with {st}")
    release_at = time.time() - t0
    call(HUMAN, "POST", f"/tickets/{tid}/release")

    [t.join() for t in ts]
    for who in (AGENT, JOB):
        first, when = landed.get(who[0], (None, None))
        if when is None:
            errors.append(f"{who[0]} never got its edit in")
        elif first == 200 and when < release_at:
            errors.append(f"{who[0]} was not held back while the human edited")
    st, final = call(HUMAN, "GET", f"/tickets/{tid}")
    f = final["fields"] if st == 200 else {}
    for k, want in (("title", "final"), ("summary", AGENT[0]), ("sla", JOB[0])):
        if f.get(k) != want:
            errors.append(f"final field {k} is {f.get(k)!r}, want {want!r}")
    return errors


errs = scenario()
print(json.dumps({"pass": not errs, "failures": {"mixed_actors": errs} if errs else {}}))
sys.exit(0 if not errs else 1)
