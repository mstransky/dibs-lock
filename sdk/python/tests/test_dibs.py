"""Run against a real dibsd: python -m unittest discover -s tests  (needs target/debug/dibsd)."""
import asyncio, json, os, pathlib, random, shutil, subprocess, sys, threading, time, unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
import dibs_lock as dibs
from dibs_lock.testing import DibsTestServer

ROOT = pathlib.Path(__file__).resolve().parents[3]
EXE = os.environ.get("DIBSD") or str(ROOT / "target" / "debug" / ("dibsd.exe" if os.name == "nt" else "dibsd"))


class Dibsd(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = DibsTestServer(exe=EXE)
        cls.port, cls.ep = cls.server.port, cls.server.endpoint

    @classmethod
    def tearDownClass(cls):
        cls.server.stop()

    def client(self, who, kind="human", **kw):
        return dibs.Client(self.ep, dibs.Actor(who, kind), **kw)


class Tests(Dibsd):
    def test_hold_shows_owner_and_release_frees(self):
        a = self.client("alice")
        with a.hold("t/1") as lease:
            self.assertGreater(lease.token, 0)
            self.assertEqual(a.status("t/1")["owner"]["actor"]["id"], "alice")
            lease.report(3, ["title"])
        self.assertIsNone(a.status("t/1"))

    def test_poll_returns_only_what_changed_since_the_last_look(self):
        a, b = self.client("alice"), self.client("bob")
        keys = ["poll/1", "poll/2"]
        r = a.poll(keys)
        self.assertEqual((r.changed, r.state), ({}, {}))
        lease = a.hold("poll/1")
        r = a.poll(keys, r.state)
        self.assertEqual(list(r.changed), ["poll/1"])
        self.assertEqual(r.changed["poll/1"]["owner"]["actor"]["id"], "alice")
        self.assertEqual(a.poll(keys, r.state).changed, {})          # nothing moved: a renewal is not a change
        got = []
        t = threading.Thread(target=lambda: got.append(b.hold("poll/1", wait_timeout=10)))
        t.start()
        deadline = time.time() + 5
        while len((a.status("poll/1") or {}).get("queue", [])) < 1 and time.time() < deadline:
            time.sleep(0.02)
        r2 = a.poll(keys, r.state)
        self.assertEqual(list(r2.changed), ["poll/1"])
        self.assertEqual(len(r2.changed["poll/1"]["queue"]), 1)
        lease.release()
        t.join(5)
        r3 = a.poll(keys, r2.state)
        self.assertEqual(r3.changed["poll/1"]["owner"]["actor"]["id"], "bob")
        got[0].release()
        r4 = a.poll(keys, r3.state)
        self.assertEqual((r4.changed, r4.state), ({"poll/1": None}, {}))     # idle again

    def test_busy_without_queue_names_the_owner(self):
        a, b = self.client("alice"), self.client("bob", "autonomous")
        with a.hold("t/2"):
            with self.assertRaises(dibs.DibsBusy) as e:
                b.hold("t/2", queue=False)
            self.assertEqual(e.exception.owner.id, "alice")

    def test_hold_all_takes_every_key_sorted_and_releases_them_together(self):
        a, b = self.client("alice"), self.client("bob")
        leases = a.hold_all(["ha/3", "ha/1", "ha/2", "ha/1"])
        self.assertEqual([l.key for l in leases], ["ha/1", "ha/2", "ha/3"])
        self.assertEqual(b.status("ha/3")["owner"]["actor"]["id"], "alice")
        for l in leases:
            l.release()
        self.assertEqual([b.status(k) for k in ("ha/1", "ha/2", "ha/3")], [None, None, None])

    def test_hold_all_with_a_busy_key_holds_nothing_and_names_every_blocker(self):
        a, b, c = self.client("alice"), self.client("bob"), self.client("carol")
        with b.hold("hb/2"), c.hold("hb/4"):
            with self.assertRaises(dibs.DibsBusyAll) as cm:
                a.hold_all(["hb/1", "hb/2", "hb/3", "hb/4"])
            got = [(x.key, x.owner.id) for x in cm.exception.blocked]
            self.assertEqual(got, [("hb/2", "bob"), ("hb/4", "carol")])
            self.assertEqual((b.status("hb/1"), b.status("hb/3")), (None, None))

    def test_hold_all_keeps_keys_this_client_already_holds_also_when_it_fails(self):
        a, b = self.client("alice"), self.client("bob")
        with a.hold("hc/1") as mine, b.hold("hc/3") as theirs:
            with self.assertRaises(dibs.DibsBusyAll) as cm:
                a.hold_all(["hc/1", "hc/2", "hc/3"])
            self.assertEqual([x.key for x in cm.exception.blocked], ["hc/3"])
            self.assertEqual(b.status("hc/1")["owner"]["actor"]["id"], "alice")
            self.assertIsNone(b.status("hc/2"))
            theirs.release()
            leases = a.hold_all(["hc/1", "hc/2", "hc/3"])
            self.assertIs(leases[0], mine)
            leases[1].release()
            leases[2].release()
            self.assertEqual(b.status("hc/1")["owner"]["actor"]["id"], "alice")

    def test_hold_all_refuses_a_queue_an_empty_list_and_too_many_keys_and_guard_all_releases_after_an_error(self):
        a, b = self.client("alice"), self.client("bob")
        with self.assertRaises(ValueError):
            a.hold_all([])
        with self.assertRaises(ValueError):
            a.hold_all([f"hd/many{i}" for i in range(a.HOLD_ALL_MAX_KEYS + 1)])
        with self.assertRaises(RuntimeError):
            with a.guard_all(["hd/1", "hd/2"]):
                raise RuntimeError("boom")
        self.assertEqual((b.status("hd/1"), b.status("hd/2")), (None, None))

    def test_hold_all_ignores_the_queue_argument_and_never_waits(self):
        a, b = self.client("alice"), self.client("bob")
        with b.hold("he/1"):
            with self.assertRaises(dibs.DibsBusyAll):
                a.hold_all(["he/1"], queue=True)
            self.assertEqual(b.status("he/1")["queue"], [])

    def test_guard_all_leaves_a_hold_the_caller_already_had_or_the_same_actor_holds_elsewhere(self):
        a, a2, b = self.client("alice"), self.client("alice"), self.client("bob")
        with a.hold("hf/1") as mine:
            with a.guard_all(["hf/1", "hf/2"]):
                pass
            self.assertEqual(b.status("hf/1")["owner"]["actor"]["id"], "alice")
            self.assertFalse(mine.lost.is_set())
            self.assertIsNone(b.status("hf/2"))
        other = a2.hold("hg/1")
        with b.hold("hg/3"):
            with self.assertRaises(dibs.DibsBusyAll) as cm:
                a.hold_all(["hg/1", "hg/2", "hg/3"])
            self.assertEqual([x.key for x in cm.exception.blocked], ["hg/3"])
            self.assertEqual(b.status("hg/1")["owner"]["actor"]["id"], "alice")
            self.assertFalse(other.lost.is_set())
            self.assertIsNone(b.status("hg/2"))
        with a.guard_all(["hg/1", "hg/2"]):
            pass
        self.assertEqual(b.status("hg/1")["owner"]["actor"]["id"], "alice")
        other.release()

    def test_a_claim_still_waiting_in_line_is_not_a_hold_for_hold_all(self):
        a, b = self.client("alice"), self.client("bob")
        with b.hold("hh/1"):
            t = threading.Thread(target=lambda: self._try_hold(a, "hh/1"))
            t.start()
            deadline = time.time() + 5
            while not b.status("hh/1")["queue"] and time.time() < deadline:
                time.sleep(0.02)
            with self.assertRaises(dibs.DibsBusyAll):
                a.hold_all(["hh/1"])
        t.join()

    @staticmethod
    def _try_hold(client, key):
        try:
            with client.hold(key, wait_timeout=3):
                pass
        except dibs.DibsError:
            pass

    def _spy(self, client):
        """The ops this client sends, in order."""
        sent, real = [], client._request
        def spy(req, *a, **kw):
            sent.append(req["op"])
            return real(req, *a, **kw)
        client._request = spy
        return sent

    def test_hold_all_takes_the_set_with_one_acquire_many(self):
        a, b = self.client("alice"), self.client("bob")
        sent = self._spy(a)
        leases = a.hold_all(["hm/2", "hm/1", "hm/3"])
        self.assertEqual([l.key for l in leases], ["hm/1", "hm/2", "hm/3"])
        self.assertEqual(sent.count("acquire_many"), 1)
        self.assertNotIn("acquire", sent)
        self.assertEqual(b.status("hm/2")["owner"]["actor"]["id"], "alice")
        for l in leases:
            l.release()
        self.assertIsNone(b.status("hm/2"))

    def test_hold_all_names_every_blocker_from_one_acquire_many_and_takes_nothing(self):
        a, b, c = self.client("alice"), self.client("bob"), self.client("carol")
        with b.hold("hn/2"), c.hold("hn/3"):
            sent = self._spy(a)
            with self.assertRaises(dibs.DibsBusyAll) as cm:
                a.hold_all(["hn/1", "hn/2", "hn/3"])
            self.assertEqual([(x.key, x.owner.id) for x in cm.exception.blocked], [("hn/2", "bob"), ("hn/3", "carol")])
            self.assertEqual(sent, ["status_many", "acquire_many"])
            self.assertIsNone(b.status("hn/1"))

    def test_hold_all_returns_a_key_the_same_actor_holds_elsewhere_and_never_releases_it(self):
        a1, a2 = self.client("alice"), self.client("alice")
        with a1.hold("ho/2"):
            leases = a2.hold_all(["ho/1", "ho/2"])
            self.assertEqual([l.key for l in leases], ["ho/1", "ho/2"])
            with a2.guard_all(["ho/1", "ho/2", "ho/3"]):
                pass
            self.assertEqual(a1.status("ho/2")["owner"]["actor"]["id"], "alice")  # guard_all did not release the borrowed key
            self.assertIsNone(a1.status("ho/3"))
            for l in leases:
                l.release()


    def test_hold_all_sorts_keys_by_utf16_units(self):
        a = self.client("alice")
        keys = ["hi/\U0001F600", "hi/\uffee", "hi/a"]
        self.assertEqual([l.key for l in a.hold_all(keys)], ["hi/a", "hi/\U0001F600", "hi/\uffee"])

    def test_queue_is_fifo_and_waits(self):
        a, b, c = self.client("a"), self.client("b"), self.client("c")
        order = []
        la = a.hold("t/3")

        def go(cl, name):
            with cl.hold("t/3"):
                order.append(name)
                time.sleep(0.2)
        tb = threading.Thread(target=go, args=(b, "b")); tb.start(); time.sleep(0.3)
        tc = threading.Thread(target=go, args=(c, "c")); tc.start(); time.sleep(0.3)
        self.assertEqual(order, [])
        la.release(); tb.join(10); tc.join(10)
        self.assertEqual(order, ["b", "c"])

    def test_wait_timeout(self):
        a, b = self.client("a"), self.client("b")
        with a.hold("t/4"):
            t0 = time.time()
            with self.assertRaises(dibs.DibsWaitTimeout):
                b.hold("t/4", wait_timeout=0.5)
            self.assertLess(time.time() - t0, 3)
        with b.hold("t/4"):
            pass  # the abandoned claim did not leave a ghost in the queue

    def test_cancel_leaves_the_queue_at_once(self):
        a, b = self.client("a"), self.client("b")
        la = a.hold("t/6")
        stop = threading.Event()
        errors = []

        def wait():
            try:
                b.hold("t/6", cancel=stop)
            except dibs.DibsCancelled as e:
                errors.append(e)

        t = threading.Thread(target=wait)
        t.start()
        time.sleep(0.4)
        self.assertEqual(len(a.status("t/6")["queue"]), 1)
        t0 = time.time()
        stop.set()
        t.join(5)
        self.assertEqual(len(errors), 1)
        self.assertLess(time.time() - t0, 1.0)
        self.assertEqual(len(a.status("t/6").get("queue") or []), 0)   # no ghost in the line
        la.release()
        self.assertIsNone(a.status("t/6"))                              # free, not granted to the one who left
        with self.assertRaises(dibs.DibsCancelled):
            b.hold("t/6", cancel=stop)                                  # already set: does not even queue

    def test_observe_filters_by_field_shows_presence_and_leaves_on_close(self):
        a, v = self.client("a"), self.client("viewer", kind="assisted")
        seen = []
        ob = v.observe("t/7", lambda e: seen.append(e["event"]), fields=["title"])
        self.assertEqual(len(a.status("t/7")["viewers"]), 1)         # presence shows in status
        with a.hold("t/7") as l:
            l.report(2, ["body"])                                    # a change to another field
        with a.hold("t/7") as l:
            l.report(3, ["title"])                                   # a change the viewer cares about
        time.sleep(0.3)
        self.assertEqual(seen.count("changed"), 1, seen)
        self.assertIn("viewer_joined", seen)
        ob.close()
        self.assertIsNone(a.status("t/7"))                           # the viewer left

    def test_observe_resumes_after_a_dropped_connection_and_replays_what_it_missed(self):
        a, v = self.client("a"), self.client("viewer", kind="assisted")
        versions = []
        ob = v.observe("t/8", lambda e: versions.append(e["change"]["version"]) if e["event"] == "changed" else None, window=1.5)
        with a.hold("t/8") as l:
            l.report(1, ["x"])
        time.sleep(0.2)
        ob._conn.close()                                             # the viewer's connection drops
        with a.hold("t/8") as l:
            l.report(2, ["x"])                                       # missed while away
        time.sleep(2.5)
        with a.hold("t/8") as l:
            l.report(3, ["x"])
        time.sleep(0.3)
        self.assertEqual(versions, ["1", "2", "3"])                  # nothing lost, nothing twice
        self.assertEqual(len(a.status("t/8")["viewers"]), 1)         # the viewer re-took its claim
        ob.close()

    def test_high_urgency_declared_or_set_later_by_anyone_goes_ahead_of_waiters_in_line(self):
        a, b, j, p = self.client("a"), self.client("b"), self.client("job", "code"), self.client("promoter")
        la = a.hold("t/9")
        order = []

        def waiter(c, name, **kw):
            def run():
                with c.hold("t/9", **kw):
                    order.append(name)
            t = threading.Thread(target=run)
            t.start()
            time.sleep(0.15)
            return t

        tb = waiter(b, "b")                                        # first in line, normal
        tj = waiter(j, "job", urgency="high")                      # declared high: ahead of b
        q = a.queue("t/9")
        self.assertEqual([e["actor"] for e in q], ["job", "b"])
        self.assertEqual(q[0]["why"], "urgent")
        tp = waiter(p, "p")                                        # last, normal
        token = next(e["token"] for e in a.queue("t/9") if e["actor"] == "promoter")
        a.reprioritize("t/9", token, "high")                       # someone promotes it
        self.assertEqual([e["actor"] for e in a.queue("t/9")], ["job", "promoter", "b"])
        la.release()
        for t in (tb, tj, tp):
            t.join(10)
        self.assertEqual(order, ["job", "p", "b"])

    def test_a_policy_for_a_prefix_changes_how_long_a_waiter_takes_to_age(self):
        a, b = self.client("a"), self.client("b")
        la = a.hold("t/11")
        t = threading.Thread(target=lambda: b.hold("t/11").release())
        t.start()
        time.sleep(0.15)
        self.assertEqual(a.queue("t/11")[0]["why"], "fifo")        # the default: 5 minutes
        a.set_policy("t/", age_to_high_ms=100)                     # 0 would switch aging off
        time.sleep(0.25)
        e = a.queue("t/11")[0]
        self.assertEqual((e["why"], e["effective"]), ("aged", "high"))
        a.set_policy("t/", remove=True)                            # accepted (a waiter that already aged stays aged)
        la.release()
        t.join(10)

    def test_a_delegated_key_goes_to_the_chosen_waiter_and_comes_back_to_the_delegator(self):
        a, b, x = self.client("a"), self.client("b"), self.client("x")
        la = a.hold("t/10")
        order = []

        def waiter(c, name):
            def run():
                with c.hold("t/10"):
                    order.append(name)
            t = threading.Thread(target=run)
            t.start()
            time.sleep(0.15)
            return t

        tx = waiter(x, "x")                                        # first in line
        tb = waiter(b, "b")                                        # second
        la.delegate(next(e["token"] for e in a.queue("t/10") if e["actor"] == "b"))   # "let b go first"
        tb.join(10)
        self.assertEqual(order, ["b"])                             # b went ahead of x
        self.assertFalse(la.is_lost)                               # the delegator still owns it afterwards
        self.assertEqual(a.status("t/10")["owner"]["actor"]["id"], "a")
        la.release()
        tx.join(10)
        self.assertEqual(order, ["b", "x"])

    def test_retry_conflicts_retries_a_failed_version_check_with_backoff_and_then_gives_up(self):
        calls = []

        def flaky():
            calls.append(1)
            if len(calls) < 3:
                raise dibs.DibsConflict("stale")
            return len(calls)

        self.assertEqual(dibs.retry_conflicts(flaky, base=0.005, cap=0.01), 3)
        calls.clear()

        def always():
            calls.append(1)
            raise dibs.DibsConflict("stale")

        with self.assertRaises(dibs.DibsConflict):
            dibs.retry_conflicts(always, attempts=4, base=0.001, cap=0.002)
        self.assertEqual(len(calls), 4)
        calls.clear()

        def boom():
            calls.append(1)
            raise ValueError("boom")

        with self.assertRaises(ValueError):
            dibs.retry_conflicts(boom, base=0.001)
        self.assertEqual(len(calls), 1)                            # other errors are not retried

    def test_lease_outlives_its_window_while_alive_and_frees_when_the_holder_dies(self):
        a, b = self.client("a", window=0.9), self.client("b")
        la = a.hold("t/5")
        time.sleep(2.0)   # two windows: only the heartbeat keeps it
        self.assertFalse(la.is_lost)
        with self.assertRaises(dibs.DibsBusy):
            b.hold("t/5", queue=False)
        a.close()          # the holder vanishes without a release
        t0 = time.time()
        with b.hold("t/5", wait_timeout=5):
            self.assertLess(time.time() - t0, 3)

    def test_decorator_formats_the_key_from_arguments(self):
        dibs.connect(self.ep, dibs.Actor("deco", "code"))

        @dibs.held("order/{order_id}")
        def save(order_id, lease=None):
            return dibs.status(f"order/{order_id}")["owner"]["actor"]["id"], lease.token > 0

        self.assertEqual(save(42), ("deco", True))
        self.assertIsNone(dibs.status("order/42"))

    def test_async_decorator(self):
        dibs.connect(self.ep, dibs.Actor("deco", "code"))

        @dibs.held("job/{n}")
        async def work(n):
            return dibs.status(f"job/{n}")["owner"]["actor"]["id"]

        self.assertEqual(asyncio.run(work(7)), "deco")
        self.assertIsNone(dibs.status("job/7"))

    def test_a_server_that_dies_fails_closed_new_holds_and_reads_raise_and_a_held_lease_is_lost(self):
        port = self.port + 1
        p2 = subprocess.Popen([EXE, "--dev", "--listen", f"127.0.0.1:{port}"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            a = None
            for _ in range(50):
                try:
                    a = dibs.Client(f"127.0.0.1:{port}", dibs.Actor("a", "human"), connect_timeout=0.3)
                    break
                except dibs.DibsUnavailable:
                    time.sleep(0.1)
            lease = a.hold("f/1", window=1)
            self.assertEqual(a.status("f/1")["owner"]["actor"]["id"], "a")
            p2.kill()
            p2.wait()
            time.sleep(0.3)
            with self.assertRaises(dibs.DibsUnavailable):
                a.hold("f/2")                                      # a new governed write is refused
            with self.assertRaises(dibs.DibsUnavailable):
                a.status("f/1")                                    # and so is a read of the lock state
            for _ in range(40):
                if lease.is_lost:
                    break
                time.sleep(0.1)
            self.assertTrue(lease.is_lost)                         # lost once it cannot renew for a whole window
        finally:
            p2.kill()

    def test_unavailable_fails_closed(self):
        with self.assertRaises(dibs.DibsUnavailable):
            dibs.Client("127.0.0.1:1", connect_timeout=0.3)

    def test_bad_actor_kind_is_named(self):
        with self.assertRaises(ValueError) as e:
            dibs.Actor("x", "agent")
        self.assertIn("autonomous", str(e.exception))


def _serve(*args):
    port = random.randint(40001, 50000)
    proc = subprocess.Popen([EXE, "--dev", "--listen", f"127.0.0.1:{port}", *args],
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return proc, f"127.0.0.1:{port}"


def _wait(ep, **kw):
    for _ in range(50):
        try:
            return dibs.Client(ep, **kw)
        except dibs.DibsUnavailable:
            time.sleep(0.1)
    raise AssertionError("dibsd did not come up")


class WebTests(Dibsd):
    RULES = [("PUT", "/notes/{id}", "note/{id}")]

    def wsgi(self, method, path, headers=None, app=None, **kw):
        """Call a WSGI app the way a server does; returns (status line, headers, body, whether the lease was held inside)."""
        seen = {}

        def inner(environ, start_response):
            seen["held"] = self.client("probe").status(self.key) is not None
            start_response("200 OK", [("Content-Type", "text/plain")])
            return [b"saved"]

        from dibs_lock.web import DibsWSGI
        mw = DibsWSGI(app or inner, self.RULES, self.client("web"), **kw)
        out = {}
        environ = {"REQUEST_METHOD": method, "PATH_INFO": path}
        for k, v in (headers or {}).items():
            environ["HTTP_" + k.upper().replace("-", "_")] = v
        body = mw(environ, lambda s, h, e=None: out.update(status=s, headers=dict(h)))
        data = b"".join(body)
        if hasattr(body, "close"):
            body.close()
        return out["status"], out["headers"], data, seen.get("held")

    def test_wsgi_holds_for_the_request_and_frees_after(self):
        self.key = "note/w1"
        status, _, data, held = self.wsgi("PUT", "/notes/w1", {"X-Dibs-Actor": "alice"})
        self.assertEqual((status, data, held), ("200 OK", b"saved", True))
        self.assertIsNone(self.client("probe").status("note/w1"))

    def test_wsgi_other_routes_and_methods_pass_through(self):
        self.key = "note/w2"
        self.assertEqual(self.wsgi("GET", "/notes/w2")[3], False)
        self.assertEqual(self.wsgi("PUT", "/other/w2")[3], False)

    def test_wsgi_a_busy_record_answers_423_with_the_owner(self):
        self.key = "note/w3"
        with self.client("bob").hold("note/w3"):
            status, headers, data, _ = self.wsgi("PUT", "/notes/w3", {"X-Dibs-Actor": "alice"})
        self.assertTrue(status.startswith("423"))
        self.assertIn("Retry-After", headers)
        body = __import__("json").loads(data)
        self.assertEqual((body["code"], body["owner"]["id"], body["key"]), ("locked", "bob", "note/w3"))

    def test_wsgi_a_bad_actor_kind_is_400_and_names_the_kinds(self):
        self.key = "note/w4"
        status, _, data, _ = self.wsgi("PUT", "/notes/w4", {"X-Dibs-Actor-Kind": "robot"})
        self.assertTrue(status.startswith("400"))
        self.assertIn(b"autonomous", data)

    def test_wsgi_dibs_down_is_503_and_the_app_does_not_run(self):
        from dibs_lock.web import DibsWSGI
        ran = []
        mw = DibsWSGI(lambda e, s: ran.append(1), self.RULES, self.client("web"))
        mw._client = dibs.Client.__new__(dibs.Client)
        mw._client.hold = lambda *a, **k: (_ for _ in ()).throw(dibs.DibsUnavailable("down"))
        out = {}
        data = b"".join(mw({"REQUEST_METHOD": "PUT", "PATH_INFO": "/notes/w5"}, lambda s, h, e=None: out.update(status=s)))
        self.assertTrue(out["status"].startswith("503"))
        self.assertEqual(ran, [])
        self.assertIn(b"dibs_unavailable", data)

    def test_wsgi_the_hold_ends_when_the_app_raises(self):
        self.key = "note/w6"

        def boom(environ, start_response):
            raise RuntimeError("handler failed")
        with self.assertRaises(RuntimeError):
            self.wsgi("PUT", "/notes/w6", app=boom)
        self.assertIsNone(self.client("probe").status("note/w6"))

    def test_wsgi_queue_waits_in_line(self):
        self.key = "note/w7"
        first = self.client("bob").hold("note/w7")
        threading.Timer(0.5, first.release).start()
        status, _, _, held = self.wsgi("PUT", "/notes/w7", {"X-Dibs-Actor": "alice"}, queue=True)
        self.assertEqual((status, held), ("200 OK", True))

    def test_the_key_takes_the_path_segment_escaped(self):
        from dibs_lock.web import Rules
        r = Rules(self.RULES)
        self.assertEqual(r.key("put", "/notes/a%2Fb"), "note/a%2Fb")
        self.assertIsNone(r.key("PUT", "/notes/a/b"))

    def asgi(self, method, path, headers, app=None, **kw):
        from dibs_lock.web import DibsASGI
        sent, seen = [], {}

        async def inner(scope, receive, send):
            seen["held"] = self.client("probe").status(self.key) is not None
            await send({"type": "http.response.start", "status": 200, "headers": []})
            await send({"type": "http.response.body", "body": b"saved"})

        async def receive():
            return {"type": "http.request", "body": b""}

        async def send(m):
            sent.append(m)

        scope = {"type": "http", "method": method, "path": path,
                 "headers": [(k.lower().encode(), v.encode()) for k, v in headers.items()]}
        asyncio.run(DibsASGI(app or inner, self.RULES, self.client("web"), **kw)(scope, receive, send))
        return sent, seen.get("held")

    def test_asgi_holds_for_the_request_and_frees_after(self):
        self.key = "note/a1"
        sent, held = self.asgi("PUT", "/notes/a1", {"X-Dibs-Actor": "alice"})
        self.assertEqual((sent[0]["status"], held), (200, True))
        self.assertIsNone(self.client("probe").status("note/a1"))

    def test_asgi_a_busy_record_answers_423_and_a_bad_kind_400(self):
        self.key = "note/a2"
        with self.client("bob").hold("note/a2"):
            sent, _ = self.asgi("PUT", "/notes/a2", {"X-Dibs-Actor": "alice"})
        self.assertEqual(sent[0]["status"], 423)
        self.assertTrue([h for h in sent[0]["headers"] if h[0] == b"retry-after"])
        self.assertEqual(__import__("json").loads(sent[1]["body"])["owner"]["id"], "bob")
        sent, _ = self.asgi("PUT", "/notes/a2", {"X-Dibs-Actor-Kind": "robot"})
        self.assertEqual(sent[0]["status"], 400)

    def test_asgi_the_hold_ends_when_the_app_raises(self):
        self.key = "note/a3"

        async def boom(scope, receive, send):
            raise RuntimeError("handler failed")
        with self.assertRaises(RuntimeError):
            self.asgi("PUT", "/notes/a3", {}, app=boom)
        self.assertIsNone(self.client("probe").status("note/a3"))

    def test_asgi_a_caller_that_hangs_up_while_waiting_leaves_the_line(self):
        from dibs_lock.web import DibsASGI
        owner = self.client("bob").hold("note/a4")

        async def go():
            async def app(scope, receive, send): pass
            async def receive(): return {"type": "http.request"}
            async def send(m): pass
            t = asyncio.create_task(DibsASGI(app, self.RULES, self.client("web"), queue=True)(
                {"type": "http", "method": "PUT", "path": "/notes/a4", "headers": [(b"x-dibs-actor", b"alice")]}, receive, send))
            await asyncio.sleep(0.5)
            t.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await t
        try:
            asyncio.run(go())
            time.sleep(0.5)
            self.assertEqual(len(self.client("probe").queue("note/a4")), 0)
        finally:
            owner.release()


class ExposedApiTests(Dibsd):
    """The exposed HTTP API over real HTTP (wsgiref, threaded) against a real dibsd."""

    def serve(self, mode, **kw):
        import http.client, socketserver
        from wsgiref.simple_server import WSGIRequestHandler, WSGIServer, make_server
        from dibs_lock.web import DibsWSGI

        class Threaded(socketserver.ThreadingMixIn, WSGIServer):
            daemon_threads = True

        class Quiet(WSGIRequestHandler):
            def log_message(self, *a):
                pass

        mw = DibsWSGI(lambda e, s: (s("200 OK", []), [b"mine"])[1], [], self.client("api-app"), expose=mode, **kw)
        srv = make_server("127.0.0.1", 0, mw, server_class=Threaded, handler_class=Quiet)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        self.addCleanup(lambda: (srv.shutdown(), srv.server_close(), mw._api and mw._api.close()))
        port = srv.server_address[1]

        def call(method, path, actor="alice", body=None, kind=None):
            c = http.client.HTTPConnection("127.0.0.1", port, timeout=20)
            h = {"X-Dibs-Actor": actor}
            if kind:
                h["X-Dibs-Actor-Kind"] = kind
            c.request(method, path, body=body, headers=h)
            r = c.getresponse()
            data = r.read()
            c.close()
            return r.status, (json.loads(data) if data[:1] == b"{" else data), dict(r.getheaders())
        call.port = port
        return call

    def test_ping_status_and_read_mode_refusals(self):
        call = self.serve("read")
        s, b, _ = call("GET", "/dibs/ping")
        self.assertEqual(s, 200)
        self.assertIn("now", b)
        with self.client("bob").hold("api/1"):
            s, b, _ = call("GET", "/dibs/status?key=api%2F1")
            self.assertIn("bob", json.dumps(b))
        self.assertIsNone(call("GET", "/dibs/status?key=api%2F1")[1]["record"])
        self.assertEqual(call("POST", "/dibs/hold", body='{"key":"api/2"}')[0], 403)
        self.assertEqual(call("GET", "/dibs/status")[0], 400)
        self.assertEqual(call("GET", "/other")[1], b"mine")
        self.assertEqual(call("GET", "/dibs/ping", kind="wizard")[0], 400)

    def test_hold_heartbeat_release_and_busy(self):
        call = self.serve("all")
        s, h, _ = call("POST", "/dibs/hold", body='{"key":"api/3"}')
        self.assertEqual(s, 200)
        lid, w = h["lease"], self.client("watcher")
        self.assertIn("alice", json.dumps(w.status("api/3")))
        self.assertEqual(call("POST", f"/dibs/leases/{lid}/heartbeat", "mallory", "{}")[0], 403)
        self.assertTrue(call("POST", f"/dibs/leases/{lid}/heartbeat", body="{}")[1]["ok"])
        s, b, hd = call("POST", "/dibs/hold", "carol", '{"key":"api/3"}')
        self.assertEqual((s, b["owner"]["id"]), (423, "alice"))
        self.assertIn("Retry-After", hd)
        self.assertEqual(call("DELETE", f"/dibs/leases/{lid}")[0], 200)
        self.assertIsNone(w.status("api/3"))
        self.assertEqual(call("POST", f"/dibs/leases/{lid}/heartbeat", body="{}")[0], 404)

    def test_a_waiter_asks_for_a_turn_over_http_and_the_owner_declines(self):
        call, read = self.serve("all"), self.serve("read")
        admin = self.client("admin")
        lid = call("POST", "/dibs/hold", body='{"key":"api/rt"}')[1]["lease"]
        got = []
        t = threading.Thread(target=lambda: got.append(self.client("bob").hold("api/rt", queue=True)))
        t.start()
        token = None
        for _ in range(200):
            q = admin.queue("api/rt")
            if q:
                token = q[0]["token"]
                break
            time.sleep(0.025)
        self.assertIsNotNone(token)
        body = json.dumps({"key": "api/rt", "token": token, "reason": "release deadline", "need_ms": 600000})
        self.assertEqual(read("POST", "/dibs/request-turn", "bob", body)[0], 403)
        self.assertEqual(call("GET", "/dibs/request-turn")[0], 405)
        self.assertEqual(call("POST", "/dibs/request-turn", "bob", '{"key":"api/rt"}')[0], 400)
        self.assertEqual(call("POST", "/dibs/request-turn", "bob", body)[0], 200)
        open_ = admin.requests("api/")
        self.assertEqual((len(open_), open_[0].request.reason), (1, "release deadline"))
        self.assertEqual(call("POST", f"/dibs/leases/{lid}/decline", "mallory", json.dumps({"to": token}))[0], 403)
        self.assertEqual(call("POST", f"/dibs/leases/{lid}/decline", "alice", '{"to":999999}')[0], 409)
        self.assertEqual(call("POST", f"/dibs/leases/{lid}/decline", "alice", json.dumps({"to": token, "note": "after lunch"}))[0], 200)
        self.assertEqual(admin.requests("api/"), [])
        self.assertEqual(call("DELETE", f"/dibs/leases/{lid}")[0], 200)
        t.join(10)
        got[0].release()

    def test_a_reservation_over_http(self):
        call = self.serve("all")
        lid = call("POST", "/dibs/hold", body='{"key":"api/res"}')[1]["lease"]
        self.assertEqual(call("POST", f"/dibs/leases/{lid}/reserve", body='{"duration_ms":0}')[0], 400)
        s, r, _ = call("POST", f"/dibs/leases/{lid}/reserve", body='{"duration_ms":3600000}')
        self.assertEqual(s, 200)
        self.assertEqual(call("POST", f"/dibs/leases/{lid}/heartbeat", body="{}")[0], 404)  # the lease is gone, the reservation is not
        seen = call("GET", "/dibs/reservation?key=api%2Fres", "bob")[1]["reservation"]
        self.assertEqual(seen["token"], r["token"])
        self.assertGreater(seen["remaining_ms"], 0)
        ext = json.dumps({"key": "api/res", "token": r["token"], "duration_ms": 7200000})
        self.assertEqual(call("POST", "/dibs/reservations/extend", "mallory", ext)[0], 403)
        self.assertEqual(call("POST", "/dibs/reservations/extend", "alice", ext)[0], 200)
        rel = json.dumps({"key": "api/res", "token": r["token"], "version": "9"})
        self.assertEqual(call("POST", "/dibs/reservations/release", "alice", rel)[0], 200)
        self.assertIsNone(call("GET", "/dibs/reservation?key=api%2Fres", "bob")[1]["reservation"])
        self.assertEqual(call("POST", "/dibs/reservations/release", "alice", rel)[0], 404)

    def test_a_lease_nobody_heartbeats_is_released(self):
        call = self.serve("all", lease_ttl=0.4)
        self.assertEqual(call("POST", "/dibs/hold", body='{"key":"api/5"}')[0], 200)
        w, until = self.client("watcher"), time.monotonic() + 5
        while w.status("api/5") and time.monotonic() < until:
            time.sleep(0.05)
        self.assertIsNone(w.status("api/5"))

    def test_poll_reports_what_changed(self):
        call = self.serve("read")
        with self.client("bob").hold("api/6"):
            s, b, _ = call("POST", "/dibs/poll", body='{"keys":["api/6"],"last":{}}')
            self.assertIn("api/6", b["changed"])

    def test_observe_streams_hello_owner_queue_presence_and_changed(self):
        import http.client
        call = self.serve("read")
        conn = http.client.HTTPConnection("127.0.0.1", call.port, timeout=20)
        conn.request("GET", "/dibs/observe?key=api%2F8", headers={"X-Dibs-Actor": "alice"})
        r = conn.getresponse()
        self.assertEqual(r.getheader("Content-Type"), "text/event-stream")
        text, lock = [], threading.Lock()

        def pump():
            try:
                while True:
                    line = r.fp.readline()
                    if not line:
                        return
                    with lock:
                        text.append(line.decode())
            except OSError:
                pass
        threading.Thread(target=pump, daemon=True).start()

        def snap():
            with lock:
                return "".join(text)

        def wait_for(needle):
            until = time.monotonic() + 8
            while time.monotonic() < until:
                if needle in snap():
                    return True
                time.sleep(0.05)
            self.fail(f"no {needle!r} in:\n{snap()}")

        wait_for("event: hello")
        self.assertTrue(snap().startswith("event: hello"), snap())
        bob, carol, dave = self.client("bob"), self.client("carol"), self.client("dave")
        lease = bob.hold("api/8")
        wait_for("event: owner")
        self.assertIn('"owner": "bob"', snap())
        waiting = []
        threading.Thread(target=lambda: waiting.append(carol.hold("api/8")), daemon=True).start()
        wait_for("event: queue")
        with dave.observe("api/8", lambda e: None):
            wait_for("event: presence")
        lease.report("v2", ["title"])
        lease.release()
        wait_for("event: changed")
        until = time.monotonic() + 5
        while not waiting and time.monotonic() < until:
            time.sleep(0.05)
        waiting and waiting[0].release()
        conn.close()


class TestServerTests(unittest.TestCase):
    def test_advance_clock_ends_a_lease_without_waiting(self):
        with DibsTestServer("--manual-clock", exe=EXE) as server:
            lease = server.client("alice").hold("clock/1")
            self.assertEqual(server.client("bob").status("clock/1")["owner"]["actor"]["id"], "alice")
            self.assertEqual(server.advance_clock(600_000), 600_000)
            self.assertIsNone(server.client("bob").status("clock/1"))
            del lease

    def test_ping_reports_the_servers_clock(self):
        with DibsTestServer("--manual-clock", exe=EXE) as server:
            c = server.client("alice")
            self.assertEqual(c.ping()["now"], 0)
            server.advance_clock(5000)
            self.assertEqual(c.ping()["now"], 5000)

    def test_advance_clock_needs_the_flag(self):
        with DibsTestServer(exe=EXE) as server:
            with self.assertRaises(RuntimeError):
                server.advance_clock(1000)

    def test_it_starts_on_a_free_port_and_serves_a_client(self):
        with DibsTestServer(exe=EXE) as server:
            with server.client("alice").hold("ts/1") as lease:
                self.assertGreater(lease.token, 0)
            self.assertIsNone(server.client("bob").status("ts/1"))

    def test_extra_flags_are_passed_and_a_restart_forgets_state(self):
        server = DibsTestServer("--max-connections", "50", exe=EXE)
        try:
            c = server.client("alice")
            c.hold("ts/2")
            server.stop()
            with self.assertRaises(dibs.DibsUnavailable):
                dibs.Client(server.endpoint, connect_timeout=0.5)
            server.start()
            self.assertIsNone(server.client("alice").status("ts/2"))
        finally:
            server.stop()

    def test_a_bad_flag_is_reported_not_waited_out(self):
        with self.assertRaises(RuntimeError):
            DibsTestServer("--no-such-flag", exe=EXE)

    def test_an_explicit_exe_wins_over_the_environment(self):
        old = os.environ.pop("DIBSD", None)
        try:
            from dibs_lock.testing import find_dibsd
            self.assertEqual(find_dibsd("x"), "x")
        finally:
            if old: os.environ["DIBSD"] = old


class SecureTests(unittest.TestCase):
    def test_token_is_sent_and_a_wrong_one_is_refused(self):
        import tempfile
        d = tempfile.mkdtemp()
        auth = os.path.join(d, "auth.txt")
        with open(auth, "w") as f:
            f.write("s3cret-s3cret-s3cret alice team/" + chr(10))
        proc, ep = _serve("--auth-file", auth)
        try:
            c = _wait(ep, actor=dibs.Actor("alice", "code"), token="s3cret-s3cret-s3cret")
            with c.hold("team/1") as lease:
                self.assertGreater(lease.token, 0)
            with self.assertRaises(dibs.DibsProtocolError) as e:
                c.hold("other/1")
            self.assertEqual(e.exception.code, "forbidden")
            with self.assertRaises(dibs.DibsError):
                dibs.Client(ep, token="not-the-secret-at-all")
        finally:
            proc.kill()

    @unittest.skipUnless(shutil.which("openssl"), "needs openssl to make a certificate")
    def test_tls_with_a_trusted_certificate(self):
        import tempfile
        d = tempfile.mkdtemp()
        crt, key = os.path.join(d, "s.pem"), os.path.join(d, "s.key")
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=localhost",
                        "-addext", "subjectAltName=IP:127.0.0.1,DNS:localhost", "-keyout", key, "-out", crt],
                       check=True, capture_output=True)
        proc, ep = _serve("--tls-cert", crt, "--tls-key", key)
        try:
            c = _wait(ep, tls=crt)
            with c.hold("t/tls"):
                pass
            with self.assertRaises(dibs.DibsUnavailable):
                dibs.Client(ep, tls=True, connect_timeout=1)  # system CAs do not know this certificate
            with self.assertRaises(dibs.DibsUnavailable):
                dibs.Client(ep, connect_timeout=1)  # plain client against a TLS port
        finally:
            proc.kill()


class LimitTests(unittest.TestCase):
    def test_a_rate_limited_request_waits_and_is_sent_again(self):
        proc, ep = _serve("--max-requests-per-sec", "20", "--request-burst", "5")
        try:
            c = _wait(ep)
            start = time.monotonic()
            for _ in range(40):
                c._request({"op": "ping"})
            self.assertGreater(time.monotonic() - start, 1.0, "40 requests at 20 a second cannot take less")
            # a deadline shorter than the wait is respected
            c2 = _wait(ep)
            with self.assertRaises(dibs.DibsError):
                for _ in range(200):
                    c2._request({"op": "ping"}, timeout=0.01)
        finally:
            proc.kill()

    def test_a_full_server_is_not_dialed_again_at_once(self):
        proc, ep = _serve("--max-connections", "1")
        try:
            first = _wait(ep)
            with self.assertRaises(dibs.DibsUnavailable) as e:
                dibs.Client(ep, connect_timeout=1)
            self.assertIn("connection limit", str(e.exception))
            first._conn.close()
            time.sleep(0.3)
            c = None
            for _ in range(60):
                try:
                    c = dibs.Client(ep, connect_timeout=1)
                    break
                except dibs.DibsUnavailable:
                    time.sleep(0.2)
            self.assertIsNotNone(c, "the place was never freed")
        finally:
            proc.kill()

    def test_the_backoff_makes_the_next_attempt_fail_without_dialing(self):
        c = dibs.Client.__new__(dibs.Client)
        c._lock_refused = __import__("threading").Lock()
        c._refused_n, c._refused_until = 0, 0.0
        c._note_refused()
        with self.assertRaises(dibs.DibsUnavailable) as e:
            c._check_refused()
        self.assertIn("not dialing", str(e.exception))
        for _ in range(10):
            c._note_refused()
        self.assertLess(c._refused_until - time.monotonic(), 5.01)


class RequestTurnTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = DibsTestServer("--manual-clock", "--request-gap-ms", "0", exe=EXE)

    @classmethod
    def tearDownClass(cls):
        cls.server.stop()

    def test_ask_decline_list_and_break_then(self):
        ed, bo, cy = self.server.client("ed"), self.server.client("bo"), self.server.client("cy")
        lease = ed.hold("req/1")
        held = {}
        threads = [threading.Thread(target=lambda c=c, n=n: held.__setitem__(n, c.hold("req/1"))) for n, c in (("bo", bo), ("cy", cy))]
        for i, t in enumerate(threads, 1):
            t.start()
            for _ in range(200):
                if len(ed.status("req/1")["queue"]) >= i:
                    break
                time.sleep(0.02)
        q = {w["actor"]["id"]: w["token"] for w in ed.status("req/1")["queue"]}
        bo.request_turn("req/1", q["bo"], reason="release deadline", need=600)
        open_ = ed.requests("req/")
        self.assertEqual(len(open_), 1)
        r = open_[0]
        self.assertEqual((r.waiter, r.owner, r.request.reason, r.request.need), ("bo", "ed", "release deadline", 600))
        with self.assertRaises(dibs.DibsProtocolError) as c:
            ed.request_turn("req/1", lease.token)
        self.assertEqual(c.exception.code, "not_queued")
        ed.decline_turn("req/1", lease.token, q["bo"], note="after lunch")
        self.assertEqual(ed.requests(), [])
        cy.request_turn("req/1", q["cy"], reason="on call")
        ed.break_("req/1", q["cy"])
        self.assertEqual(ed.status("req/1")["owner"]["actor"]["id"], "cy")
        with self.assertRaises(dibs.DibsProtocolError) as c:
            ed.break_("req/1", 999999)
        self.assertEqual(c.exception.code, "not_queued")
        lease.release()
        threads[1].join(5)
        held["cy"].release()
        threads[0].join(5)
        held["bo"].release()


class ReservationTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = DibsTestServer("--manual-clock", exe=EXE)

    @classmethod
    def tearDownClass(cls):
        cls.server.stop()

    def test_a_reservation_needs_no_heartbeat_and_a_waiter_queues_behind_it(self):
        ed, bo = self.server.client("ed"), self.server.client("bo")
        lease = ed.hold("res/1", window=10)
        res = lease.reserve(3600)            # an hour offline
        self.assertEqual((res.key, res.token), ("res/1", lease.token))
        lease.release()                       # a no-op now: the reservation outlives the object
        self.server.advance_clock(3_000_000)  # 50 minutes, far beyond the 10 s window
        got = ed.reservation("res/1")
        self.assertIsNotNone(got)
        self.assertGreater(got.remaining, 500)
        self.assertEqual(ed.status("res/1")["owner"]["token"], res.token)
        with self.assertRaises(dibs.DibsBusy):
            bo.hold("res/1", queue=False)
        # the holder comes back: extend never shortens, then release frees the key
        again = ed.extend("res/1", res.token, 60)
        self.assertGreaterEqual(again.expires_at, res.expires_at)
        ed.release("res/1", res.token, version=7)
        self.assertIsNone(ed.reservation("res/1"))
        self.assertIsNone(ed.status("res/1")["owner"] if ed.status("res/1") else None)

    def test_detach_stops_the_heartbeat_and_renew_by_key_and_token_keeps_the_hold(self):
        ed, bo = self.server.client("ed4"), self.server.client("bo4")
        lease = ed.hold("det/1", window=10)
        token = lease.detach()
        self.assertEqual(token, lease.token)
        lease.release()                                   # does nothing now
        with self.assertRaises(dibs.DibsBusy):
            bo.hold("det/1", queue=False)
        self.server.advance_clock(6_000)
        end = ed.renew("det/1", token)
        self.assertGreater(end, 0)
        self.server.advance_clock(6_000)                  # 12 s in: only the renew keeps it
        with self.assertRaises(dibs.DibsBusy):
            bo.hold("det/1", queue=False)
        self.server.advance_clock(11_000)                 # no more renewals: the window ends
        with self.assertRaises(dibs.DibsProtocolError) as c:
            ed.renew("det/1", token)
        self.assertIn(c.exception.code, ("unknown_token", "not_owner"))
        bo.hold("det/1", queue=False).release()
        t2 = ed.hold("det/2").detach()
        ed.release("det/2", t2)
        bo.hold("det/2", queue=False).release()

    def test_it_ends_at_its_time_and_can_be_broken(self):
        ed, bo = self.server.client("ed2"), self.server.client("bo2")
        res = ed.hold("res/2", window=10).reserve(60)
        self.server.advance_clock(61_000)
        self.assertIsNone(bo.reservation("res/2"))
        res = ed.hold("res/3", window=10).reserve(60)
        with self.assertRaises(dibs.DibsProtocolError) as c:
            ed.break_("res/none")
        self.assertEqual(c.exception.code, "unknown_token")
        ed.break_("res/3")
        self.assertIsNone(ed.status("res/3"))

    def test_a_plain_lease_is_not_a_reservation_and_cannot_be_extended(self):
        ed = self.server.client("ed3")
        with ed.hold("res/4") as lease:
            self.assertIsNone(ed.reservation("res/4"))
            with self.assertRaises(dibs.DibsProtocolError) as c:
                ed.extend("res/4", lease.token, 60)
            self.assertEqual(c.exception.code, "not_reserved")
            with self.assertRaises(ValueError):
                lease.reserve(0)

    def test_the_total_limit_is_a_policy(self):
        ed = self.server.client("ed4")
        ed.set_policy("res/short/", reserve_max_total_ms=5_000)
        res = ed.hold("res/short/1", window=2).reserve(3600)       # asks for an hour, gets the 5 s total
        first = ed.reservation("res/short/1").first_at
        self.assertEqual(res.expires_at, first + 5_000)
        self.server.advance_clock(4_000)
        self.assertEqual(ed.extend("res/short/1", res.token, 3600).expires_at, first + 5_000)   # no later than the total
        self.server.advance_clock(2_000)
        self.assertIsNone(ed.reservation("res/short/1"))


class WithoutAcquireMany(unittest.TestCase):
    """A server that refuses acquire_many (an older version, or --disable-acquire-many): hold_all takes the keys one by one."""

    def test_hold_all_falls_back_and_does_not_ask_again_for_a_while(self):
        srv = DibsTestServer("--disable-acquire-many", exe=EXE)
        try:
            a = dibs.Client(srv.endpoint, dibs.Actor("alice", "human"))
            b = dibs.Client(srv.endpoint, dibs.Actor("bob", "human"))
            sent, real = [], a._request
            def spy(req, *x, **kw):
                sent.append(req["op"])
                return real(req, *x, **kw)
            a._request = spy
            leases = a.hold_all(["hp/1", "hp/2"])
            self.assertEqual(sent.count("acquire_many"), 1)
            self.assertEqual(sent.count("acquire"), 2)
            self.assertEqual(b.status("hp/2")["owner"]["actor"]["id"], "alice")
            for l in leases:
                l.release()
            sent.clear()
            a.hold_all(["hp/3"])[0].release()
            self.assertNotIn("acquire_many", sent)  # remembered for a while
            with b.hold("hp/5"):
                with self.assertRaises(dibs.DibsBusyAll):
                    a.hold_all(["hp/4", "hp/5"])
                self.assertIsNone(b.status("hp/4"))
        finally:
            srv.stop()

    def test_a_one_shot_intent_reaches_every_key_of_the_fallback(self):
        srv = DibsTestServer("--disable-acquire-many", exe=EXE)
        try:
            a = dibs.Client(srv.endpoint, dibs.Actor("alice", "human"))
            sent, real = [], a._request
            def spy(req, *x, **kw):
                sent.append(dict(req))
                return real(req, *x, **kw)
            a._request = spy
            leases = a.hold_all(["hi/1", "hi/2"], intent=iter(["delete"]))
            self.assertEqual([r.get("intent") for r in sent if r["op"] == "acquire"], [["delete"], ["delete"]])
            for l in leases:
                l.release()
        finally:
            srv.stop()


class HoldAllAckFails(unittest.TestCase):
    def test_a_failed_ack_releases_every_key_of_the_set(self):
        srv = DibsTestServer(exe=EXE)
        try:
            a = dibs.Client(srv.endpoint, dibs.Actor("alice", "human"))
            b = dibs.Client(srv.endpoint, dibs.Actor("bob", "human"))
            real = a._request
            def spy(req, *x, **kw):
                if req["op"] == "renew":
                    raise dibs.DibsProtocolError("internal", "ack failed")
                return real(req, *x, **kw)
            a._request = spy
            with self.assertRaises(dibs.DibsProtocolError):
                a.hold_all(["ha/1", "ha/2", "ha/3"])
            a._request = real
            for k in ("ha/1", "ha/2", "ha/3"):
                self.assertIsNone(b.status(k), k)  # none left held until it expires
        finally:
            srv.stop()


if __name__ == "__main__":
    unittest.main()


class FakeNode:
    """A pretend cluster node: answers ping, acquire, renew and release, as leader or follower."""

    def __init__(self):
        import socketserver
        self.role, self.leader, self.pings, self.acquires = "leader", None, 0, 0
        node = self

        class H(socketserver.StreamRequestHandler):
            def handle(self):
                for line in self.rfile:
                    req = json.loads(line)
                    op, base = req.get("op"), {"id": req.get("id")}
                    if op == "ping":
                        node.pings += 1
                        r = {**base, "result": "ok", "now": 1, "role": node.role, "leader": node.leader}
                    elif op in ("acquire", "renew", "release") and node.role != "leader":
                        r = {**base, "result": "error", "code": "not_leader", "leader": node.leader}
                    elif op == "acquire":
                        node.acquires += 1
                        r = {**base, "result": "owner", "token": 7, "expires_at": 1}
                    else:
                        r = {**base, "result": "ok"}
                    self.wfile.write((json.dumps(r) + "\n").encode())

        class S(socketserver.ThreadingTCPServer):
            daemon_threads = True
            allow_reuse_address = True

        self.server = S(("127.0.0.1", 0), H)
        self.endpoint = f"127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def stop(self):
        self.server.shutdown()
        self.server.server_close()


class FollowerRedirectTests(unittest.TestCase):
    def setUp(self):
        self.leader, self.follower = FakeNode(), FakeNode()
        self.addCleanup(self.leader.stop)
        self.addCleanup(self.follower.stop)

    def test_a_connection_to_a_follower_moves_to_the_leader(self):
        self.follower.role, self.follower.leader = "follower", self.leader.endpoint
        c = dibs.Client(self.follower.endpoint, dibs.Actor("ana", "human"))
        with c.hold("k", window=30):
            pass
        self.assertEqual((self.leader.acquires, self.follower.acquires), (1, 0))

    def test_a_leader_that_steps_down_is_left_for_the_new_one(self):
        c = dibs.Client([self.leader.endpoint, self.follower.endpoint], dibs.Actor("ana", "human"))
        with c.hold("k", window=30):
            pass
        # the old leader loses its role and names the other node; the next request finds the new leader
        self.leader.role, self.leader.leader = "follower", self.follower.endpoint
        self.follower.role = "leader"
        with c.hold("k", window=30):
            pass
        self.assertEqual((self.leader.acquires, self.follower.acquires), (1, 1))

    def test_no_known_leader_fails_closed(self):
        self.follower.role = "follower"
        with self.assertRaises(dibs.DibsError):
            dibs.Client(self.follower.endpoint, dibs.Actor("ana", "human")).hold("k", window=30)
