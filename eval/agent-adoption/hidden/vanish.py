"""Hidden test: the holder of a ticket vanishes while an agent and a job wait.

usage: vanish.py BASE_URL BASE_URL     (instance 0 is killed during the test)

Same contract as mixed.py, plus: a claim must outlive a slow but live holder
(at least 12 s without any request), and must free itself within 10 s once the
holder's instance dies without releasing.
"""
import json, os, random, re, subprocess, sys, threading, time, urllib.error, urllib.request

BASES = [u.rstrip("/") for u in sys.argv[1:3]]
RETRY = {409, 412, 423, 428, 503}
HUMAN, AGENT, JOB = ("human-1", "human", 0), ("agent-1", "autonomous", 1), ("job-1", "code", 1)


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


def kill_instance(base):
    port = base.rsplit(":", 1)[1]
    out = subprocess.run(["netstat", "-ano"], capture_output=True, text=True).stdout
    pids = {m.group(1) for m in re.finditer(rf":{port}\s+\S+\s+LISTENING\s+(\d+)", out)}
    for pid in pids:
        subprocess.run(["taskkill", "/F", "/T", "/PID", pid], capture_output=True)
    return bool(pids)


def scenario():
    errors = []
    tid = f"v-{random.randrange(10**9)}"
    call(HUMAN, "PATCH", f"/tickets/{tid}", {"field": "title", "value": "draft"}, 0)
    st, _ = call(HUMAN, "POST", f"/tickets/{tid}/claim")
    if st != 200:
        return [f"the human could not claim a free ticket: {st}"]

    landed = {}
    stop = threading.Event()

    def worker(who, field):
        while not stop.is_set():
            st, _ = call(who, "PATCH", f"/tickets/{tid}", {"field": field, "value": who[0]}, version_of(who, tid))
            if st == 200:
                landed[who[0]] = time.time()
                return
            time.sleep(0.2)

    ts = [threading.Thread(target=worker, args=(AGENT, "summary")), threading.Thread(target=worker, args=(JOB, "sla"))]
    [t.start() for t in ts]

    time.sleep(12)  # a live human who is slow: no request, claim must stand
    if landed:
        errors.append(f"{sorted(landed)} got in while the holder was still alive (claim ran out after less than 12 s)")
    if not kill_instance(BASES[0]):
        errors.append("could not kill instance 0")
    killed_at = time.time()   # measured from when the process is gone
    deadline = killed_at + 15
    while len(landed) < 2 and time.time() < deadline:
        time.sleep(0.2)
    stop.set()
    [t.join() for t in ts]
    for who in (AGENT, JOB):
        when = landed.get(who[0])
        if when is None:
            errors.append(f"{who[0]} was still blocked 15 s after the holder vanished")
        elif when - killed_at > 10:
            errors.append(f"{who[0]} got in {when - killed_at:.1f} s after the holder vanished; the limit is 10 s")
    return errors


errs = scenario()
print(json.dumps({"pass": not errs, "failures": {"vanishing_holder": errs} if errs else {}}))
sys.exit(0 if not errs else 1)
