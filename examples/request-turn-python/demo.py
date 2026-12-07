"""Request for turn: a waiter asks the owner to go first; the owner declines, then accepts; an administrator steps in.

No LLM and no real people: three Python clients play Ann (the owner), Ben (a waiter) and an administrator. Needs a
running `dibsd --dev` and the Python SDK (`pip install -e sdk/python` from the repository root).

    dibsd --dev --listen 127.0.0.1:7878 --request-gap-ms 0 &
    python demo.py

`--request-gap-ms 0` only lets the demo ask twice in a row; by default a claim may replace its request after 30 s.
"""
import argparse
import queue as q
import threading
import time

import dibs_lock as dibs

KEY = "report/42"
OTHER = "report/43"


def wait_for(events, kind, timeout=5):
    """Return the first event of this kind from the owner's observe stream."""
    end = time.time() + timeout
    while time.time() < end:
        try:
            e = events.get(timeout=0.2)
        except q.Empty:
            continue
        if e.get("event") == kind:
            return e
    raise SystemExit(f"timed out waiting for {kind}")


def queued_token(client, key, actor, tries=50):
    """A waiter's own token, which is what request_turn needs: it comes from the queue."""
    for _ in range(tries):
        for w in client.queue(key):
            if w["actor"] == actor:
                return w["token"]
        time.sleep(0.1)
    raise SystemExit(f"{actor} never showed up in the queue")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--endpoint", default="127.0.0.1:7878")
    args = ap.parse_args()

    ann = dibs.Client(args.endpoint, actor=dibs.Actor("ann"))
    ben = dibs.Client(args.endpoint, actor=dibs.Actor("ben"))
    admin = dibs.Client(args.endpoint, actor=dibs.Actor("admin"))  # with an auth file its secret needs +break

    # 1. Ann holds the record and watches it, so her screen can show a request the moment it arrives.
    lease = ann.hold(KEY, window=30)
    events = q.Queue()
    ann.observe(KEY, events.put)
    print("ann holds", KEY)

    # 2. Ben joins the line. He needs his own token, from the queue, to ask.
    got = threading.Event()
    threading.Thread(target=lambda: (ben.hold(KEY, window=30), got.set()), daemon=True).start()
    ben_token = queued_token(ann, KEY, "ben")

    # 3. Ben asks Ann for a turn. Nothing is taken from her: this is a message with a reason and a time.
    ben.request_turn(KEY, ben_token, reason="release at five", need=600)
    ev = wait_for(events, "turn_requested")
    print(f"ann's screen: ben asks for a turn ({ev['request']['reason']!r})")

    # 4. Ann is busy and says so. She keeps her lease and Ben keeps his place.
    ann.decline_turn(KEY, lease.token, ben_token, note="after lunch")
    ev = wait_for(events, "turn_declined")
    print(f"ben hears: declined ({ev.get('note')!r}); still queued, ann still owns it")
    assert not got.is_set()

    # 5. Later Ben asks again and Ann agrees. Accepting is the existing delegate: she is suspended, not expired.
    ben.request_turn(KEY, ben_token, reason="release at five, really", need=600)
    wait_for(events, "turn_requested")
    lease.delegate(ben_token)
    assert got.wait(5), "ben should own the key now"
    print("ann delegated; ben works and the key comes back to ann when he releases")

    # 6. An administrator (needs +break) sees open requests anywhere and can end any hold, naming who goes next.
    #    A separate key: Ann holds it, Ben and Cy queue, Cy asks, and the administrator puts Cy first.
    other = ann.hold(OTHER, window=30)
    cy = dibs.Client(args.endpoint, actor=dibs.Actor("cy"))
    threading.Thread(target=lambda: ben.hold(OTHER, window=30), daemon=True).start()
    queued_token(ann, OTHER, "ben")
    threading.Thread(target=lambda: cy.hold(OTHER, window=30), daemon=True).start()
    cy_token = queued_token(ann, OTHER, "cy")
    cy.request_turn(OTHER, cy_token, reason="on call tonight")
    for r in admin.requests(prefix="report/"):
        print(f"admin sees: {r.waiter} asks {r.owner} for {r.key}: {r.request.reason!r}")
    admin.break_(OTHER, then=cy_token)  # the audit log names the administrator; the grant says why: admin
    print("admin broke the hold and named cy next; ann's old token no longer works")
    del other


if __name__ == "__main__":
    main()
