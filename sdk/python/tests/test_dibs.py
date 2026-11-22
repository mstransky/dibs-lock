"""Run against a real dibsd: python -m unittest discover -s tests  (needs target/debug/dibsd)."""
import asyncio, os, pathlib, random, subprocess, sys, threading, time, unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
import dibs_lock as dibs

ROOT = pathlib.Path(__file__).resolve().parents[3]
EXE = os.environ.get("DIBSD") or str(ROOT / "target" / "debug" / ("dibsd.exe" if os.name == "nt" else "dibsd"))


class Dibsd(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.port = random.randint(30000, 40000)
        cls.proc = subprocess.Popen([EXE, "--dev", "--listen", f"127.0.0.1:{cls.port}"],
                                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        cls.ep = f"127.0.0.1:{cls.port}"
        for _ in range(50):
            try:
                dibs.Client(cls.ep).close()
                break
            except dibs.DibsUnavailable:
                time.sleep(0.1)

    @classmethod
    def tearDownClass(cls):
        cls.proc.kill()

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

    def test_busy_without_queue_names_the_owner(self):
        a, b = self.client("alice"), self.client("bob", "autonomous")
        with a.hold("t/2"):
            with self.assertRaises(dibs.DibsBusy) as e:
                b.hold("t/2", queue=False)
            self.assertEqual(e.exception.owner.id, "alice")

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

    def test_unavailable_fails_closed(self):
        with self.assertRaises(dibs.DibsUnavailable):
            dibs.Client("127.0.0.1:1", connect_timeout=0.3)

    def test_bad_actor_kind_is_named(self):
        with self.assertRaises(ValueError) as e:
            dibs.Actor("x", "agent")
        self.assertIn("autonomous", str(e.exception))


if __name__ == "__main__":
    unittest.main()
