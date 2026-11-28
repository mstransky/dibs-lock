"""The code shown in docs/sdks.md, run for real. scripts/check-snippets.py keeps the page and this file equal."""
import os, pathlib, sys, threading, time, types, unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
import dibs_lock as dibs
from dibs_lock.testing import DibsTestServer

ROOT = pathlib.Path(__file__).resolve().parents[3]
EXE = os.environ.get("DIBSD") or str(ROOT / "target" / "debug" / ("dibsd.exe" if os.name == "nt" else "dibsd"))


class DocsSnippets(unittest.TestCase):
    def test_guard_a_write(self):
        with DibsTestServer(exe=EXE) as server:
            dibs.connect(server.endpoint, dibs.Actor("alice", "human"))
            order_id = 42
            order = {"total": 10}
            expected_version = 1

            def save(_order, version):
                return version + 1

            # docs:guard-py
            with dibs.hold(f"order/{order_id}") as lease:
                version = save(order, expected_version)
                lease.report(version)
            # docs:end

            self.assertIsNone(dibs.status("order/42"))

    def test_the_rest_of_the_readme(self):
        """README.md: urgency, the queue, observe, policy, poll and status, with a second actor waiting on note/1."""
        with DibsTestServer(exe=EXE) as server:
            client = dibs.connect(server.endpoint, dibs.Actor("alice", "human"))
            bob = dibs.Client(server.endpoint, dibs.Actor("bob", "human"))
            note_id = 1
            events, gaps, shown = [], [], []
            on_event = events.append
            reload_from_database = lambda: gaps.append(1)
            show = lambda key, rec: shown.append(key)

            # docs:urgency-py
            lease = dibs.hold("note/1", urgency="high")    # goes ahead of normal waiters (a normal waiter also ages to high)
            # docs:end
            self.assertEqual(dibs.status("note/1")["owner"]["actor"]["id"], "alice")
            lease.release()
            bob_lease = bob.hold("note/1")
            waiter = []
            t = threading.Thread(target=lambda: waiter.append(dibs.hold("note/1")))
            t.start()
            for _ in range(100):
                if dibs.queue("note/1"):
                    break
                time.sleep(0.02)
            token = dibs.queue("note/1")[0]["token"]

            # docs:queue-py
            dibs.queue("note/1")                   # [{token, actor, urgency, effective, why: "urgent"|"aged"|"cut_in"|"fifo"}, ...] in promotion order
            dibs.reprioritize("note/1", token, "high")   # anyone may; only queued claims
            # docs:end
            self.assertEqual(dibs.queue("note/1")[0]["urgency"], "high")

            # docs:policy-py
            dibs.set_policy("title/", age_to_high_ms=60_000, cutin_cap_ms=5_000)   # longest matching prefix wins
            dibs.set_policy("title/", remove=True)
            # docs:end

            last = {}
            # docs:poll-py
            r = client.poll(["note/1", "note/2"], last)      # last is {} the first time
            last = r.state
            for key, rec in r.changed.items():
                show(key, rec)                               # rec is None when it went idle
            # docs:end
            self.assertEqual(shown, ["note/1"])

            # docs:observe-py
            with dibs.observe(f"note/{note_id}", on_event, fields=["title"], on_gap=reload_from_database):
                ...   # on_event(e): e["event"] is changed, granted, ended, queue_changed, viewer_joined or viewer_left
            # docs:end

            bob_lease.release()
            t.join(5)
            waiter[0].release()
            # docs:status-py
            dibs.status("order/42")   # {"owner": {"actor": {"id": ...}}, "queue": [...]}, or None
            # docs:end

    def test_delegate_and_retry(self):
        """README.md: alice holds the key, bob waits, and carol (the default client) retries a hold behind him."""
        with DibsTestServer(exe=EXE) as server:
            alice = dibs.Client(server.endpoint, dibs.Actor("alice", "human"))
            bob = dibs.Client(server.endpoint, dibs.Actor("bob", "human"))
            dibs.connect(server.endpoint, dibs.Actor("carol", "human"))
            key = "note/2"
            id = 42
            load = lambda _id: types.SimpleNamespace(version=7)
            save_if_version = lambda _v: True
            lease = alice.hold(key)
            got = []
            t = threading.Thread(target=lambda: got.append(bob.hold(key)))
            t.start()
            for _ in range(100):
                if dibs.queue(key):
                    break
                time.sleep(0.02)
            token = dibs.queue(key)[0]["token"]

            def finish():
                t.join(5)
                time.sleep(0.1)
                got[0].release()
                time.sleep(0.1)
                lease.release()
            threading.Thread(target=finish).start()

            # docs:delegate-py
            lease.delegate(token)            # hand the key to that waiter (token from queue()); it comes back to you when it releases

            def save():
                with dibs.hold(key):
                    note = load(id)                                # read afresh on every try
                    if not save_if_version(note.version):
                        raise dibs.DibsConflict("stale")           # your version check failed
            dibs.retry_conflicts(save)                             # full-jitter backoff, 5 tries by default
            # docs:end


if __name__ == "__main__":
    unittest.main()
