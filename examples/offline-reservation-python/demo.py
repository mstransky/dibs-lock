"""Offline work: reserve a record, go away, come back, finish. Someone else queues meanwhile.

No LLM and no real offline time: "going offline" is the Python process dropping its connection and keeping only the
record key and token, as a laptop would keep them next to a draft. Needs a running `dibsd --dev` and the Python SDK
(`pip install -e sdk/python` from the repository root).

    dibsd --dev --listen 127.0.0.1:7878 &
    python demo.py
"""
import argparse
import threading
import time

import dibs_lock as dibs

KEY = "report/42"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--endpoint", default="127.0.0.1:7878")
    args = ap.parse_args()

    alice = dibs.Client(args.endpoint, actor=dibs.Actor("alice"))
    bob = dibs.Client(args.endpoint, actor=dibs.Actor("bob"))

    # 1. Alice takes the key, then reserves it for 8 hours: no heartbeat is needed from now on.
    lease = alice.hold(KEY, window=10)
    res = lease.reserve(8 * 3600)
    draft = {"key": res.key, "token": res.token, "base_version": "v1"}  # what her app stores next to the draft
    print(f"alice reserved {KEY} for 8 hours; she keeps {draft}")
    alice.close()  # the laptop closes: no connection, no heartbeat

    # 2. Bob wants the record. He queues, and can show the reason and the time left to his user.
    got = threading.Event()
    threading.Thread(target=lambda: (bob.hold(KEY, window=10).release(), got.set()), daemon=True).start()
    time.sleep(0.5)
    r = bob.reservation(KEY)
    print(f"bob sees: reserved for offline editing, about {int(r.remaining // 60)} minutes left, and he is queued behind it")
    assert not got.is_set(), "a reservation must not lapse because nobody heartbeats"

    # 3. Alice comes back (a new connection, possibly another device of the same actor) and keeps going.
    alice = dibs.Client(args.endpoint, actor=dibs.Actor("alice"))
    alice.extend(draft["key"], draft["token"], 4 * 3600)
    print("alice is back and extended the reservation")

    # 4. She saves with her own version check (Dibs never decides correctness), then gives the key back.
    #    Here: db.save(KEY, expected_version=draft["base_version"]) would go before this line.
    alice.release(draft["key"], draft["token"], version="v2", fields=["summary"])
    print("alice saved and released; bob is next")
    assert got.wait(5), "bob should have been granted the key"
    print("bob got the key")


if __name__ == "__main__":
    main()
